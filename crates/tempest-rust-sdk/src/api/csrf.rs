//! Double-submit cookie CSRF guard: Python's `CSRFMiddleware`,
//! `make_csrf_token_dependency` and `generate_csrf_token`.
//!
//! A third-party site can make the browser send a cookie-authenticated
//! `POST`, but it cannot read the cookie. So the server issues a random
//! token in a cookie ([`CsrfToken`]), the frontend echoes it in a header,
//! and [`CsrfMiddleware`] refuses any state-changing request where the two
//! are missing or differ. No server-side storage is involved.

use std::convert::Infallible;
use std::fmt::Write;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::body::Body;
use axum::extract::{FromRequestParts, Request};
use axum::http::header::{CONTENT_LENGTH, CONTENT_TYPE, SET_COOKIE};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponseParts, Response, ResponseParts};
use tower::{Layer, Service};

use super::exempt::PathExemption;
use crate::encoding::encode_base64;
use crate::exceptions::AppError;
use crate::python::{compare_digest, latin1, request_cookie};
use crate::schemas::link_headers::unquote;

/// Default cookie holding the CSRF token.
pub const CSRF_COOKIE_NAME: &str = "csrf_token";

/// Default header the client echoes the cookie value into.
pub const CSRF_HEADER_NAME: &str = "X-CSRF-Token";

/// Entropy bytes of the token [`CsrfToken`] mints: 43 URL-safe characters.
pub const CSRF_TOKEN_BYTES: usize = 32;

/// The `code` of the `403` answer.
pub const CSRF_VALIDATION_FAILED: &str = "CSRF_VALIDATION_FAILED";

const UNSAFE_METHODS: [&str; 4] = ["POST", "PUT", "PATCH", "DELETE"];

const COOKIE_NAME_CHARACTERS: &str = "!#$%&'*+-.^_`|~:";

/// Mint a fresh CSRF token: Python's `generate_csrf_token`.
///
/// `n_bytes` random bytes from the operating system, as URL-safe base64
/// without padding: 32 bytes give 43 characters. Keep it above 16.
///
/// ```
/// use tempest_rust_sdk::api::generate_csrf_token;
///
/// let token: String = generate_csrf_token(32).unwrap();
/// assert_eq!(token.len(), 43);
/// ```
///
/// # Errors
///
/// The [`io::Error`] of the operating system's random source. A token is
/// never made from anything weaker.
pub fn generate_csrf_token(n_bytes: usize) -> io::Result<String> {
    let mut bytes: Vec<u8> = vec![0; n_bytes];
    getrandom::fill(&mut bytes).map_err(io::Error::from)?;
    Ok(encode_base64(&bytes))
}

/// The `SameSite` attribute of the CSRF cookie.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SameSite {
    /// `SameSite=lax`: sent on top-level navigations from other sites.
    #[default]
    Lax,
    /// `SameSite=strict`: never sent from other sites.
    Strict,
    /// `SameSite=none`: always sent; browsers require `secure`.
    None,
}

impl SameSite {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Lax => "lax",
            Self::Strict => "strict",
            Self::None => "none",
        }
    }
}

/// The keyword arguments of Python's `make_csrf_token_dependency`.
///
/// Read by the [`CsrfToken`] extractor from the request extensions; a
/// router sets them with `.layer(Extension(options))`. Without the
/// extension the defaults apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CsrfTokenOptions {
    /// Cookie key; must match [`CsrfMiddleware::cookie_name`].
    pub cookie_name: String,
    /// Emit the `Secure` flag. Keep `true` in production.
    pub secure: bool,
    /// `SameSite` policy.
    pub samesite: SameSite,
    /// Cookie lifetime in seconds; `None` is a session cookie.
    pub max_age: Option<i64>,
}

impl Default for CsrfTokenOptions {
    fn default() -> Self {
        Self {
            cookie_name: CSRF_COOKIE_NAME.to_owned(),
            secure: true,
            samesite: SameSite::Lax,
            max_age: None,
        }
    }
}

