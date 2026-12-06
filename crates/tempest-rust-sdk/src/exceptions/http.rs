//! The generic HTTP exceptions: 401, 403, 404, 409 and 422.
//!
//! Python accepts `NotFoundException("User not found", details=...)`; here
//! the same optional arguments are public fields with a `Default`:
//!
//! ```
//! use tempest_rust_sdk::{AppError, Details, NotFoundException};
//!
//! let mut details = Details::new();
//! details.insert("user_id".to_owned(), "42".into());
//! let error: AppError = NotFoundException {
//!     message: Some("User not found".to_owned()),
//!     details,
//!     ..Default::default()
//! }
//! .into();
//! assert_eq!(
//!     error.envelope(),
//!     r#"{"detail":"User not found","code":"NOT_FOUND","details":{"user_id":"42"}}"#,
//! );
//! ```
//!
//! A domain exception declares its own code with
//! `#[derive(AppException)]` and `parent = NotFoundException`, instead of
//! raising the generic one.

use crate::exceptions::{AppException, Details, MessageParams};

/// Declare a generic exception: a struct of the optional constructor
/// arguments plus its `AppException`, `Display`, `Error` and
/// `IntoResponse` implementations.
macro_rules! generic_exception {
    ($(#[$meta:meta])* $name:ident, $status:expr, $code:expr, $message:expr, $summary:expr) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Default, PartialEq)]
        pub struct $name {
            /// Overrides the default message. `None` or empty keeps it.
            pub message: Option<String>,
            /// Structured context, sent as `details`.
            pub details: Details,
            /// The input this failure is about, sent as `field`.
            pub field: Option<String>,
            /// Catalog key to localize against. `None` falls back to the code.
            pub message_key: Option<String>,
            /// Values interpolated into the localized template.
            pub message_params: MessageParams,
            /// Extra HTTP headers, in order.
            pub headers: Vec<(String, String)>,
        }

        impl AppException for $name {
            const STATUS_CODE: u16 = $status;
            const CODE: &'static str = $code;
            const MESSAGE: &'static str = $message;
            const SUMMARY: &'static str = $summary;

            fn message(&self) -> String {
                self.message.clone().unwrap_or_else(|| Self::MESSAGE.to_owned())
            }

            fn details(&self) -> Details {
                self.details.clone()
            }

            fn field(&self) -> Option<String> {
                self.field.clone()
            }

            fn message_key(&self) -> Option<String> {
                self.message_key.clone()
            }

            fn message_params(&self) -> MessageParams {
                self.message_params.clone()
            }

            fn headers(&self) -> Vec<(String, String)> {
                self.headers.clone()
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str(&AppException::message(self))
            }
        }

        impl std::error::Error for $name {}

        impl axum::response::IntoResponse for $name {
            fn into_response(self) -> axum::response::Response {
                crate::exceptions::AppError::from(self).into_response()
            }
        }
    };
}

pub(crate) use generic_exception;

/// Default `detail` of the `401` the bearer-token extractors answer.
///
/// `auth::BearerTokenOptions::error_message` and
/// `auth::MfaRequiredOptions::unauthorized_message` override it, so a service answering in another language passes its own
/// phrase.
pub const MISSING_TOKEN_MESSAGE: &str = "Authorization token is missing or invalid";

generic_exception!(
    /// 401: the request carries no valid credentials.
    UnauthorizedException,
    401,
    "UNAUTHORIZED",
    "Unauthorized",
    "Raised when the caller is not authenticated."
);

generic_exception!(
    /// 403: the caller is known but not allowed.
    ForbiddenException,
    403,
    "FORBIDDEN",
    "Forbidden",
    "Raised when the caller is authenticated but lacks permission."
);

generic_exception!(
    /// 403: the operation needs a session that passed MFA.
    MfaRequiredException,
    403,
    "MFA_REQUIRED",
    "This operation requires a session that passed MFA",
    "Raised when a route needs a second factor the session never proved."
);

generic_exception!(
    /// 404: the resource does not exist.
    NotFoundException,
    404,
    "NOT_FOUND",
    "Resource not found",
    "Raised when a single resource cannot be located."
);

generic_exception!(
    /// 409: the request conflicts with the current state of the resource.
    ConflictException,
    409,
    "CONFLICT",
    "Resource conflict",
    "Raised when a write would violate a uniqueness/integrity rule."
);

generic_exception!(
    /// 422: the input is semantically invalid.
    ValidationException,
    422,
    "VALIDATION_ERROR",
    "Validation error",
    "Raised when input fails a business rule beyond Pydantic."
);
