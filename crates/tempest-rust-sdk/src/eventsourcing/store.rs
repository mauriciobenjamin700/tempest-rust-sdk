//! The [`EventStore`] trait: the port of
//! `tempest_fastapi_sdk.eventsourcing.store.EventStore`.

use std::collections::VecDeque;
use std::fmt;
use std::time::Duration;

use serde_json::{Map, Value as Json};

use super::events::{
    AnyDomainEvent, AppendResult, EventMetadata, EventStoreError, ExpectedVersion, RecordedEvent,
    Snapshot,
};
use crate::core::BoxFuture;

/// Options of [`EventStore::read_stream`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReadStreamOptions {
    /// First version to return, inclusive. `None` starts at the beginning
    /// (forwards) or at the end (backwards).
    pub from_version: Option<i64>,
    /// Read from newest to oldest.
    pub backwards: bool,
    /// Most events to return; `None` reads to the end, `0` or less returns
    /// nothing.
    pub limit: Option<i64>,
}

/// Options of [`EventStore::read_all`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadAllOptions {
    /// Return events strictly after this position: the last one a
    /// projection processed. `None` starts at the beginning.
    pub after_position: Option<i64>,
    /// Most events to return.
    pub limit: i64,
}

impl Default for ReadAllOptions {
    fn default() -> Self {
        Self {
            after_position: None,
            limit: 500,
        }
    }
}

/// Options of [`EventStore::subscribe_all`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubscribeOptions {
    /// Start strictly after this position; `None` starts at the
    /// beginning.
    pub after_position: Option<i64>,
    /// How long to wait when a poll found nothing.
    pub poll_interval: Duration,
    /// Events read per poll.
    pub batch_size: i64,
}

impl Default for SubscribeOptions {
    fn default() -> Self {
        Self {
            after_position: None,
            poll_interval: Duration::from_secs(1),
            batch_size: 500,
        }
    }
}

/// An append-only store of event streams with a store-wide log: Python's
/// `EventStore` protocol.
///
/// Versions are 0-based per stream: the first event is version `0`.
/// Positions order the whole store (`$all`) and only increase; checkpoint
/// them, compare them, never do arithmetic on them. Code written against
/// the trait (aggregates, projections) runs on any implementation.
pub trait EventStore: Send + Sync {
    /// Append `events` to a stream, all or nothing.
    ///
    /// # Errors
    ///
    /// [`EventStoreError::WrongExpectedVersion`] when the stream does not
    /// match `expected_version`; [`EventStoreError::InvalidArgument`] when
    /// `events` is empty or the version is negative;
    /// [`EventStoreError::UnknownEventType`] for an unregistered type.
    fn append<'a>(
        &'a self,
        stream_id: &'a str,
        events: &'a [&'a dyn AnyDomainEvent],
        expected_version: ExpectedVersion,
        metadata: Option<EventMetadata>,
    ) -> BoxFuture<'a, Result<AppendResult, EventStoreError>>;

    /// Read one stream in version order; empty for a missing stream.
    ///
    /// # Errors
    ///
    /// [`EventStoreError::UnknownEventType`] when the stream holds an
    /// unregistered type.
    fn read_stream<'a>(
        &'a self,
        stream_id: &'a str,
        options: ReadStreamOptions,
    ) -> BoxFuture<'a, Result<Vec<RecordedEvent>, EventStoreError>>;

    /// A stream's last version, `None` when it does not exist.
    ///
    /// # Errors
    ///
    /// The database error.
    fn stream_version<'a>(
        &'a self,
        stream_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<i64>, EventStoreError>>;

    /// Read the store-wide log forwards, registered types only.
    ///
    /// # Errors
    ///
    /// The database or decode error.
    fn read_all(
        &self,
        options: ReadAllOptions,
    ) -> BoxFuture<'_, Result<Vec<RecordedEvent>, EventStoreError>>;

    /// A catch-up subscription: what is stored after the position, then
    /// each new event as it is appended. It never ends on its own.
    fn subscribe_all(&self, options: SubscribeOptions) -> Subscription<'_>;

    /// Save a snapshot of a stream's folded state.
    ///
    /// # Errors
    ///
    /// [`EventStoreError::NotConfigured`] when the store keeps no
    /// snapshots.
    fn save_snapshot<'a>(
        &'a self,
        stream_id: &'a str,
        version: i64,
        state: Map<String, Json>,
    ) -> BoxFuture<'a, Result<(), EventStoreError>>;

    /// The latest snapshot of a stream, `None` when none was saved.
    ///
    /// # Errors
    ///
    /// [`EventStoreError::NotConfigured`] when the store keeps no
    /// snapshots.
    fn load_snapshot<'a>(
        &'a self,
        stream_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Snapshot>, EventStoreError>>;
}

/// A polling catch-up subscription over [`EventStore::read_all`]: the
/// async generator of Python's `subscribe_all`.
pub struct Subscription<'s> {
    store: &'s dyn EventStore,
    position: Option<i64>,
    options: SubscribeOptions,
    buffer: VecDeque<RecordedEvent>,
}

impl fmt::Debug for Subscription<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Subscription")
            .field("position", &self.position)
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl<'s> Subscription<'s> {
    /// A subscription that polls `store`.
    #[must_use]
    pub fn polling(store: &'s dyn EventStore, options: SubscribeOptions) -> Self {
        Self {
            store,
            position: options.after_position,
            options,
            buffer: VecDeque::new(),
        }
    }

    /// The next event, waiting `poll_interval` between empty polls.
    ///
    /// # Errors
    ///
    /// The error of [`EventStore::read_all`].
    pub async fn next(&mut self) -> Result<RecordedEvent, EventStoreError> {
        loop {
            if let Some(event) = self.buffer.pop_front() {
                self.position = Some(event.position);
                return Ok(event);
            }
            let batch: Vec<RecordedEvent> = self
                .store
                .read_all(ReadAllOptions {
                    after_position: self.position,
                    limit: self.options.batch_size,
                })
                .await?;
            if batch.is_empty() {
                tokio::time::sleep(self.options.poll_interval).await;
            }
            self.buffer.extend(batch);
        }
    }
}
