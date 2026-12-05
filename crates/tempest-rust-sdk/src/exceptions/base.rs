//! The `AppException` trait and its type-erased carrier, `AppError`.

use std::collections::BTreeMap;
use std::fmt;

use axum::http::{HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;

/// Free-form context attached to an error response, under `details`.
///
/// Keeps insertion order, so the body lists keys in the order they were
/// added, as the Python SDK does.
pub type Details = serde_json::Map<String, serde_json::Value>;

/// Values interpolated into a localized message template.
pub type MessageParams = BTreeMap<String, String>;

/// An application-level error with a stable code and an HTTP status.
///
/// Port of the Python `AppException`. A class attribute there is an
/// associated constant here, and a constructor argument is a field of the
/// implementing struct. Implement it with `#[derive(AppException)]`; write
/// the `impl` by hand only when `details` or the headers need logic, as
/// [`TooManyRequestsException`](crate::exceptions::TooManyRequestsException)
/// does.
///
/// Handlers return [`AppError`], so `?` converts any `AppException`.
pub trait AppException: std::error::Error + Send + Sync + 'static {
    /// HTTP status code of the response.
    const STATUS_CODE: u16;
    /// Stable, machine-readable identifier, sent as `code`.
    const CODE: &'static str;
    /// Default human-readable message, sent as `detail`.
    const MESSAGE: &'static str;
    /// Name of the input this failure is about, sent as `field`.
    ///
    /// Leave it `None` on invalid credentials: naming `email` there confirms
    /// the address exists and turns the response into an account
    /// enumeration oracle.
    const FIELD: Option<&'static str> = None;
    /// Catalog key used to localize `detail`. `None` falls back to
    /// [`CODE`](Self::CODE) when the message is resolved.
    const MESSAGE_KEY: Option<&'static str> = None;
    /// One-line summary of the OpenAPI example. The derive takes the first
    /// line of the doc comment; empty falls back to the type name, as
    /// Python falls back to the class name without a docstring.
    const SUMMARY: &'static str = "";

    /// A representative `details`, shown in the OpenAPI example. Python's
    /// `details_example` class attribute.
    #[must_use]
    fn details_example() -> Details {
        Details::new()
    }

    /// The message of this instance. Defaults to [`MESSAGE`](Self::MESSAGE).
    fn message(&self) -> String {
        Self::MESSAGE.to_owned()
    }

    /// Structured context of this instance, sent as `details`.
    fn details(&self) -> Details {
        Details::new()
    }

    /// The input this instance blames. Defaults to [`FIELD`](Self::FIELD).
    fn field(&self) -> Option<String> {
        Self::FIELD.map(str::to_owned)
    }

    /// The catalog key of this instance. Defaults to
    /// [`MESSAGE_KEY`](Self::MESSAGE_KEY).
    fn message_key(&self) -> Option<String> {
        Self::MESSAGE_KEY.map(str::to_owned)
    }

    /// Values interpolated into the localized template.
    fn message_params(&self) -> MessageParams {
        MessageParams::new()
    }

    /// Extra HTTP headers of the response, in order.
    fn headers(&self) -> Vec<(String, String)> {
        Vec::new()
    }
}

