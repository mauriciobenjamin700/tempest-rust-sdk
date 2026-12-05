//! Reject oversize request bodies before the app pays for them.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};

use axum::body::{Body, Bytes};
use axum::extract::Request;
use axum::http::header::{CONTENT_LENGTH, CONTENT_TYPE};
use axum::http::{HeaderValue, StatusCode};
use axum::response::Response;
use http_body::{Frame, SizeHint};
use tower::{Layer, Service};

use super::exempt::PathExemption;

/// The `detail` of the `413` answer.
pub const REQUEST_BODY_TOO_LARGE_MESSAGE: &str = "Request body too large.";

/// Cap the request body, the Python `BodySizeLimitMiddleware`.
///
/// Two checks, as in Python. A `Content-Length` above `max_bytes` is
/// answered at once, without reading a byte. A chunked or lying request is
/// counted as the app reads it: once the count passes the cap, the body
/// ends in an error and the app's answer, whatever it is, is replaced by the
/// `413`. A handler that never reads the body keeps its answer.
///
/// The answer is the SDK envelope:
/// `{"detail":"Request body too large.","code":"REQUEST_BODY_TOO_LARGE","details":{"max_bytes":N}}`.
///
/// ```
/// use axum::{Router, routing::post};
/// use tempest_rust_sdk::api::BodySizeLimitMiddleware;
///
/// let app: Router = Router::new()
///     .route("/api/items", post(|body: String| async move { body }))
///     .route("/uploads/avatar", post(|| async { "stored" }))
///     .layer(BodySizeLimitMiddleware::new(1_048_576).exclude_prefixes(["/uploads"]));
/// ```
#[derive(Debug, Clone)]
pub struct BodySizeLimitMiddleware {
    max_bytes: u64,
    exemption: Arc<PathExemption>,
}

impl BodySizeLimitMiddleware {
    /// Cap bodies at `max_bytes`; `0` disables the check, as in Python
    /// (do not ship that to production).
    #[must_use]
    pub fn new(max_bytes: u64) -> Self {
        Self {
            max_bytes,
            exemption: Arc::new(PathExemption::default()),
        }
    }

    /// Skip paths that start with one of `prefixes`, Python's
    /// `exclude_paths`. The match is textual: `/uploads` also covers
    /// `/uploads-legacy`.
    #[must_use]
    pub fn exclude_prefixes<I, P>(mut self, prefixes: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: Into<String>,
    {
        self.exemption = Arc::new(PathExemption::new(
            Vec::new(),
            prefixes.into_iter().map(Into::into).collect(),
        ));
        self
    }
}

impl<S> Layer<S> for BodySizeLimitMiddleware {
    type Service = BodySizeLimitService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        BodySizeLimitService {
            inner,
            max_bytes: self.max_bytes,
            exemption: Arc::clone(&self.exemption),
        }
    }
}

/// The service [`BodySizeLimitMiddleware`] wraps around the app.
#[derive(Debug, Clone)]
pub struct BodySizeLimitService<S> {
    inner: S,
    max_bytes: u64,
    exemption: Arc<PathExemption>,
}

const PYTHON_WHITESPACE: &[u8] = b" \t\n\x0b\x0c\r\x1c\x1d\x1e\x1f\x85\xa0";

/// `int(value.decode("latin-1"))`, saturating: surrounding Python
/// whitespace, an optional sign, digits with single underscores between
/// them. `None` is Python's `ValueError`.
fn declared_length(value: &[u8]) -> Option<i128> {
    let start: usize = value
        .iter()
        .position(|byte| !PYTHON_WHITESPACE.contains(byte))?;
    let end: usize = value
        .iter()
        .rposition(|byte| !PYTHON_WHITESPACE.contains(byte))?;
    let trimmed: &[u8] = &value[start..=end];
    let (negative, digits): (bool, &[u8]) = match trimmed.split_first() {
        Some((b'-', rest)) => (true, rest),
        Some((b'+', rest)) => (false, rest),
        _ => (false, trimmed),
    };
    if digits.is_empty()
        || digits.first() == Some(&b'_')
        || digits.last() == Some(&b'_')
        || digits.windows(2).any(|pair| pair == b"__")
    {
        return None;
    }
    let mut total: i128 = 0;
    for byte in digits.iter().filter(|byte| **byte != b'_') {
        if !byte.is_ascii_digit() {
            return None;
        }
        total = total
            .saturating_mul(10)
            .saturating_add(i128::from(byte - b'0'));
    }
    Some(if negative { -total } else { total })
}

