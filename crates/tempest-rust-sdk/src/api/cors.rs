//! Cross-origin resource sharing: a port of Starlette's `CORSMiddleware` as
//! configured by the Python SDK's `apply_cors`.

use std::collections::BTreeSet;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::body::Body;
use axum::extract::Request;
use axum::http::header::{CONTENT_TYPE, VARY};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::Response;
use fancy_regex::Regex;
use tower::{Layer, Service};

/// The methods `"*"` expands to, Starlette's `ALL_METHODS`.
pub const ALL_METHODS: [&str; 8] = [
    "DELETE", "GET", "HEAD", "OPTIONS", "PATCH", "POST", "PUT", "QUERY",
];

/// Request headers always allowed in a preflight, Starlette's
/// `SAFELISTED_HEADERS`.
pub const SAFELISTED_HEADERS: [&str; 4] = [
    "Accept",
    "Accept-Language",
    "Content-Language",
    "Content-Type",
];

const PREFLIGHT_VARY: &str = "Origin, Access-Control-Request-Method, Access-Control-Request-Headers, Access-Control-Request-Private-Network";
const TEXT_PLAIN: &str = "text/plain; charset=utf-8";
const ALLOW_ORIGIN: HeaderName = HeaderName::from_static("access-control-allow-origin");
const ALLOW_CREDENTIALS: HeaderName = HeaderName::from_static("access-control-allow-credentials");
const ALLOW_METHODS: HeaderName = HeaderName::from_static("access-control-allow-methods");
const ALLOW_HEADERS: HeaderName = HeaderName::from_static("access-control-allow-headers");
const EXPOSE_HEADERS: HeaderName = HeaderName::from_static("access-control-expose-headers");
const MAX_AGE: HeaderName = HeaderName::from_static("access-control-max-age");

/// What [`CorsLayer`] allows, the fields of the Python `CORSSettings`.
///
/// The default is the Python one: every origin, method and header, no
/// credentials, `X-Request-ID` exposed, a 600 s preflight cache.
///
/// ```
/// use tempest_rust_sdk::api::{CorsLayer, CorsOptions};
///
/// let layer: CorsLayer = CorsLayer::new(CorsOptions {
///     origins: vec!["https://app.example.com".to_owned()],
///     allow_credentials: true,
///     ..CorsOptions::default()
/// })
/// .unwrap();
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorsOptions {
    /// Allowed origins; `"*"` allows any.
    pub origins: Vec<String>,
    /// A pattern the whole `Origin` must match, for origins that vary per
    /// session (dev tunnels, preview deploys). `None` disables it.
    pub origin_regex: Option<String>,
    /// Send `Access-Control-Allow-Credentials: true`, and echo the origin
    /// instead of `*`.
    pub allow_credentials: bool,
    /// Allowed methods; `"*"` expands to [`ALL_METHODS`].
    pub allow_methods: Vec<String>,
    /// Allowed request headers; `"*"` mirrors whatever the preflight asks.
    pub allow_headers: Vec<String>,
    /// Response headers the browser may read.
    pub expose_headers: Vec<String>,
    /// Seconds a browser may cache a preflight answer.
    pub max_age: i64,
}

impl Default for CorsOptions {
    fn default() -> Self {
        Self {
            origins: vec!["*".to_owned()],
            origin_regex: None,
            allow_credentials: false,
            allow_methods: vec!["*".to_owned()],
            allow_headers: vec!["*".to_owned()],
            expose_headers: vec!["X-Request-ID".to_owned()],
            max_age: 600,
        }
    }
}

#[cfg(feature = "settings")]
impl From<&crate::settings::CorsSettings> for CorsOptions {
    /// The options `apply_cors(app, settings)` builds: an empty
    /// `cors_origin_regex` disables the pattern.
    fn from(settings: &crate::settings::CorsSettings) -> Self {
        Self {
            origins: settings.cors_origins.clone(),
            origin_regex: Some(settings.cors_origin_regex.clone())
                .filter(|regex| !regex.is_empty()),
            allow_credentials: settings.cors_allow_credentials,
            allow_methods: settings.cors_allow_methods.clone(),
            allow_headers: settings.cors_allow_headers.clone(),
            expose_headers: settings.cors_expose_headers.clone(),
            max_age: settings.cors_max_age,
        }
    }
}

/// [`CorsOptions::origin_regex`] does not compile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidOriginRegex {
    /// The pattern as given.
    pub pattern: String,
    /// What the regex engine reported.
    pub message: String,
}

impl fmt::Display for InvalidOriginRegex {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "invalid CORS origin regex {:?}: {}",
            self.pattern, self.message
        )
    }
}

impl std::error::Error for InvalidOriginRegex {}

#[derive(Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "the flags Starlette's CORSMiddleware derives once, read per request"
)]
struct CorsConfig {
    origins: Vec<String>,
    origin_regex: Option<Regex>,
    allow_methods: Vec<String>,
    allow_headers: BTreeSet<String>,
    allow_all_origins: bool,
    allow_all_headers: bool,
    allow_credentials: bool,
    explicit_preflight_origin: bool,
    simple_headers: Vec<(HeaderName, HeaderValue)>,
    preflight_headers: Vec<(HeaderName, HeaderValue)>,
}

