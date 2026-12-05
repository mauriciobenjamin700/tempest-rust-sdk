//! The `X-Request-ID` correlation id.

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use axum::extract::Request;
use axum::http::{HeaderName, HeaderValue};
use axum::response::Response;
use tower::{Layer, Service};

/// The header read and echoed by default.
pub const REQUEST_ID_HEADER: &str = "X-Request-ID";

/// Longest inbound request id kept, in bytes.
pub const MAX_REQUEST_ID_LENGTH: usize = 128;

tokio::task_local! {
    static REQUEST_ID: String;
}

/// The request id bound to the running request, if any.
///
/// Set by [`RequestIdMiddleware`] for the whole handling of a request, so
/// logs and error envelopes written anywhere below it can carry the id.
#[must_use]
pub fn get_request_id() -> Option<String> {
    REQUEST_ID.try_with(Clone::clone).ok()
}

/// Whether an inbound id is safe to keep and echo.
///
/// The Python whitelist `^[A-Za-z0-9._\-:+/=]{1,128}$`: printable ASCII
/// without whitespace or control characters, so the id cannot forge a log
/// line or a response header. UUIDs, ULIDs and base64 trace ids pass.
#[must_use]
pub fn is_valid_request_id(value: &str) -> bool {
    (1..=MAX_REQUEST_ID_LENGTH).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-:+/=".contains(&byte))
}

/// The request id of a request, as a request extension.
///
/// ```
/// use axum::{Extension, Router, routing::get};
/// use tempest_rust_sdk::api::{RequestId, RequestIdMiddleware};
///
/// async fn show(Extension(RequestId(id)): Extension<RequestId>) -> String {
///     id
/// }
///
/// let app: Router = Router::new()
///     .route("/", get(show))
///     .layer(RequestIdMiddleware::default());
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestId(pub String);

/// Bind an `X-Request-ID` to every request and echo it on the response.
///
/// Keeps the inbound header when [`is_valid_request_id`] accepts it and
/// generates a UUID v4 otherwise. The id is available to the handler as the
/// [`RequestId`] extension and, anywhere in the request's task, through
/// [`get_request_id`].
///
/// Add it **after** [`register_exception_handlers`](super::register_exception_handlers),
/// so it wraps them and the error envelopes see the id.
#[derive(Debug, Clone)]
pub struct RequestIdMiddleware {
    header_name: HeaderName,
}

impl Default for RequestIdMiddleware {
    fn default() -> Self {
        Self {
            header_name: HeaderName::from_static("x-request-id"),
        }
    }
}

impl RequestIdMiddleware {
    /// Read and write `header_name` instead of `X-Request-ID`.
    #[must_use]
    pub const fn with_header(header_name: HeaderName) -> Self {
        Self { header_name }
    }
}

impl<S> Layer<S> for RequestIdMiddleware {
    type Service = RequestIdService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        RequestIdService {
            inner,
            header_name: self.header_name.clone(),
        }
    }
}

/// The service [`RequestIdMiddleware`] wraps around the app.
#[derive(Debug, Clone)]
pub struct RequestIdService<S> {
    inner: S,
    header_name: HeaderName,
}

type BoxFuture<T, E> = Pin<Box<dyn Future<Output = Result<T, E>> + Send>>;

impl<S> Service<Request> for RequestIdService<S>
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

    fn call(&mut self, mut request: Request) -> Self::Future {
        let id: String = request
            .headers()
            .get(&self.header_name)
            .and_then(|value| value.to_str().ok())
            .filter(|value| is_valid_request_id(value))
            .map_or_else(|| uuid::Uuid::new_v4().to_string(), ToOwned::to_owned);
        request.extensions_mut().insert(RequestId(id.clone()));
        let header_name: HeaderName = self.header_name.clone();
        let future: S::Future = self.inner.call(request);
        Box::pin(REQUEST_ID.scope(id.clone(), async move {
            let mut response: Response = future.await?;
            if let Ok(value) = HeaderValue::try_from(id) {
                response.headers_mut().insert(header_name, value);
            }
            Ok(response)
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_REQUEST_ID_LENGTH, is_valid_request_id};

    #[test]
    fn the_whitelist_is_the_python_one() {
        assert!(is_valid_request_id("req-42"));
        assert!(is_valid_request_id("A-z_0.9:+/="));
        assert!(is_valid_request_id(&"a".repeat(MAX_REQUEST_ID_LENGTH)));
        assert!(!is_valid_request_id(&"a".repeat(MAX_REQUEST_ID_LENGTH + 1)));
        assert!(!is_valid_request_id(""));
        assert!(!is_valid_request_id("has space"));
        assert!(!is_valid_request_id("line\r\nbreak"));
        assert!(!is_valid_request_id("acentuação"));
    }
}