fn too_large(max_bytes: u64) -> Response {
    let body: String = serde_json::json!({
        "detail": REQUEST_BODY_TOO_LARGE_MESSAGE,
        "code": "REQUEST_BODY_TOO_LARGE",
        "details": {"max_bytes": max_bytes},
    })
    .to_string();
    let mut response: Response = Response::new(Body::from(body));
    *response.status_mut() = StatusCode::PAYLOAD_TOO_LARGE;
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}

/// The body grew past the cap while the app read it.
#[derive(Debug)]
struct BodyTooLarge;

impl std::fmt::Display for BodyTooLarge {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(REQUEST_BODY_TOO_LARGE_MESSAGE)
    }
}

impl std::error::Error for BodyTooLarge {}

struct CountedBody {
    inner: Body,
    seen: u64,
    max_bytes: u64,
    tripped: Arc<AtomicBool>,
}

impl http_body::Body for CountedBody {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        if self.tripped.load(Ordering::Relaxed) {
            return Poll::Ready(Some(Err(axum::Error::new(BodyTooLarge))));
        }
        let polled = Pin::new(&mut self.inner).poll_frame(context);
        if let Poll::Ready(Some(Ok(frame))) = &polled
            && let Some(data) = frame.data_ref()
        {
            let length: u64 = u64::try_from(data.len()).unwrap_or(u64::MAX);
            self.seen = self.seen.saturating_add(length);
            if self.seen > self.max_bytes {
                self.tripped.store(true, Ordering::Relaxed);
                return Poll::Ready(Some(Err(axum::Error::new(BodyTooLarge))));
            }
        }
        polled
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

type BoxFuture<T, E> = Pin<Box<dyn Future<Output = Result<T, E>> + Send>>;

impl<S> Service<Request> for BodySizeLimitService<S>
where
    S: Service<Request, Response = Response> + Send + 'static,
    S::Future: Send + 'static,
{
    type Response = Response;
    type Error = S::Error;
    type Future = BoxFuture<Response, S::Error>;

    fn poll_ready(&mut self, context: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(context)
    }

    fn call(&mut self, request: Request) -> Self::Future {
        if self.max_bytes == 0 || self.exemption.matches(request.uri().path()) {
            return Box::pin(self.inner.call(request));
        }
        let max_bytes: u64 = self.max_bytes;
        let declared: i128 = request
            .headers()
            .get(CONTENT_LENGTH)
            .and_then(|value| declared_length(value.as_bytes()))
            .unwrap_or(0);
        if declared > i128::from(max_bytes) {
            return Box::pin(async move { Ok(too_large(max_bytes)) });
        }
        let tripped: Arc<AtomicBool> = Arc::new(AtomicBool::new(false));
        let (parts, body) = request.into_parts();
        let counted: CountedBody = CountedBody {
            inner: body,
            seen: 0,
            max_bytes,
            tripped: Arc::clone(&tripped),
        };
        let future: S::Future = self
            .inner
            .call(Request::from_parts(parts, Body::new(counted)));
        Box::pin(async move {
            let response: Response = future.await?;
            if tripped.load(Ordering::Relaxed) {
                return Ok(too_large(max_bytes));
            }
            Ok(response)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::declared_length;

    #[test]
    fn the_declared_length_is_read_as_python_int() {
        assert_eq!(declared_length(b"42"), Some(42));
        assert_eq!(declared_length(b" +1_000\t"), Some(1000));
        assert_eq!(declared_length(b"-5"), Some(-5));
        assert_eq!(declared_length(b"\xa0007\x85"), Some(7));
        assert_eq!(declared_length(b"1__0"), None);
        assert_eq!(declared_length(b"_1"), None);
        assert_eq!(declared_length(b"1_"), None);
        assert_eq!(declared_length(b"1e3"), None);
        assert_eq!(declared_length(b""), None);
        assert_eq!(declared_length(b"   "), None);
        assert_eq!(declared_length(b"-"), None);
        assert_eq!(
            declared_length(b"99999999999999999999999999999999999999999999"),
            Some(i128::MAX)
        );
    }
}