/// Answer CORS preflights and add CORS headers to every response.
///
/// A port of the Starlette `CORSMiddleware` that `apply_cors` installs, with
/// its answers: a preflight (`OPTIONS` with `Origin` and
/// `Access-Control-Request-Method`) never reaches the app and gets `200 OK`,
/// or `400 Disallowed CORS origin, method, headers, private-network` naming
/// what failed; every other response gets the simple headers, the echoed
/// origin when it is allowed and `Vary: Origin`. Private-network access is
/// always refused, as the Python SDK never turns it on. The origin pattern
/// must match the whole `Origin`, as `re.fullmatch`.
///
/// A WebSocket handshake passes untouched, as Starlette leaves the
/// `websocket` scope alone.
///
/// Add it **last**, outside every other layer, so preflights skip them and
/// error responses get the headers too.
///
/// ```
/// use axum::{Router, routing::get};
/// use tempest_rust_sdk::api::{CorsLayer, CorsOptions};
///
/// let app: Router = Router::new()
///     .route("/", get(|| async { "ok" }))
///     .layer(CorsLayer::new(CorsOptions::default()).unwrap());
/// ```
#[derive(Debug, Clone)]
pub struct CorsLayer {
    config: Arc<CorsConfig>,
}

fn header_value(value: &str) -> Option<HeaderValue> {
    HeaderValue::from_str(value).ok()
}

impl CorsLayer {
    /// Build the layer.
    ///
    /// # Errors
    ///
    /// [`InvalidOriginRegex`] when `origin_regex` does not compile.
    pub fn new(options: CorsOptions) -> Result<Self, InvalidOriginRegex> {
        let origin_regex: Option<Regex> = options
            .origin_regex
            .as_deref()
            .map(|pattern| {
                Regex::new(&format!(r"\A(?:{pattern})\z")).map_err(|error| InvalidOriginRegex {
                    pattern: pattern.to_owned(),
                    message: error.to_string(),
                })
            })
            .transpose()?;
        let allow_methods: Vec<String> = if options.allow_methods.iter().any(|method| method == "*")
        {
            ALL_METHODS
                .iter()
                .map(|method| (*method).to_owned())
                .collect()
        } else {
            options.allow_methods
        };
        let allow_all_origins: bool = options.origins.iter().any(|origin| origin == "*");
        let allow_all_headers: bool = options.allow_headers.iter().any(|header| header == "*");
        let explicit_preflight_origin: bool = !allow_all_origins || options.allow_credentials;
        let mut simple_headers: Vec<(HeaderName, HeaderValue)> = Vec::new();
        if allow_all_origins {
            simple_headers.push((ALLOW_ORIGIN, HeaderValue::from_static("*")));
        }
        if options.allow_credentials {
            simple_headers.push((ALLOW_CREDENTIALS, HeaderValue::from_static("true")));
        }
        if !options.expose_headers.is_empty()
            && let Some(value) = header_value(&options.expose_headers.join(", "))
        {
            simple_headers.push((EXPOSE_HEADERS, value));
        }
        let mut preflight_headers: Vec<(HeaderName, HeaderValue)> =
            vec![(VARY, HeaderValue::from_static(PREFLIGHT_VARY))];
        if !explicit_preflight_origin {
            preflight_headers.push((ALLOW_ORIGIN, HeaderValue::from_static("*")));
        }
        if let Some(value) = header_value(&allow_methods.join(", ")) {
            preflight_headers.push((ALLOW_METHODS, value));
        }
        if let Some(value) = header_value(&options.max_age.to_string()) {
            preflight_headers.push((MAX_AGE, value));
        }
        let sorted_headers: BTreeSet<String> = SAFELISTED_HEADERS
            .iter()
            .map(|header| (*header).to_owned())
            .chain(options.allow_headers)
            .collect();
        if !allow_all_headers {
            let joined: String = sorted_headers
                .iter()
                .map(String::as_str)
                .collect::<Vec<&str>>()
                .join(", ");
            if let Some(value) = header_value(&joined) {
                preflight_headers.push((ALLOW_HEADERS, value));
            }
        }
        if options.allow_credentials {
            preflight_headers.push((ALLOW_CREDENTIALS, HeaderValue::from_static("true")));
        }
        Ok(Self {
            config: Arc::new(CorsConfig {
                origins: options.origins,
                origin_regex,
                allow_methods,
                allow_headers: sorted_headers
                    .iter()
                    .map(|header| header.to_lowercase())
                    .collect(),
                allow_all_origins,
                allow_all_headers,
                allow_credentials: options.allow_credentials,
                explicit_preflight_origin,
                simple_headers,
                preflight_headers,
            }),
        })
    }
}

