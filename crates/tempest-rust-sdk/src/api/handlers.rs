//! Turn every failure of a request into the SDK's error envelope.

use std::any::Any;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::Router;
use axum::body::{Body, HttpBody};
use axum::extract::{MatchedPath, Request};
use axum::http::header::{CONTENT_LENGTH, CONTENT_TYPE};
use axum::http::{HeaderValue, Method, StatusCode};
use axum::response::Response;
use serde_json::{Map, Value, json};
use tower::{Layer, Service};

use super::extract::RequestValidationError;
use super::locale::{LocaleResolver, resolve_request_locale};
use super::request_id::get_request_id;
use crate::core::BoxError;
use crate::exceptions::{
    AppError, DEFAULT_LOCALE, MessageCatalog, MessageParams, VALIDATION_KEY_PREFIX,
};
use crate::python;
use crate::schemas::ValidationErrorItem;

/// The envelope `code` of a bare error status, per status.
///
/// Declared, not derived: several exceptions share a status, so no status
/// names a single code. A status absent here answers `HTTP_<status>`.
pub const STATUS_ERROR_CODES: [(u16, &str); 8] = [
    (401, "UNAUTHORIZED"),
    (403, "FORBIDDEN"),
    (404, "NOT_FOUND"),
    (409, "CONFLICT"),
    (413, "FILE_TOO_LARGE"),
    (415, "INVALID_FILE_TYPE"),
    (422, "VALIDATION_ERROR"),
    (429, "TOO_MANY_REQUESTS"),
];

/// The envelope `code` of a bare client error status.
#[must_use]
pub fn client_error_code(status: u16) -> String {
    STATUS_ERROR_CODES
        .iter()
        .find(|(known, _)| *known == status)
        .map_or_else(|| format!("HTTP_{status}"), |(_, code)| (*code).to_owned())
}

/// A `5xx` the handlers answered, as [`ExceptionHandlerOptions::on_server_error`]
/// receives it: Python's `(request, exc)` pair, reduced to what outlives
/// the request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerError {
    /// The request method.
    pub method: String,
    /// The concrete path, query string excluded.
    pub path: String,
    /// The matched route's template (`/users/{user_id}`), `None` when no
    /// route matched.
    pub route: Option<String>,
    /// The status answered.
    pub status: u16,
    /// What failed: `"panic"` for a panic, the error `code` for an
    /// [`AppError`], `"HTTPException"` for a bare `5xx` status.
    pub kind: String,
    /// Python's `str(exc)`: the panic message, `"<status>: <message>"` for
    /// an [`AppError`], `"<status>: <reason phrase>"` for a bare status.
    pub message: String,
    /// The request id bound while the request ran, if any.
    pub request_id: Option<String>,
}

/// What [`ExceptionHandlerOptions::on_server_error`] calls after a `5xx`.
pub type ServerErrorCallback =
    Arc<dyn Fn(ServerError) -> crate::core::BoxFuture<'static, Result<(), BoxError>> + Send + Sync>;

/// How [`register_exception_handlers`] writes error responses.
#[derive(Clone)]
pub struct ExceptionHandlerOptions {
    /// Translates `detail`. `None` keeps every message as raised.
    pub catalog: Option<Arc<MessageCatalog>>,
    /// Locale used when the request names none the catalog has.
    pub default_locale: String,
    /// Picks the locale before `Accept-Language` is read.
    pub locale_resolver: Option<LocaleResolver>,
    /// Answer a bare 4xx status (a route that does not exist, a method the
    /// route does not take) with the full envelope instead of only
    /// `{"detail": ...}`.
    pub envelope_client_errors: bool,
    /// Answer a request validation failure with the full envelope
    /// (`VALIDATION_ERROR`, items under `details.errors`) instead of
    /// FastAPI's `{"detail": [...]}`. `envelope_client_errors` turns it on
    /// too, as in Python.
    pub envelope_validation_errors: bool,
    /// Called with the [`ServerError`] after any `5xx` response is built,
    /// on a task of its own, so it never delays or alters the response.
    /// Fires on the three `5xx` paths (panic, [`AppError`] with a `5xx`
    /// status, bare `5xx` status) and never on a `4xx`; an `Err` is logged.
    /// See [`make_server_error_alert`](crate::alerts::make_server_error_alert).
    pub on_server_error: Option<ServerErrorCallback>,
}

