//! The fields every response schema shares.
//!
//! Python composes them with mixin classes. Here each mixin is a struct you
//! embed with `#[serde(flatten)]`, and [`BaseResponseSchema`] is all of them
//! in the Python field order:
//!
//! ```
//! use serde::Serialize;
//! use tempest_rust_sdk::BaseResponseSchema;
//!
//! #[derive(Serialize)]
//! struct UserResponseSchema {
//!     #[serde(flatten)]
//!     base: BaseResponseSchema,
//!     name: String,
//! }
//! ```

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::schemas::datetime::utc_datetime;

/// The record's primary key. `Id` defaults to [`Uuid`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PrimaryKeySchemaMixin<Id = Uuid> {
    /// The unique identifier of the record.
    pub id: Id,
}

/// Whether the record is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ActiveFlagSchemaMixin {
    /// Whether the record is active.
    pub is_active: bool,
}

/// Creation and last-update timestamps, always in UTC.
///
/// A naive input is read as UTC and an offset is converted, as Python's
/// `to_utc` does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TimestampSchemaMixin {
    /// When the record was created.
    #[serde(with = "utc_datetime")]
    pub created_at: DateTime<Utc>,
    /// When the record was last updated.
    #[serde(with = "utc_datetime")]
    pub updated_at: DateTime<Utc>,
}

/// `id`, `is_active`, `created_at` and `updated_at`, in that order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BaseResponseSchema<Id = Uuid> {
    /// The unique identifier of the record.
    pub id: Id,
    /// Whether the record is active.
    pub is_active: bool,
    /// When the record was created.
    #[serde(with = "utc_datetime")]
    pub created_at: DateTime<Utc>,
    /// When the record was last updated.
    #[serde(with = "utc_datetime")]
    pub updated_at: DateTime<Utc>,
}