impl CorsConfig {
    fn is_allowed_origin(&self, origin: &str) -> bool {
        self.allow_all_origins
            || self
                .origin_regex
                .as_ref()
                .is_some_and(|regex| regex.is_match(origin).unwrap_or(false))
            || self.origins.iter().any(|allowed| allowed == origin)
    }

    fn preflight(&self, headers: &HeaderMap, origin: &HeaderValue) -> Response {
        let mut response_headers: HeaderMap = HeaderMap::new();
        for (name, value) in &self.preflight_headers {
            response_headers.insert(name.clone(), value.clone());
        }
        let mut failures: Vec<&str> = Vec::new();
        if self.is_allowed_origin(&latin1(origin)) {
            if self.explicit_preflight_origin {
                response_headers.insert(ALLOW_ORIGIN, origin.clone());
            }
        } else {
            failures.push("origin");
        }
        let method: String = headers
            .get("access-control-request-method")
            .map(latin1)
            .unwrap_or_default();
        if !self.allow_methods.contains(&method) {
            failures.push("method");
        }
        if let Some(requested) = headers.get("access-control-request-headers") {
            if self.allow_all_headers {
                response_headers.insert(ALLOW_HEADERS, requested.clone());
            } else if latin1(requested)
                .to_lowercase()
                .split(',')
                .any(|header| !self.allow_headers.contains(header.trim()))
            {
                failures.push("headers");
            }
        }
        if headers.contains_key("access-control-request-private-network") {
            failures.push("private-network");
        }
        response_headers.insert(CONTENT_TYPE, HeaderValue::from_static(TEXT_PLAIN));
        let (status, body): (StatusCode, String) = if failures.is_empty() {
            (StatusCode::OK, "OK".to_owned())
        } else {
            (
                StatusCode::BAD_REQUEST,
                format!("Disallowed CORS {}", failures.join(", ")),
            )
        };
        let mut response: Response = Response::new(Body::from(body));
        *response.status_mut() = status;
        *response.headers_mut() = response_headers;
        response
    }

    fn decorate(&self, headers: &mut HeaderMap, origin: Option<&HeaderValue>) {
        if origin.is_some() {
            for (name, value) in &self.simple_headers {
                headers.insert(name.clone(), value.clone());
            }
        }
        match origin {
            Some(origin)
                if (self.allow_all_origins && self.allow_credentials)
                    || (!self.allow_all_origins && self.is_allowed_origin(&latin1(origin))) =>
            {
                headers.insert(ALLOW_ORIGIN, origin.clone());
                append_vary_origin(headers);
            }
            _ => append_vary_origin(headers),
        }
    }
}

fn latin1(value: &HeaderValue) -> String {
    value
        .as_bytes()
        .iter()
        .map(|byte| char::from(*byte))
        .collect()
}

fn append_vary_origin(headers: &mut HeaderMap) {
    let mut joined: Vec<u8> = Vec::new();
    for value in &headers.get_all(VARY) {
        joined.extend_from_slice(value.as_bytes());
        joined.extend_from_slice(b", ");
    }
    joined.extend_from_slice(b"Origin");
    if let Ok(value) = HeaderValue::from_bytes(&joined) {
        headers.insert(VARY, value);
    }
}

impl<S> Layer<S> for CorsLayer {
    type Service = CorsService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        CorsService {
            inner,
            config: Arc::clone(&self.config),
        }
    }
}

/// The service [`CorsLayer`] wraps around the app.
#[derive(Debug, Clone)]
pub struct CorsService<S> {
    inner: S,
    config: Arc<CorsConfig>,
}

type BoxFuture<T, E> = Pin<Box<dyn Future<Output = Result<T, E>> + Send>>;

impl<S> Service<Request> for CorsService<S>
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
        let is_websocket: bool = request
            .headers()
            .get("upgrade")
            .is_some_and(|value| value.as_bytes().eq_ignore_ascii_case(b"websocket"));
        if is_websocket {
            return Box::pin(self.inner.call(request));
        }
        let origin: Option<HeaderValue> = request.headers().get("origin").cloned();
        if let Some(origin) = &origin
            && request.method() == Method::OPTIONS
            && request
                .headers()
                .contains_key("access-control-request-method")
        {
            let response: Response = self.config.preflight(request.headers(), origin);
            return Box::pin(async move { Ok(response) });
        }
        let config: Arc<CorsConfig> = Arc::clone(&self.config);
        let future: S::Future = self.inner.call(request);
        Box::pin(async move {
            let mut response: Response = future.await?;
            config.decorate(response.headers_mut(), origin.as_ref());
            Ok(response)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{CorsLayer, CorsOptions};

    #[test]
    fn a_bad_pattern_is_refused_when_built() {
        let error = CorsLayer::new(CorsOptions {
            origin_regex: Some("(".to_owned()),
            ..CorsOptions::default()
        })
        .expect_err("unbalanced");
        assert_eq!(error.pattern, "(");
        assert!(
            error
                .to_string()
                .starts_with("invalid CORS origin regex \"(\"")
        );
    }
}
