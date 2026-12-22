//! The lines of a streamed reply, one JSON document each.

use axum::body::Bytes;

use crate::http_client::{ByteStream, HttpClientError};

/// Lines split at `\n` alone, whatever the chunks they arrive in.
///
/// [`LineStream`](crate::http_client::LineStream) splits as Python's
/// `str.splitlines`, which also breaks at U+0085. The daemon writes that
/// character as it is inside a string, so a reply holding one would be cut
/// in the middle of its JSON.
pub(super) struct NdjsonLines {
    chunks: ByteStream,
    buffer: Vec<u8>,
    searched: usize,
    ended: bool,
}

impl NdjsonLines {
    pub(super) const fn new(chunks: ByteStream) -> Self {
        Self {
            chunks,
            buffer: Vec::new(),
            searched: 0,
            ended: false,
        }
    }

    /// The next line in the buffer; at the end of the body, what is left
    /// of it.
    fn buffered(&mut self) -> Option<Vec<u8>> {
        let newline: Option<usize> = self.buffer[self.searched..]
            .iter()
            .position(|byte| *byte == b'\n');
        let Some(offset) = newline else {
            self.searched = self.buffer.len();
            if !self.ended || self.buffer.is_empty() {
                return None;
            }
            self.searched = 0;
            return Some(std::mem::take(&mut self.buffer));
        };
        let end: usize = self.searched + offset;
        self.searched = 0;
        Some(self.buffer.drain(..=end).collect())
    }

    /// The next line that is not blank, `None` at the end of the body.
    pub(super) async fn next(&mut self) -> Result<Option<Vec<u8>>, HttpClientError> {
        loop {
            while let Some(line) = self.buffered() {
                if !line.trim_ascii().is_empty() {
                    return Ok(Some(line));
                }
            }
            if self.ended {
                return Ok(None);
            }
            let chunk: Option<Bytes> = self.chunks.next_chunk().await.transpose()?;
            match chunk {
                Some(chunk) => self.buffer.extend_from_slice(&chunk),
                None => self.ended = true,
            }
        }
    }
}
