//! Sign in to the admin panel from a test: the port of
//! `tempest_fastapi_sdk.testing.admin`.
//!
//! `POST {prefix}/login` requires the CSRF token the login form carries, so
//! credentials posted on their own get the `403` of a cross-site submit.
//! [`admin_login`] does what a browser does: loads the form, keeps its
//! cookie, reads the hidden field and submits.

use std::convert::Infallible;
use std::fmt;
use std::sync::LazyLock;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::header::{CONTENT_TYPE, COOKIE, SET_COOKIE};
use axum::http::{HeaderMap, Method, Request, StatusCode};
use axum::response::Response;
use fancy_regex::Regex;
use indexmap::IndexMap;
use tower::Service;

use crate::schemas::link_headers::urlencode;

/// The hidden `csrf_token` input as the admin templates render it.
pub const CSRF_FIELD_PATTERN: &str = r#"name="csrf_token"\s+value="([^"]+)""#;

static CSRF_FIELD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(CSRF_FIELD_PATTERN)
        .unwrap_or_else(|error| panic!("invalid built-in pattern: {error}"))
});

/// Why [`admin_login`] could not submit the form.
#[derive(Debug)]
pub enum AdminLoginError {
    /// The page has no `csrf_token` field: it is not a form page, or the
    /// request was redirected. Python's `ValueError`.
    NoCsrfToken,
    /// A request could not be built: a prefix or a header is not valid HTTP.
    InvalidRequest(axum::http::Error),
    /// A response body could not be read.
    Body(axum::Error),
}

impl fmt::Display for AdminLoginError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoCsrfToken => formatter.write_str("no csrf_token field in the page"),
            Self::InvalidRequest(error) => error.fmt(formatter),
            Self::Body(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for AdminLoginError {}

/// Read the hidden `csrf_token` of an admin page that carries a form.
///
/// ```
/// use tempest_rust_sdk::testing::admin_csrf_token;
///
/// let page = r#"<input type="hidden" name="csrf_token" value="abc">"#;
/// assert_eq!(admin_csrf_token(page).unwrap(), "abc");
/// assert!(admin_csrf_token("<p>Hello</p>").is_err());
/// ```
///
/// # Errors
///
/// [`AdminLoginError::NoCsrfToken`] when the page has no such field.
pub fn admin_csrf_token(html: &str) -> Result<String, AdminLoginError> {
    CSRF_FIELD
        .captures(html)
        .ok()
        .flatten()
        .and_then(|captures| captures.get(1))
        .map(|token| token.as_str().to_owned())
        .ok_or(AdminLoginError::NoCsrfToken)
}

/// The keyword arguments of [`admin_login`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminLoginOptions {
    /// Where the admin router is mounted. Default `"/admin"`.
    pub prefix: String,
    /// Extra headers of the submit, such as a trusted client-IP header.
    pub headers: Vec<(String, String)>,
}

impl Default for AdminLoginOptions {
    fn default() -> Self {
        Self {
            prefix: "/admin".to_owned(),
            headers: Vec::new(),
        }
    }
}

/// The answer of `POST {prefix}/login`, not followed.
///
/// `Debug` leaves the cookie out: it signs requests in.
#[derive(Clone, PartialEq, Eq)]
pub struct AdminLoginResponse {
    /// `303` on success; another status re-renders the form.
    pub status: StatusCode,
    /// The headers.
    pub headers: HeaderMap,
    /// The body.
    pub text: String,
    /// The `Cookie` header of the next request: what a client's jar holds
    /// after the two calls.
    pub cookie: String,
}

impl fmt::Debug for AdminLoginResponse {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AdminLoginResponse")
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

/// Apply the `Set-Cookie` headers of a response to `jar`.
fn store_cookies(jar: &mut IndexMap<String, String>, headers: &HeaderMap) {
    for cookie in headers.get_all(SET_COOKIE) {
        let cookie: String = String::from_utf8_lossy(cookie.as_bytes()).into_owned();
        let mut attributes = cookie.split(';').map(str::trim);
        let Some((name, value)) = attributes.next().and_then(|pair| pair.split_once('=')) else {
            continue;
        };
        if attributes.any(|attribute| attribute.eq_ignore_ascii_case("max-age=0")) {
            jar.shift_remove(name);
        } else {
            jar.insert(name.to_owned(), value.to_owned());
        }
    }
}

fn cookie_header(jar: &IndexMap<String, String>) -> String {
    let pairs: Vec<String> = jar
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect();
    pairs.join("; ")
}

/// Send `request` to a clone of `app` and read the whole answer.
async fn send(
    app: &Router,
    request: Result<Request<Body>, axum::http::Error>,
) -> Result<(StatusCode, HeaderMap, String), AdminLoginError> {
    let request: Request<Body> = request.map_err(AdminLoginError::InvalidRequest)?;
    let answer: Result<Response, Infallible> = app.clone().call(request).await;
    let Ok(response) = answer;
    let (parts, body) = response.into_parts();
    let body = to_bytes(body, usize::MAX)
        .await
        .map_err(AdminLoginError::Body)?;
    let text: String = String::from_utf8_lossy(&body).into_owned();
    Ok((parts.status, parts.headers, text))
}

/// Sign in through the admin login form of `app`.
///
/// `app` is the application's [`Router`], called in process. Send
/// [`AdminLoginResponse::cookie`] on the requests that follow. An answer
/// that is not a `303` (wrong password, too many attempts) is returned, not
/// an error.
///
/// # Errors
///
/// [`AdminLoginError`] when the login page has no form, `options` do not
/// make a valid request, or a body cannot be read.
pub async fn admin_login(
    app: &Router,
    identifier: &str,
    password: &str,
    options: AdminLoginOptions,
) -> Result<AdminLoginResponse, AdminLoginError> {
    let url: String = format!("{}/login", options.prefix);
    let mut jar: IndexMap<String, String> = IndexMap::new();
    let (_, headers, page) = send(app, Request::get(&url).body(Body::empty())).await?;
    store_cookies(&mut jar, &headers);
    let form: String = urlencode(&[
        ("identifier".to_owned(), identifier.to_owned()),
        ("password".to_owned(), password.to_owned()),
        ("csrf_token".to_owned(), admin_csrf_token(&page)?),
    ]);
    let mut submit = Request::builder()
        .method(Method::POST)
        .uri(&url)
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(COOKIE, cookie_header(&jar));
    for (name, value) in &options.headers {
        submit = submit.header(name, value);
    }
    let (status, headers, text) = send(app, submit.body(Body::from(form))).await?;
    store_cookies(&mut jar, &headers);
    Ok(AdminLoginResponse {
        status,
        headers,
        text,
        cookie: cookie_header(&jar),
    })
}
