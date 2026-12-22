//! Storage providers: where uploaded files end up, outside the SDK's own
//! stores. The port of `tempest_fastapi_sdk.integrations.storage`.
//!
//! [`google_drive`] writes into a folder (or Shared Drive) of Google Drive
//! as a service account, and implements [`UploadStorage`].

pub mod google_drive;

pub use crate::upload_storage::{UploadResult, UploadStorage};
