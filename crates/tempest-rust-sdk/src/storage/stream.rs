//! The chunk stream of a stored object, fed by a blocking reader.

use std::pin::Pin;
use std::task::{Context, Poll};

use axum::body::{Body, Bytes};
use http_body::Frame;
use tokio::sync::mpsc;

use super::error::StorageError;

/// Chunks the reader thread keeps ready ahead of the consumer.
const READ_AHEAD: usize = 2;

/// The chunks of one stored object, in order: what Python's
/// `stream_object` returns as an `AsyncIterator[bytes]`.
///
/// A blocking thread reads (and decrypts) the file while the consumer pulls;
/// dropping the stream stops the thread and closes the file. Each chunk of
/// an encrypted object is handed over only after its block authenticated,
/// so a failing block ends the stream with [`StorageError::Integrity`] and
/// nothing of it.
#[derive(Debug)]
pub struct ObjectStream {
    receiver: mpsc::Receiver<Result<Bytes, StorageError>>,
}

impl ObjectStream {
    /// Start a blocking thread that sends every item of `chunks`, stopping
    /// at the first error or when the stream is dropped.
    pub(crate) fn spawn<I>(chunks: I) -> Self
    where
        I: Iterator<Item = Result<Vec<u8>, StorageError>> + Send + 'static,
    {
        let (sender, receiver) = mpsc::channel(READ_AHEAD);
        tokio::task::spawn_blocking(move || {
            for item in chunks {
                let failed: bool = item.is_err();
                if sender.blocking_send(item.map(Bytes::from)).is_err() || failed {
                    return;
                }
            }
        });
        Self { receiver }
    }

    /// A stream fed by an async producer through the returned sender; the
    /// stream ends when the sender is dropped.
    #[cfg(feature = "minio")]
    pub(crate) fn channel() -> (mpsc::Sender<Result<Bytes, StorageError>>, Self) {
        let (sender, receiver) = mpsc::channel(READ_AHEAD);
        (sender, Self { receiver })
    }

    /// The next chunk, `None` at the end.
    pub async fn next_chunk(&mut self) -> Option<Result<Bytes, StorageError>> {
        self.receiver.recv().await
    }

    /// Read every remaining chunk into one buffer.
    ///
    /// # Errors
    ///
    /// The first error of the stream.
    pub async fn read_all(mut self) -> Result<Vec<u8>, StorageError> {
        let mut buffer: Vec<u8> = Vec::new();
        while let Some(chunk) = self.next_chunk().await {
            buffer.extend_from_slice(&chunk?);
        }
        Ok(buffer)
    }

    /// The stream as a response body; an error aborts the response after
    /// the chunks already sent.
    pub fn into_body(self) -> Body {
        Body::new(self)
    }
}

impl http_body::Body for ObjectStream {
    type Data = Bytes;
    type Error = StorageError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        self.receiver
            .poll_recv(context)
            .map(|item| item.map(|chunk| chunk.map(Frame::data)))
    }
}

/// Cut `blocks` into slices of at most `chunk_size` bytes.
pub(crate) fn rechunk<I>(
    blocks: I,
    chunk_size: usize,
) -> impl Iterator<Item = Result<Vec<u8>, StorageError>> + Send
where
    I: Iterator<Item = Result<Vec<u8>, StorageError>> + Send,
{
    blocks.flat_map(move |block| -> Vec<Result<Vec<u8>, StorageError>> {
        match block {
            Ok(block) => block
                .chunks(chunk_size.max(1))
                .map(|slice| Ok(slice.to_vec()))
                .collect(),
            Err(error) => vec![Err(error)],
        }
    })
}