/// Any [`AppException`], erased to its values, ready to become a response.
///
/// It is also the Python `AppException` used directly: build one with a
/// struct literal and `..Default::default()`, which answers `500
/// INTERNAL_SERVER_ERROR` like the Python class with no arguments.
///
/// The response body is the SDK error envelope, byte for byte the one the
/// Python SDK sends:
///
/// ```json
/// {"detail":"<message>","code":"<code>","details":{},"field":"<input>"}
/// ```
///
/// `field` is absent, not `null`, when the error names no input.
///
/// ```
/// use tempest_rust_sdk::AppError;
///
/// let error = AppError {
///     status_code: 418,
///     code: "CUSTOM".to_owned(),
///     message: "Custom failure".to_owned(),
///     ..Default::default()
/// };
/// assert_eq!(error.envelope(), r#"{"detail":"Custom failure","code":"CUSTOM","details":{}}"#);
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct AppError {
    /// HTTP status code. A value outside `100..=999` answers 500.
    pub status_code: u16,
    /// Stable, machine-readable identifier.
    pub code: String,
    /// Human-readable message, sent as `detail`.
    pub message: String,
    /// Catalog key to localize against. `None` falls back to `code`.
    pub message_key: Option<String>,
    /// Values interpolated into the localized template.
    pub message_params: MessageParams,
    /// Structured context, sent as `details`.
    pub details: Details,
    /// The input this failure is about, sent as `field` when set.
    pub field: Option<String>,
    /// Extra HTTP headers, in order. A pair whose name or value is not a
    /// valid HTTP header is left out of the response.
    pub headers: Vec<(String, String)>,
}

impl Default for AppError {
    fn default() -> Self {
        Self {
            status_code: 500,
            code: "INTERNAL_SERVER_ERROR".to_owned(),
            message: "Internal server error".to_owned(),
            message_key: None,
            message_params: MessageParams::new(),
            details: Details::new(),
            field: None,
            headers: Vec::new(),
        }
    }
}

/// The serialized shape of the envelope, in the Python key order.
#[derive(Serialize)]
struct Envelope<'a> {
    detail: &'a str,
    code: &'a str,
    details: &'a Details,
    #[serde(skip_serializing_if = "Option::is_none")]
    field: Option<&'a str>,
}

impl AppError {
    /// Serialize the error envelope with `detail` as given.
    ///
    /// The localizing layer calls this with the translated message; the
    /// plain [`envelope`](Self::envelope) uses [`message`](Self::message).
    #[must_use]
    pub fn envelope_with_detail(&self, detail: &str) -> String {
        let envelope: Envelope<'_> = Envelope {
            detail,
            code: &self.code,
            details: &self.details,
            field: self.field.as_deref(),
        };
        serde_json::to_string(&envelope).unwrap_or_else(|_| {
            String::from(
                r#"{"detail":"Internal server error","code":"INTERNAL_SERVER_ERROR","details":{}}"#,
            )
        })
    }

    /// Serialize the error envelope, compact, in the Python key order.
    #[must_use]
    pub fn envelope(&self) -> String {
        self.envelope_with_detail(&self.message)
    }

    /// The status as an [`axum::http::StatusCode`], 500 when out of range.
    #[must_use]
    pub fn status(&self) -> StatusCode {
        StatusCode::from_u16(self.status_code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
    }
}

impl fmt::Display for AppError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for AppError {}

impl<E: AppException> From<E> for AppError {
    fn from(exception: E) -> Self {
        let message: String = exception.message();
        Self {
            status_code: E::STATUS_CODE,
            code: E::CODE.to_owned(),
            message: if message.is_empty() {
                E::MESSAGE.to_owned()
            } else {
                message
            },
            message_key: exception.message_key(),
            message_params: exception.message_params(),
            details: exception.details(),
            field: exception.field(),
            headers: exception.headers(),
        }
    }
}

impl IntoResponse for AppError {
    /// The envelope, its headers and, as a response extension, the error
    /// itself, which the `api` layer reads to localize and log it.
    fn into_response(self) -> Response {
        let mut response: Response = (self.status(), self.envelope()).into_response();
        response.extensions_mut().insert(self.clone());
        let headers = response.headers_mut();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        for (name, value) in &self.headers {
            if let (Ok(name), Ok(value)) = (
                HeaderName::try_from(name.as_str()),
                HeaderValue::try_from(value.as_str()),
            ) {
                headers.insert(name, value);
            }
        }
        response
    }
}

/// The configuration missing from the extensions: a wiring error, `500`.
#[cfg(feature = "api")]
pub(crate) fn missing_extension(name: &str) -> AppError {
    tracing::error!(
        extension = name,
        "the extractor needs the extension; add .layer(Extension(...))"
    );
    AppError::default()
}