/// The request's CSRF token, minted when the cookie is absent: Python's
/// `Depends(make_csrf_token_dependency(...))`.
///
/// Extract it on the route that renders the page with the forms, embed
/// [`CsrfToken::token`] in the page, and **return the extractor** in the
/// response tuple: when the token was minted, that is what writes the
/// `Set-Cookie` header. The cookie is not `HttpOnly`, because the frontend
/// must read it to echo it in the header; never put anything else in it.
///
/// ```
/// use axum::{Router, routing::get};
/// use tempest_rust_sdk::api::CsrfToken;
///
/// async fn login_page(csrf: CsrfToken) -> (CsrfToken, String) {
///     let page: String = format!("<input type=hidden name=csrf value={}>", csrf.token());
///     (csrf, page)
/// }
///
/// let app: Router = Router::new().route("/login", get(login_page));
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CsrfToken {
    token: String,
    set_cookie: Option<HeaderValue>,
}

impl CsrfToken {
    /// The token of a request with these headers: the cookie's value when
    /// the cookie is present, even empty, or a fresh token and the
    /// `Set-Cookie` header that stores it.
    ///
    /// # Errors
    ///
    /// The random source failed, or `cookie_name` holds a character a
    /// cookie name cannot (Python's `CookieError`).
    pub fn from_headers(headers: &HeaderMap, options: &CsrfTokenOptions) -> io::Result<Self> {
        if let Some(token) = request_cookie(headers, &options.cookie_name) {
            return Ok(Self {
                token,
                set_cookie: None,
            });
        }
        let legal: bool = !options.cookie_name.is_empty()
            && options.cookie_name.chars().all(|character| {
                character.is_ascii_alphanumeric() || COOKIE_NAME_CHARACTERS.contains(character)
            });
        if !legal {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("Illegal key {:?}", options.cookie_name),
            ));
        }
        let token: String = generate_csrf_token(CSRF_TOKEN_BYTES)?;
        let mut cookie: String = format!("{}={token}", options.cookie_name);
        if let Some(max_age) = options.max_age {
            let _ = write!(cookie, "; Max-Age={max_age}");
        }
        cookie.push_str("; Path=/; SameSite=");
        cookie.push_str(options.samesite.as_str());
        if options.secure {
            cookie.push_str("; Secure");
        }
        let set_cookie: HeaderValue = HeaderValue::from_str(&cookie)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        Ok(Self {
            token,
            set_cookie: Some(set_cookie),
        })
    }

    /// The token, to embed in the page.
    #[must_use]
    pub fn token(&self) -> &str {
        &self.token
    }

    /// The `Set-Cookie` header value, when the token was minted.
    #[must_use]
    pub const fn set_cookie(&self) -> Option<&HeaderValue> {
        self.set_cookie.as_ref()
    }
}

impl<S: Send + Sync> FromRequestParts<S> for CsrfToken {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let options: CsrfTokenOptions = parts
            .extensions
            .get::<CsrfTokenOptions>()
            .cloned()
            .unwrap_or_default();
        Self::from_headers(&parts.headers, &options).map_err(|error| {
            tracing::error!(error = %error, "could not issue the CSRF token");
            AppError::default()
        })
    }
}

impl IntoResponseParts for CsrfToken {
    type Error = Infallible;

    fn into_response_parts(self, mut parts: ResponseParts) -> Result<ResponseParts, Infallible> {
        if let Some(set_cookie) = self.set_cookie {
            parts.headers_mut().append(SET_COOKIE, set_cookie);
        }
        Ok(parts)
    }
}

#[derive(Debug, Clone)]
struct CsrfConfig {
    cookie_name: String,
    header_name: String,
    exemption: PathExemption,
}

/// Double-submit cookie CSRF guard: Python's `CSRFMiddleware`.
///
/// `POST`, `PUT`, `PATCH` and `DELETE` must carry the cookie
/// ([`CSRF_COOKIE_NAME`]) and the header ([`CSRF_HEADER_NAME`]) with the
/// same value. Missing or empty answers `403` `CSRF token missing.`; a
/// different value `403` `CSRF token mismatch.`, in the SDK envelope with
/// code [`CSRF_VALIDATION_FAILED`]. The values are compared in constant
/// time. Every other method passes.
///
/// The cookie is read as Starlette reads it (every `Cookie` header, the last
/// pair wins, a quoted value is unquoted) and the header is its first value.
/// `exclude_prefixes` skips routes that authenticate otherwise: bearer-token
/// APIs, signed webhooks.
///
/// ```
/// use axum::{Router, routing::post};
/// use tempest_rust_sdk::api::CsrfMiddleware;
///
/// let app: Router = Router::new()
///     .route("/admin/users", post(|| async { "created" }))
///     .route("/api/items", post(|| async { "created" }))
///     .layer(CsrfMiddleware::new().exclude_prefixes(["/api/"]));
/// ```
#[derive(Debug, Clone)]
pub struct CsrfMiddleware {
    config: Arc<CsrfConfig>,
}