impl Default for ExceptionHandlerOptions {
    fn default() -> Self {
        Self {
            catalog: None,
            default_locale: DEFAULT_LOCALE.to_owned(),
            locale_resolver: None,
            envelope_client_errors: false,
            envelope_validation_errors: false,
            on_server_error: None,
        }
    }
}

impl std::fmt::Debug for ExceptionHandlerOptions {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ExceptionHandlerOptions")
            .field("catalog", &self.catalog.is_some())
            .field("default_locale", &self.default_locale)
            .field("locale_resolver", &self.locale_resolver.is_some())
            .field("envelope_client_errors", &self.envelope_client_errors)
            .field(
                "envelope_validation_errors",
                &self.envelope_validation_errors,
            )
            .field("on_server_error", &self.on_server_error.is_some())
            .finish()
    }
}

/// Wrap a router so every failure answers the SDK's error envelope.
///
/// - An [`AppError`] keeps its envelope; with a catalog, `detail` is
///   translated to the request's locale.
/// - A panic becomes `500 INTERNAL_SERVER_ERROR` with the request id in
///   `details`, and is logged; its message never reaches the client.
/// - A bare error status with an empty body (no route, wrong method, a
///   handler returning only a [`StatusCode`]) gets a JSON body.
///
/// Add [`RequestIdMiddleware`](super::RequestIdMiddleware) **after** this
/// call, so it wraps the handlers.
///
/// ```
/// use axum::{Router, routing::get};
/// use tempest_rust_sdk::api::{ExceptionHandlerOptions, RequestIdMiddleware, register_exception_handlers};
/// use tempest_rust_sdk::NotFoundException;
///
/// async fn missing() -> Result<String, tempest_rust_sdk::AppError> {
///     Err(NotFoundException::default().into())
/// }
///
/// let routes: Router = Router::new().route("/items/7", get(missing));
/// let app: Router = register_exception_handlers(routes, ExceptionHandlerOptions::default())
///     .layer(RequestIdMiddleware::default());
/// ```
pub fn register_exception_handlers<S>(
    router: Router<S>,
    options: ExceptionHandlerOptions,
) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    router.layer(ExceptionHandlerLayer {
        options: Arc::new(options),
    })
}

/// The layer [`register_exception_handlers`] adds.
#[derive(Debug, Clone)]
pub struct ExceptionHandlerLayer {
    options: Arc<ExceptionHandlerOptions>,
}

impl ExceptionHandlerLayer {
    /// A layer for a stack built by hand instead of through
    /// [`register_exception_handlers`].
    #[must_use]
    pub fn new(options: ExceptionHandlerOptions) -> Self {
        Self {
            options: Arc::new(options),
        }
    }
}

impl<S> Layer<S> for ExceptionHandlerLayer {
    type Service = ExceptionHandlerService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        ExceptionHandlerService {
            inner,
            options: Arc::clone(&self.options),
        }
    }
}

/// The service [`ExceptionHandlerLayer`] wraps around the app.
#[derive(Debug, Clone)]
pub struct ExceptionHandlerService<S> {
    inner: S,
    options: Arc<ExceptionHandlerOptions>,
}

/// What the handlers need from the request once it is gone.
struct RequestFacts {
    method: Method,
    path: String,
    route: Option<String>,
    header_request_id: Option<String>,
    locale: Option<String>,
    options: Arc<ExceptionHandlerOptions>,
}

