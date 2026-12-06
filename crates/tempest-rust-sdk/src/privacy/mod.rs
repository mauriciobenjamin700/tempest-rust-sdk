//! Data-subject export and erasure (LGPD art. 18, GDPR art. 15/17): Python's
//! `tempest_fastapi_sdk.privacy`.
//!
//! Two halves, one per place personal data lives:
//!
//! - [`SubjectGraph`] (feature `db`) derives, from the tables' metadata,
//!   the tables a delete of the subject's root row cascades to, exports one
//!   subject's rows without secret columns, erases them with proof, and
//!   lists the foreign keys that would break erasure;
//! - [`SubjectObjectStorage`] (feature `storage`) keeps every object of a
//!   subject under one prefix of a [`SubjectStorageClient`] and erases the
//!   prefix in batch deletes.

#[cfg(feature = "db")]
mod export;
#[cfg(feature = "db")]
mod graph;
#[cfg(feature = "db")]
mod metadata;
#[cfg(feature = "storage")]
mod storage;

#[cfg(feature = "db")]
pub use export::{SubjectCounts, SubjectExport};
#[cfg(feature = "db")]
pub use graph::{
    DEFAULT_SECRET_MARKERS, SubjectGraph, SubjectGraphError, SubjectGraphOptions, SubjectValues,
};
#[cfg(feature = "db")]
pub use metadata::{ColumnMetadata, ForeignKeyMetadata, OnDeleteAction, TableMetadata};
#[cfg(feature = "storage")]
pub use storage::{
    SubjectErasureError, SubjectObjectStorage, SubjectObjectStorageOptions, SubjectPresignOptions,
    SubjectPresignPostOptions, SubjectPresignPutOptions, SubjectPutOptions, SubjectReadOptions,
    SubjectStorageClient,
};
