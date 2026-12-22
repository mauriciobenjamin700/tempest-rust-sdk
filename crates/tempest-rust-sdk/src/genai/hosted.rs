//! What the hosted providers share: the typed error, the `data:` lines and
//! the schema Anthropic accepts.

use std::fmt;

use serde_json::{Map, Value};

use crate::python::strip;

/// The HTTP status each Anthropic error type stands for, for an error that
/// arrives inside a stream whose `200` was already sent.
pub const ANTHROPIC_STREAM_ERROR_STATUS: [(&str, u16); 11] = [
    ("invalid_request_error", 400),
    ("authentication_error", 401),
    ("billing_error", 402),
    ("permission_error", 403),
    ("not_found_error", 404),
    ("conflict_error", 409),
    ("request_too_large", 413),
    ("rate_limit_error", 429),
    ("api_error", 500),
    ("timeout_error", 504),
    ("overloaded_error", 529),
];

/// What to do about a [`HostedApiError`]: Python's subclasses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HostedErrorKind {
    /// `401` or `403`: the key was refused, and will be again.
    Authentication,
    /// `429`: wait [`HostedApiError::retry_after`] and repeat.
    RateLimit,
    /// `5xx`: repeat later, or use another provider.
    Server,
    /// Any other status: the request itself is wrong.
    Other,
}

impl HostedErrorKind {
    /// The kind of a status.
    #[must_use]
    pub const fn from_status(status: u16) -> Self {
        match status {
            401 | 403 => Self::Authentication,
            429 => Self::RateLimit,
            500.. => Self::Server,
            _ => Self::Other,
        }
    }
}

/// A hosted provider answered with an error: Python's `HostedAPIError`.
#[derive(Clone, PartialEq)]
pub struct HostedApiError {
    /// What to do about it.
    pub kind: HostedErrorKind,
    /// Which backend failed: `anthropic`, `openai`.
    pub provider: String,
    /// The HTTP status; inside a stream, the one
    /// [`ANTHROPIC_STREAM_ERROR_STATUS`] gives the error type.
    pub status_code: u16,
    /// The provider's error type, when the body has one.
    pub error_type: Option<String>,
    /// The provider's message, or the start of the body when it is not the
    /// documented JSON.
    pub detail: String,
    /// The provider's id of the request, for a support ticket.
    pub request_id: Option<String>,
    /// Seconds the provider asked to wait, when `retry-after` is a number.
    pub retry_after: Option<f64>,
    /// Whether the error came inside a stream already open.
    pub mid_stream: bool,
    /// Whether `detail` is the raw body, which is not shown.
    raw_detail: bool,
}

impl HostedApiError {
    /// `(type: detail)`, `(detail)` or nothing. A raw body stays out of
    /// it: it can repeat the request.
    fn label(&self) -> String {
        match (&self.error_type, self.raw_detail) {
            (Some(error_type), true) => format!(" ({error_type})"),
            (Some(error_type), false) => format!(" ({error_type}: {})", self.detail),
            (None, true) => String::new(),
            (None, false) => format!(" ({})", self.detail),
        }
    }
}

#[cfg(feature = "genai-hosted")]
impl HostedApiError {
    /// The error with `secret` masked, for a provider that repeats the key
    /// it refused.
    pub(super) fn masking(mut self, secret: &str) -> Self {
        self.detail = self.detail.replace(secret, "***");
        self
    }
}

impl fmt::Display for HostedApiError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.mid_stream {
            write!(formatter, "{} failed mid-stream", self.provider)?;
        } else {
            write!(formatter, "{} answered {}", self.provider, self.status_code)?;
        }
        formatter.write_str(&self.label())
    }
}

impl fmt::Debug for HostedApiError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HostedApiError")
            .field("kind", &self.kind)
            .field("message", &self.to_string())
            .field("request_id", &self.request_id)
            .field("retry_after", &self.retry_after)
            .finish_non_exhaustive()
    }
}

impl std::error::Error for HostedApiError {}

/// How many characters of a body that is not the documented JSON are kept.
#[cfg(feature = "http")]
const RAW_DETAIL_CHARS: usize = 500;