impl RequestFacts {
    fn request_id(&self) -> Option<String> {
        get_request_id().or_else(|| self.header_request_id.clone())
    }

    /// Hand the failure to `on_server_error` on a task of its own.
    fn report(&self, status: u16, kind: String, message: String) {
        let Some(callback) = self.options.on_server_error.clone() else {
            return;
        };
        let error: ServerError = ServerError {
            method: self.method.to_string(),
            path: self.path.clone(),
            route: self.route.clone(),
            status,
            kind,
            message,
            request_id: self.request_id(),
        };
        let (method, path): (String, String) = (error.method.clone(), error.path.clone());
        tokio::spawn(async move {
            if let Err(error) = callback(error).await {
                tracing::error!(
                    error = %error,
                    "on_server_error callback failed while reporting {method} {path}"
                );
            }
        });
    }

    fn id_details(&self) -> Map<String, Value> {
        self.request_id()
            .map(|id| Map::from_iter([("request_id".to_owned(), Value::from(id))]))
            .unwrap_or_default()
    }

    fn translate(&self, key: &str, error: Option<&AppError>) -> Option<String> {
        let catalog: &MessageCatalog = self.options.catalog.as_deref()?;
        catalog.resolve(
            key,
            self.locale.as_deref()?,
            error.map(|error| &error.message_params),
        )
    }
}

type BoxFuture<T, E> = Pin<Box<dyn Future<Output = Result<T, E>> + Send>>;

impl<S> Service<Request> for ExceptionHandlerService<S>
where
    S: Service<Request, Response = Response> + Send + 'static,
    S::Future: Send + 'static,
    S::Error: Send + 'static,
{
    type Response = Response;
    type Error = S::Error;
    type Future = BoxFuture<Response, S::Error>;

    fn poll_ready(&mut self, context: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(context)
    }

    fn call(&mut self, request: Request) -> Self::Future {
        let options: Arc<ExceptionHandlerOptions> = Arc::clone(&self.options);
        let facts: RequestFacts = RequestFacts {
            method: request.method().clone(),
            path: request.uri().path().to_owned(),
            route: request
                .extensions()
                .get::<MatchedPath>()
                .map(|matched| matched.as_str().to_owned()),
            header_request_id: request
                .headers()
                .get("x-request-id")
                .and_then(|value| value.to_str().ok())
                .map(ToOwned::to_owned),
            locale: options.catalog.as_deref().map(|catalog| {
                resolve_request_locale(
                    &request,
                    catalog,
                    &options.default_locale,
                    options.locale_resolver.as_ref(),
                )
            }),
            options,
        };
        let future: CatchUnwind<S::Future> = CatchUnwind(Box::pin(self.inner.call(request)));
        Box::pin(async move {
            match future.await {
                Ok(Ok(response)) => Ok(handle_response(&facts, response)),
                Ok(Err(error)) => Err(error),
                Err(panic) => Ok(unhandled(&facts, panic.as_ref())),
            }
        })
    }
}

/// Polls a future and turns a panic into an `Err` carrying its payload.
pub(super) struct CatchUnwind<F>(pub(super) Pin<Box<F>>);

impl<F: Future> Future for CatchUnwind<F> {
    type Output = Result<F::Output, Box<dyn Any + Send>>;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        let inner: Pin<&mut F> = self.get_mut().0.as_mut();
        match std::panic::catch_unwind(AssertUnwindSafe(|| inner.poll(context))) {
            Ok(Poll::Pending) => Poll::Pending,
            Ok(Poll::Ready(output)) => Poll::Ready(Ok(output)),
            Err(panic) => Poll::Ready(Err(panic)),
        }
    }
}

fn panic_message(panic: &(dyn Any + Send)) -> &str {
    panic
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("<non-string panic payload>")
}

fn json_response(status: StatusCode, body: &Value) -> Response {
    let mut response: Response = Response::new(Body::from(body.to_string()));
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}