impl Default for CsrfMiddleware {
    fn default() -> Self {
        Self::new()
    }
}

impl CsrfMiddleware {
    /// The guard with the default cookie and header names.
    #[must_use]
    pub fn new() -> Self {
        Self {
            config: Arc::new(CsrfConfig {
                cookie_name: CSRF_COOKIE_NAME.to_owned(),
                header_name: CSRF_HEADER_NAME.to_ascii_lowercase(),
                exemption: PathExemption::default(),
            }),
        }
    }

    fn with(self, update: impl FnOnce(&mut CsrfConfig)) -> Self {
        let mut config: CsrfConfig = Arc::unwrap_or_clone(self.config);
        update(&mut config);
        Self {
            config: Arc::new(config),
        }
    }

    /// Read the token from the cookie `name`.
    #[must_use]
    pub fn cookie_name(self, name: impl Into<String>) -> Self {
        let name: String = name.into();
        self.with(|config| config.cookie_name = name)
    }

    /// Read the echoed token from the header `name` (any case).
    #[must_use]
    pub fn header_name(self, name: impl Into<String>) -> Self {
        let name: String = name.into().to_ascii_lowercase();
        self.with(|config| config.header_name = name)
    }

    /// Skip paths that start with one of `prefixes`, Python's
    /// `exclude_paths`. The match is textual, on the decoded path:
    /// `/webhooks` also covers `/webhooks-legacy`.
    #[must_use]
    pub fn exclude_prefixes<I, P>(self, prefixes: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: Into<String>,
    {
        let exemption: PathExemption =
            PathExemption::new(Vec::new(), prefixes.into_iter().map(Into::into).collect());
        self.with(|config| config.exemption = exemption)
    }
}

impl<S> Layer<S> for CsrfMiddleware {
    type Service = CsrfService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        CsrfService {
            inner,
            config: Arc::clone(&self.config),
        }
    }
}

/// The service [`CsrfMiddleware`] wraps around the app.
#[derive(Debug, Clone)]
pub struct CsrfService<S> {
    inner: S,
    config: Arc<CsrfConfig>,
}

fn reject(message: &str) -> Response {
    let body: String = serde_json::json!({
        "detail": message,
        "code": CSRF_VALIDATION_FAILED,
        "details": {},
    })
    .to_string();
    let length: HeaderValue = HeaderValue::from(body.len());
    let mut response: Response = Response::new(Body::from(body));
    *response.status_mut() = StatusCode::FORBIDDEN;
    let headers: &mut HeaderMap = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert(CONTENT_LENGTH, length);
    response
}

impl CsrfConfig {
    /// The `403` for `request`, or `None` when it may pass.
    fn refusal(&self, request: &Request) -> Option<Response> {
        if !UNSAFE_METHODS.contains(&request.method().as_str())
            || self.exemption.matches(&unquote(request.uri().path()))
        {
            return None;
        }
        let cookie_token: String =
            request_cookie(request.headers(), &self.cookie_name).unwrap_or_default();
        let header_token: String = request
            .headers()
            .get(self.header_name.as_str())
            .map(|value| latin1(value.as_bytes()))
            .unwrap_or_default();
        if cookie_token.is_empty() || header_token.is_empty() {
            return Some(reject("CSRF token missing."));
        }
        if !compare_digest(cookie_token.as_bytes(), header_token.as_bytes()) {
            return Some(reject("CSRF token mismatch."));
        }
        None
    }
}

type BoxFuture<T, E> = Pin<Box<dyn Future<Output = Result<T, E>> + Send>>;

impl<S> Service<Request> for CsrfService<S>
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
        if let Some(response) = self.config.refusal(&request) {
            return Box::pin(async move { Ok(response) });
        }
        Box::pin(self.inner.call(request))
    }
}
