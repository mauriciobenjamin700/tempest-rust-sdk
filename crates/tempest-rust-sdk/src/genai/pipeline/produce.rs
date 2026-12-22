//! A [`GenAiStream`] written as a function that sends pieces: Python's
//! `async def` with `yield`.

use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};

use crate::core::BoxFuture;
use crate::genai::{GenAiError, GenAiFuture, GenAiStream, StreamSource};

/// The piece on its way from the producer to the stream.
struct Slot<T>(Arc<Mutex<Option<T>>>);

impl<T> Slot<T> {
    fn lock(&self) -> MutexGuard<'_, Option<T>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Where a producer puts its pieces.
pub(super) struct Yielder<T>(Slot<T>);

impl<T: Send> Yielder<T> {
    /// Hand over one piece: Python's `yield`. It ends when the reader asks
    /// for the next one, so nothing runs ahead of the reader.
    pub(super) async fn send(&self, piece: T) {
        *self.0.lock() = Some(piece);
        poll_fn(|_context: &mut Context<'_>| {
            if self.0.lock().is_none() {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
    }
}

struct Produced<T> {
    slot: Slot<T>,
    producer: Option<BoxFuture<'static, Result<(), GenAiError>>>,
}

impl<T: Send> Produced<T> {
    fn poll_next(&mut self, context: &mut Context<'_>) -> Poll<Result<Option<T>, GenAiError>> {
        let Some(producer) = &mut self.producer else {
            return Poll::Ready(Ok(None));
        };
        let ended: Poll<Result<(), GenAiError>> = Pin::new(producer).poll(context);
        if ended.is_ready() {
            self.producer = None;
        }
        if let Some(piece) = self.slot.lock().take() {
            return Poll::Ready(Ok(Some(piece)));
        }
        ended.map(|ended| ended.map(|()| None))
    }
}

impl<T: Send> StreamSource<T> for Produced<T> {
    fn next(&mut self) -> GenAiFuture<'_, Option<T>> {
        Box::pin(poll_fn(|context: &mut Context<'_>| self.poll_next(context)))
    }
}

/// The stream of what `producer` sends. The producer runs only while the
/// stream is read, and dropping the stream drops it where it stands.
pub(super) fn produce<T, F, Fut>(producer: F) -> GenAiStream<T>
where
    T: Send + 'static,
    F: FnOnce(Yielder<T>) -> Fut,
    Fut: Future<Output = Result<(), GenAiError>> + Send + 'static,
{
    let slot: Arc<Mutex<Option<T>>> = Arc::new(Mutex::new(None));
    GenAiStream::new(Produced {
        producer: Some(Box::pin(producer(Yielder(Slot(Arc::clone(&slot)))))),
        slot: Slot(slot),
    })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[tokio::test]
    async fn the_producer_waits_for_the_reader() {
        let reached: Arc<AtomicUsize> = Arc::new(AtomicUsize::new(0));
        let seen: Arc<AtomicUsize> = Arc::clone(&reached);
        let mut stream: GenAiStream<usize> = produce(|out| async move {
            for piece in 0..3 {
                seen.store(piece + 1, Ordering::SeqCst);
                out.send(piece).await;
            }
            Err(GenAiError::Invalid("over".to_owned()))
        });
        assert_eq!(reached.load(Ordering::SeqCst), 0);
        for piece in 0..3 {
            assert_eq!(stream.next().await.expect("piece").expect("sent"), piece);
            assert_eq!(reached.load(Ordering::SeqCst), piece + 1);
        }
        let error: GenAiError = stream.next().await.expect("item").expect_err("over");
        assert_eq!(error.to_string(), "over");
        assert!(stream.next().await.is_none());
    }
}
