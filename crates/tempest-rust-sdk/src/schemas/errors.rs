//! The error envelope every failure answers with.

use serde::{Deserialize, Serialize};

use crate::exceptions::Details;

/// The body of every error response: Python's `ErrorResponseSchema`.
///
/// [`AppError::envelope`](crate::AppError::envelope) writes it; a client
/// reads it back with this type. Branch on `code`, never on `detail`, which
/// changes with the locale.
///
/// ```
/// use tempest_rust_sdk::{AppError, ErrorResponseSchema, NotFoundException};
///
/// let body: String = AppError::from(NotFoundException::default()).envelope();
/// let parsed: ErrorResponseSchema = serde_json::from_str(&body).expect("envelope");
/// assert_eq!(parsed.code, "NOT_FOUND");
/// assert_eq!(parsed.field, None);
/// ```
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ErrorResponseSchema {
    /// Human-readable message, localized when a catalog is registered.
    pub detail: String,
    /// Stable, machine-readable identifier.
    pub code: String,
    /// Structured context. Empty when the exception attached none.
    #[serde(default)]
    pub details: Details,
    /// The input this failure is about. Absent, not `null`, when none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
}
