//! Event sourcing on the SQL database: the port of
//! `tempest_fastapi_sdk.eventsourcing`, behind the `db` feature.
//!
//! - [`EventStore`]: append with optimistic concurrency, read a stream
//!   forwards or backwards, read and subscribe to the store-wide log
//!   (`$all`) by position, snapshots.
//! - [`SqlEventStore`]: on the PostgreSQL / SQLite the service already
//!   has, over `#[model]` tables ([`models`]); can write every event to the
//!   transactional outbox in the same transaction.
//! - [`DomainEvent`] + [`EventRegistry`]: typed `serde` payloads, stored
//!   by type name.
//! - [`Aggregate`] + [`AggregateRepository`]: load by replay (after a
//!   snapshot), save by one append.
//! - [`ProjectionRunner`]: feed a read model from `$all` and a checkpoint.
//!
//! The KurrentDB backend of the Python package (`kurrentdb` extra) is not
//! ported (D39).

pub mod aggregate;
pub mod events;
pub mod models;
pub mod projection;
pub mod sql;
pub mod store;

pub use aggregate::{
    Aggregate, AggregateFactory, AggregateRepository, AggregateRepositoryOptions, AggregateState,
};
pub use events::{
    AnyDomainEvent, AppendResult, DomainEvent, EventMetadata, EventRegistry, EventStoreError,
    ExpectedVersion, RecordedEvent, Snapshot, StreamStateEnum, UnknownEventTypeError,
};
pub use models::{
    BaseEventModel, BaseEventSnapshotModel, BaseEventStreamModel, BaseProjectionCheckpointModel,
    event_unique_index,
};
pub use projection::{
    CheckpointStore, InMemoryCheckpointStore, ProjectionHandler, ProjectionRunner,
    ProjectionRunnerOptions, SqlCheckpointStore,
};
pub use sql::{OutboxTopic, SqlEventStore, Table, advisory_lock_key, crc32};
pub use store::{EventStore, ReadAllOptions, ReadStreamOptions, SubscribeOptions, Subscription};

pub use crate::exceptions::WrongExpectedVersionException;
