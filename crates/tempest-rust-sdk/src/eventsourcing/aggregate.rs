//! A thin aggregate and the repository that loads and saves it: the port
//! of `tempest_fastapi_sdk.eventsourcing.aggregate`.
//!
//! Loading is replaying the stream (after the latest snapshot, when
//! snapshots are on); saving is one append with the version the aggregate
//! was loaded at as `expected_version`. No command bus, no handler
//! discovery.

use std::fmt;
use std::num::NonZeroU64;
use std::sync::Arc;

use serde_json::{Map, Value as Json};

use super::events::{
    AnyDomainEvent, AppendResult, DomainEvent, EventMetadata, EventStoreError, ExpectedVersion,
    RecordedEvent, StreamStateEnum,
};
use super::store::{EventStore, ReadStreamOptions};

/// What every aggregate carries: its id, the stream version its state
/// reflects and the events recorded since the last load or save. The
/// attributes of the Python `Aggregate` base, embedded in the aggregate.
#[derive(Debug, Clone)]
pub struct AggregateState {
    aggregate_id: String,
    version: Option<i64>,
    pending: Vec<Arc<dyn AnyDomainEvent>>,
}

impl AggregateState {
    /// The state of an empty aggregate.
    #[must_use]
    pub fn new(aggregate_id: impl Into<String>) -> Self {
        Self {
            aggregate_id: aggregate_id.into(),
            version: None,
            pending: Vec::new(),
        }
    }
}

/// An event-sourced aggregate: Python's `Aggregate`.
///
/// Implement [`apply`](Self::apply) (how each event changes the state) and
/// call [`record`](Self::record) from the command methods. Opt into
/// snapshots by implementing [`snapshot`](Self::snapshot) and
/// [`restore`](Self::restore).
pub trait Aggregate: Send + Sync {
    /// The embedded [`AggregateState`].
    fn state(&self) -> &AggregateState;

    /// The embedded [`AggregateState`], mutably.
    fn state_mut(&mut self) -> &mut AggregateState;

    /// Change the state for one event. Must not fail or have effects.
    fn apply(&mut self, event: &dyn AnyDomainEvent);

    /// The state as JSON, or `None` (the default) to opt out of snapshots.
    fn snapshot(&self) -> Option<Map<String, Json>> {
        None
    }

    /// Restore the state from [`snapshot`](Self::snapshot) output.
    ///
    /// # Errors
    ///
    /// [`EventStoreError::NotConfigured`] unless implemented, as Python's
    /// `NotImplementedError`.
    fn restore(&mut self, state: &Map<String, Json>) -> Result<(), EventStoreError> {
        let _ = state;
        Err(EventStoreError::NotConfigured(format!(
            "{} must implement restore()",
            std::any::type_name::<Self>()
        )))
    }

    /// The aggregate id.
    fn aggregate_id(&self) -> &str {
        &self.state().aggregate_id
    }

    /// The stream version the state reflects; `None` for an aggregate
    /// whose stream does not exist yet.
    fn version(&self) -> Option<i64> {
        self.state().version
    }

    /// The events recorded since the last load or save, in order.
    fn pending_events(&self) -> &[Arc<dyn AnyDomainEvent>] {
        &self.state().pending
    }

    /// Apply a new event and queue it for the next save.
    fn record<E: DomainEvent>(&mut self, event: E)
    where
        Self: Sized,
    {
        self.apply(&event);
        self.state_mut().pending.push(Arc::new(event));
    }

    /// Forget the pending events after they were appended at `version`.
    fn mark_saved(&mut self, version: i64) {
        let state: &mut AggregateState = self.state_mut();
        state.version = Some(version);
        state.pending.clear();
    }
}

/// Builds an empty aggregate from its id: Python's `factory`.
pub type AggregateFactory<A> = Arc<dyn Fn(&str) -> A + Send + Sync>;

/// Options of [`AggregateRepository`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AggregateRepositoryOptions {
    /// Prefix of the stream name: `"order-"` gives `order-42`.
    pub stream_prefix: String,
    /// Save a snapshot each time the stream crosses a multiple of this
    /// many events. `None` never reads or writes snapshots. Python's
    /// `snapshot_every <= 0` `ValueError` is a [`NonZeroU64`].
    pub snapshot_every: Option<NonZeroU64>,
}

