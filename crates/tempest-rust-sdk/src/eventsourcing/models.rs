//! The tables of the SQL event store: the port of
//! `tempest_fastapi_sdk.eventsourcing.models`.
//!
//! The service declares each one with `#[model]` and picks the table name,
//! as it subclasses the abstract Python models:
//!
//! - `event_log`: the append-only log ([`BaseEventModel`]);
//! - `event_stream`: one row per stream with its last version, whose
//!   conditional `UPDATE` is the concurrency check ([`BaseEventStreamModel`]);
//! - `event_snapshot`: optional, the latest snapshot per stream
//!   ([`BaseEventSnapshotModel`]);
//! - `projection_checkpoint`: optional, the last position each projection
//!   processed ([`BaseProjectionCheckpointModel`]).

use sea_orm::sea_query::{Index, IndexCreateStatement};

use crate::db::TempestModel;
use crate::db::repository::column_named;

/// The event log, one immutable row per event: `BaseEventModel`.
///
/// `id` is the event id; `position` is unique, and `(stream_id, version)`
/// is unique through [`event_unique_index`]. Implemented by
/// `#[model(..., event_log)]`.
pub trait BaseEventModel: TempestModel {}

/// One row per stream with its last version: `BaseEventStreamModel`.
/// Implemented by `#[model(..., event_stream)]`.
pub trait BaseEventStreamModel: TempestModel {}

/// The latest snapshot per stream: `BaseEventSnapshotModel`. Implemented
/// by `#[model(..., event_snapshot)]`.
pub trait BaseEventSnapshotModel: TempestModel {}

/// The last position each projection processed:
/// `BaseProjectionCheckpointModel`. Implemented by
/// `#[model(..., projection_checkpoint)]`.
pub trait BaseProjectionCheckpointModel: TempestModel {}

/// The `UNIQUE (stream_id, version)` of `BaseEventModel.__table_args__`,
/// named as the Python metadata convention names it
/// (`uq_<table>_stream_id_version`).
///
/// A `SeaORM` column takes one `unique_key`, so the composite constraint
/// is created next to the table. Without it a writer that bypassed the
/// store could record two events in the same slot.
#[must_use]
pub fn event_unique_index<E: BaseEventModel>() -> IndexCreateStatement {
    let mut index: IndexCreateStatement = Index::create();
    index
        .name(format!(
            "uq_{}_stream_id_version",
            E::default().table_name()
        ))
        .table(E::default())
        .unique();
    for name in ["stream_id", "version"] {
        if let Some(column) = column_named::<E>(name) {
            index.col(column);
        }
    }
    index
}