/// Translate an error reply into a [`HostedApiError`]. Anthropic's body and
/// `OpenAI`'s nest the same two fields under the same key.
#[cfg(feature = "http")]
#[must_use]
pub fn hosted_error(provider: &str, response: &crate::http_client::HttpResponse) -> HostedApiError {
    use crate::python::{is_truthy, str_value};

    let body: Map<String, Value> = match serde_json::from_slice(&response.content) {
        Ok(Value::Object(body)) => body,
        _ => Map::new(),
    };
    let field = |name: &str| -> Option<String> {
        body.get("error")
            .and_then(|error| error.get(name))
            .filter(|value| is_truthy(value))
            .map(str_value)
    };
    let header = |name: &str| -> Option<&str> {
        response
            .headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .filter(|value| !value.is_empty())
    };
    let message: Option<String> = field("message");
    let raw_detail: bool = message.is_none();
    HostedApiError {
        kind: HostedErrorKind::from_status(response.status),
        provider: provider.to_owned(),
        status_code: response.status,
        error_type: field("type"),
        detail: message.unwrap_or_else(|| response.text().chars().take(RAW_DETAIL_CHARS).collect()),
        request_id: header("request-id").map(str::to_owned).or_else(|| {
            body.get("request_id")
                .filter(|value| is_truthy(value))
                .map(str_value)
        }),
        retry_after: header("retry-after").and_then(|seconds| seconds.trim().parse::<f64>().ok()),
        mid_stream: false,
        raw_detail,
    }
}

/// Refuse a reply that is not `2xx`.
///
/// # Errors
///
/// [`hosted_error`] of the reply.
#[cfg(feature = "http")]
pub fn raise_for_hosted_status(
    provider: &str,
    response: &crate::http_client::HttpResponse,
) -> Result<(), HostedApiError> {
    if response.is_success() {
        Ok(())
    } else {
        Err(hosted_error(provider, response))
    }
}

/// The error a provider reported inside a stream. A type missing from
/// [`ANTHROPIC_STREAM_ERROR_STATUS`] is a `500`.
#[must_use]
pub fn stream_error(provider: &str, error_type: &str, detail: &str) -> HostedApiError {
    let status: u16 = ANTHROPIC_STREAM_ERROR_STATUS
        .iter()
        .find(|(name, _)| *name == error_type)
        .map_or(500, |(_, status)| *status);
    HostedApiError {
        kind: HostedErrorKind::from_status(status),
        provider: provider.to_owned(),
        status_code: status,
        error_type: Some(error_type.to_owned()),
        detail: detail.to_owned(),
        request_id: None,
        retry_after: None,
        mid_stream: true,
        raw_detail: false,
    }
}

/// The JSON object of one `data:` line of an event stream. Anything else (an
/// `event:` line, a comment, `[DONE]`, a line that is not JSON) is `None`:
/// a keep-alive must not end a generation.
#[must_use]
pub fn sse_data(line: &str) -> Option<Map<String, Value>> {
    let payload: &str = strip(strip(line).strip_prefix("data:")?);
    match serde_json::from_str(payload) {
        Ok(Value::Object(object)) => Some(object),
        _ => None,
    }
}

/// Constraints Anthropic's structured outputs refuse. The reply is still
/// checked against the whole schema on this side.
const UNSUPPORTED_SCHEMA_KEYWORDS: [&str; 9] = [
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "multipleOf",
    "minLength",
    "maxLength",
    "maxItems",
    "uniqueItems",
];

/// The schema with every object closed (`additionalProperties: false`) and
/// without the constraints Anthropic refuses.
#[must_use]
pub fn strict_json_schema(schema: &Value) -> Value {
    let mut adapted: Value = schema.clone();
    close_schema(&mut adapted);
    adapted
}

fn close_schema(node: &mut Value) {
    let Value::Object(node) = node else {
        return;
    };
    for keyword in UNSUPPORTED_SCHEMA_KEYWORDS {
        node.shift_remove(keyword);
    }
    if node
        .get("minItems")
        .and_then(Value::as_i64)
        .is_some_and(|least| least > 1)
    {
        node.shift_remove("minItems");
    }
    let is_object: bool = node.get("type").is_some_and(|kind| kind == "object")
        || node.get("properties").is_some_and(Value::is_object);
    if is_object
        && !node
            .get("additionalProperties")
            .is_some_and(Value::is_object)
    {
        node.insert("additionalProperties".to_owned(), Value::Bool(false));
    }
    for keyword in ["properties", "$defs", "definitions"] {
        if let Some(Value::Object(children)) = node.get_mut(keyword) {
            children.values_mut().for_each(close_schema);
        }
    }
    for keyword in ["anyOf", "allOf", "oneOf", "prefixItems"] {
        if let Some(Value::Array(children)) = node.get_mut(keyword) {
            children.iter_mut().for_each(close_schema);
        }
    }
    for keyword in ["items", "additionalProperties", "not"] {
        if let Some(child) = node.get_mut(keyword) {
            close_schema(child);
        }
    }
}