/// Loads aggregates by replaying their stream and saves them by
/// appending: Python's `AggregateRepository`.
pub struct AggregateRepository<'s, A> {
    store: &'s dyn EventStore,
    factory: AggregateFactory<A>,
    options: AggregateRepositoryOptions,
}

impl<A> fmt::Debug for AggregateRepository<'_, A> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AggregateRepository")
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl<'s, A: Aggregate> AggregateRepository<'s, A> {
    /// A repository over any [`EventStore`].
    #[must_use]
    pub fn new(
        store: &'s dyn EventStore,
        factory: AggregateFactory<A>,
        options: AggregateRepositoryOptions,
    ) -> Self {
        Self {
            store,
            factory,
            options,
        }
    }

    /// The stream name of an aggregate: `stream_prefix + aggregate_id`.
    #[must_use]
    pub fn stream_id(&self, aggregate_id: &str) -> String {
        format!("{}{aggregate_id}", self.options.stream_prefix)
    }

    /// Rebuild an aggregate from its snapshot and stream; `None` when its
    /// stream does not exist.
    ///
    /// # Errors
    ///
    /// The store's error, or the one of [`Aggregate::restore`].
    pub async fn load(&self, aggregate_id: &str) -> Result<Option<A>, EventStoreError> {
        let stream_id: String = self.stream_id(aggregate_id);
        let mut aggregate: A = (self.factory)(aggregate_id);
        let mut from_version: Option<i64> = None;
        if self.options.snapshot_every.is_some()
            && let Some(snapshot) = self.store.load_snapshot(&stream_id).await?
        {
            aggregate.restore(&snapshot.state)?;
            aggregate.state_mut().version = Some(snapshot.version);
            from_version = Some(snapshot.version + 1);
        }
        let events: Vec<RecordedEvent> = self
            .store
            .read_stream(
                &stream_id,
                ReadStreamOptions {
                    from_version,
                    ..ReadStreamOptions::default()
                },
            )
            .await?;
        for recorded in events {
            aggregate.apply(&*recorded.event);
            aggregate.state_mut().version = Some(recorded.version);
        }
        Ok(aggregate.version().map(|_| aggregate))
    }

    /// Append the aggregate's pending events; `None` when there was
    /// nothing pending.
    ///
    /// # Errors
    ///
    /// [`EventStoreError::WrongExpectedVersion`] when the stream moved
    /// since the aggregate was loaded; the pending events are kept.
    pub async fn save(
        &self,
        aggregate: &mut A,
        metadata: Option<EventMetadata>,
    ) -> Result<Option<AppendResult>, EventStoreError> {
        let pending: Vec<Arc<dyn AnyDomainEvent>> = aggregate.pending_events().to_vec();
        if pending.is_empty() {
            return Ok(None);
        }
        let before: Option<i64> = aggregate.version();
        let expected: ExpectedVersion =
            before.map_or(StreamStateEnum::NoStream.into(), ExpectedVersion::Exact);
        let events: Vec<&dyn AnyDomainEvent> = pending.iter().map(|event| &**event).collect();
        let stream_id: String = self.stream_id(aggregate.aggregate_id());
        let result: AppendResult = self
            .store
            .append(&stream_id, &events, expected, metadata)
            .await?;
        aggregate.mark_saved(result.version);
        self.maybe_snapshot(aggregate, &stream_id, before, result.version)
            .await?;
        Ok(Some(result))
    }

    /// Save a snapshot when the append crossed a `snapshot_every` mark.
    async fn maybe_snapshot(
        &self,
        aggregate: &A,
        stream_id: &str,
        before: Option<i64>,
        after: i64,
    ) -> Result<(), EventStoreError> {
        let Some(every) = self.options.snapshot_every else {
            return Ok(());
        };
        let every: i64 = i64::try_from(every.get()).unwrap_or(i64::MAX);
        let count_before: i64 = before.map_or(0, |version| version + 1);
        if (after + 1) / every <= count_before / every {
            return Ok(());
        }
        let Some(state) = aggregate.snapshot() else {
            return Ok(());
        };
        self.store.save_snapshot(stream_id, after, state).await
    }
}