fn replace_body(mut response: Response, body: String) -> Response {
    response.headers_mut().remove(CONTENT_LENGTH);
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    *response.body_mut() = Body::from(body);
    response
}

fn unhandled(facts: &RequestFacts, panic: &(dyn Any + Send)) -> Response {
    let message: &str = panic_message(panic);
    tracing::error!(
        request_id = facts.request_id(),
        path = facts.path,
        panic = message,
        http_500 = true,
        "Unhandled exception during {} {}",
        facts.method,
        facts.path,
    );
    #[cfg(feature = "otel")]
    {
        use opentelemetry::KeyValue;
        use opentelemetry::trace::{Status, TraceContextExt as _};
        let context: opentelemetry::Context = opentelemetry::Context::current();
        let span = context.span();
        if span.is_recording() {
            span.add_event(
                "exception",
                vec![
                    KeyValue::new("exception.type", "panic"),
                    KeyValue::new("exception.message", message.to_owned()),
                    KeyValue::new("exception.escaped", "False"),
                ],
            );
            span.set_status(Status::error(""));
        }
    }
    facts.report(500, "panic".to_owned(), message.to_owned());
    json_response(
        StatusCode::INTERNAL_SERVER_ERROR,
        &json!({
            "detail": "Internal server error",
            "code": "INTERNAL_SERVER_ERROR",
            "details": facts.id_details(),
        }),
    )
}

/// Marks a response whose empty error status is the answer itself (a
/// `416` with its `Content-Range`), so the bare-status envelope leaves it
/// alone: Starlette only wraps a raised `HTTPException`, never a returned
/// `Response`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DeliberateStatus;

fn handle_response(facts: &RequestFacts, response: Response) -> Response {
    if let Some(error) = response.extensions().get::<AppError>().cloned() {
        return app_error(facts, response, &error);
    }
    if let Some(error) = response
        .extensions()
        .get::<RequestValidationError>()
        .cloned()
    {
        return validation_error(facts, response, &error);
    }
    let status: StatusCode = response.status();
    let bare: bool = status.as_u16() >= 400
        && response.extensions().get::<DeliberateStatus>().is_none()
        && !response.headers().contains_key(CONTENT_TYPE)
        && response.body().size_hint().exact() == Some(0);
    if bare {
        bare_status(facts, response)
    } else {
        response
    }
}

fn app_error(facts: &RequestFacts, response: Response, error: &AppError) -> Response {
    if error.status_code >= 500 {
        tracing::error!(
            request_id = facts.request_id(),
            path = facts.path,
            status_code = error.status_code,
            code = error.code,
            http_500 = true,
            "AppException {} ({}) during {} {}: {}",
            error.status_code,
            error.code,
            facts.method,
            facts.path,
            error.message,
        );
        facts.report(
            error.status_code,
            error.code.clone(),
            format!("{}: {}", error.status_code, error.message),
        );
    } else {
        tracing::info!(
            request_id = facts.request_id(),
            path = facts.path,
            status_code = error.status_code,
            code = error.code,
            "AppException {} ({}) during {} {}: {}",
            error.status_code,
            error.code,
            facts.method,
            facts.path,
            error.message,
        );
    }
    let key: &str = error.message_key.as_deref().unwrap_or(&error.code);
    match facts.translate(key, Some(error)) {
        Some(detail) => replace_body(response, error.envelope_with_detail(&detail)),
        None => response,
    }
}

/// pydantic `ctx` values as Python's `str()` writes them, for the catalog.
fn ctx_params(ctx: Option<&Map<String, Value>>) -> MessageParams {
    ctx.map(|ctx| {
        ctx.iter()
            .map(|(key, value)| (key.clone(), python::str_value(value)))
            .collect()
    })
    .unwrap_or_default()
}

/// The localized message of one error item: `VALIDATION.<type>`, or
/// `VALIDATION.INVALID_VALUE` when the template exists but its params do
/// not fit, or `None` to keep Pydantic's message.
fn localize_item(facts: &RequestFacts, item: &ValidationErrorItem) -> Option<String> {
    let catalog: &MessageCatalog = facts.options.catalog.as_deref()?;
    let locale: &str = facts.locale.as_deref()?;
    let key: String = format!("{VALIDATION_KEY_PREFIX}{}", item.error_type);
    let params: MessageParams = ctx_params(item.ctx.as_ref());
    catalog.resolve(&key, locale, Some(&params)).or_else(|| {
        catalog.template(&key, locale)?;
        catalog.resolve(
            &format!("{VALIDATION_KEY_PREFIX}INVALID_VALUE"),
            locale,
            None,
        )
    })
}

fn validation_error(
    facts: &RequestFacts,
    response: Response,
    error: &RequestValidationError,
) -> Response {
    tracing::info!(
        request_id = facts.request_id(),
        path = facts.path,
        status_code = 422,
        code = "VALIDATION_ERROR",
        "Request validation failed during {} {}: {} error(s)",
        facts.method,
        facts.path,
        error.errors.len(),
    );
    let options: &ExceptionHandlerOptions = &facts.options;
    if !(options.envelope_validation_errors || options.envelope_client_errors) {
        return response;
    }
    let errors: Vec<Value> = error
        .errors
        .iter()
        .map(|item| {
            json!({
                "loc": item.loc,
                "type": item.error_type,
                "msg": localize_item(facts, item).unwrap_or_else(|| item.msg.clone()),
            })
        })
        .collect();
    let mut details: Map<String, Value> =
        Map::from_iter([("errors".to_owned(), Value::Array(errors))]);
    details.extend(facts.id_details());
    let body: Value = json!({
        "detail": facts
            .translate("VALIDATION_ERROR", None)
            .unwrap_or_else(|| "Validation error".to_owned()),
        "code": "VALIDATION_ERROR",
        "details": details,
    });
    replace_body(response, body.to_string())
}

fn bare_status(facts: &RequestFacts, response: Response) -> Response {
    let status: StatusCode = response.status();
    let phrase: &str = status.canonical_reason().unwrap_or("Unknown Status");
    if status.is_server_error() {
        tracing::error!(
            request_id = facts.request_id(),
            path = facts.path,
            status_code = status.as_u16(),
            http_500 = true,
            "HTTPException {} during {} {}: {}",
            status.as_u16(),
            facts.method,
            facts.path,
            phrase,
        );
        facts.report(
            status.as_u16(),
            "HTTPException".to_owned(),
            format!("{}: {phrase}", status.as_u16()),
        );
        let body: Value = json!({
            "detail": phrase,
            "code": "INTERNAL_SERVER_ERROR",
            "details": facts.id_details(),
        });
        return replace_body(response, body.to_string());
    }
    let code: String = client_error_code(status.as_u16());
    tracing::info!(
        request_id = facts.request_id(),
        path = facts.path,
        status_code = status.as_u16(),
        code = code,
        "HTTPException {} during {} {}: {}",
        status.as_u16(),
        facts.method,
        facts.path,
        phrase,
    );
    let body: Value = if facts.options.envelope_client_errors {
        json!({
            "detail": facts.translate(&code, None).unwrap_or_else(|| phrase.to_owned()),
            "code": code,
            "details": facts.id_details(),
        })
    } else {
        json!({"detail": phrase})
    };
    replace_body(response, body.to_string())
}

#[cfg(test)]
mod tests {
    use super::client_error_code;

    #[test]
    fn an_unlisted_status_gets_a_generic_code() {
        assert_eq!(client_error_code(404), "NOT_FOUND");
        assert_eq!(client_error_code(405), "HTTP_405");
        assert_eq!(client_error_code(400), "HTTP_400");
    }
}
