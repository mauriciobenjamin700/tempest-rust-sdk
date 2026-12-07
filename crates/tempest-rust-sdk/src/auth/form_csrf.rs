//! CSRF for HTML forms posted without JavaScript, and safe redirect
//! targets: the port of `tempest_fastapi_sdk.auth.form_csrf`.
//!
//! [`CsrfMiddleware`](crate::api::CsrfMiddleware) compares a header with a cookie,
//! which a plain `<form>` cannot send. [`FormCsrf`] is the double-submit
//! pattern, field-shaped: a random token lives in an `HttpOnly` cookie and
//! is repeated in a hidden `csrf_token` input; the submit compares the two
//! in constant time.
//!
//! A sibling subdomain can plant a cookie for the parent domain together
//! with a field of the same value. The `__Host-` cookie prefix closes that:
//! a browser only accepts it with `Secure`, `Path=/` and no `Domain`, so no
//! other host can set it. [`FormCsrf`] uses it whenever the cookie is
//! `Secure` and its path is `/`.

use std::fmt;
use std::sync::Arc;

use axum::http::HeaderMap;

use super::opaque_token::generate_opaque_token;
use crate::api::{CookieError, SameSite, SetCookieOptions, set_cookie};
use crate::python::{compare_digest, request_cookie};

/// Cookie carrying the form token of the auth pages.
pub const FORM_CSRF_COOKIE: &str = "tempest_auth_csrf";

/// Name of the hidden input every auth page form carries.
pub const FORM_CSRF_FIELD: &str = "csrf_token";

/// How long a rendered form stays submittable, in seconds: an hour.
pub const FORM_CSRF_MAX_AGE_SECONDS: i64 = 60 * 60;

/// Entropy of a token, in bytes, as passed to Python's
/// `secrets.token_urlsafe`.
pub const FORM_CSRF_TOKEN_BYTES: usize = 32;

/// Cookie-name prefix a browser accepts only with `Secure`, `Path=/` and no
/// `Domain` (RFC 6265bis, "Cookie Name Prefixes").
pub const HOST_COOKIE_PREFIX: &str = "__Host-";

/// Mints the token of a form rendered without one. The default is
/// [`FORM_CSRF_TOKEN_BYTES`] random bytes, URL-safe base64; inject a
/// sequence to make pages deterministic in tests.
pub type FormCsrfTokenFactory = Arc<dyn Fn() -> String + Send + Sync>;

/// The keyword arguments of Python's `FormCSRF(...)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormCsrfOptions {
    /// Name of the cookie, before the `__Host-` prefix.
    pub cookie_name: String,
    /// Flag the cookie `Secure`. Leave `true` behind HTTPS: a `Secure`
    /// cookie is not sent back over plain HTTP, which fails every submit.
    pub secure: bool,
    /// `SameSite` of the cookie.
    pub samesite: SameSite,
    /// Cookie path; `/` is the only one the `__Host-` prefix allows.
    pub path: String,
    /// Cookie lifetime, in seconds.
    pub max_age_seconds: i64,
}

impl Default for FormCsrfOptions {
    fn default() -> Self {
        Self {
            cookie_name: FORM_CSRF_COOKIE.to_owned(),
            secure: true,
            samesite: SameSite::Lax,
            path: "/".to_owned(),
            max_age_seconds: FORM_CSRF_MAX_AGE_SECONDS,
        }
    }
}

/// Double-submit CSRF token for HTML forms: Python's `FormCSRF`.
///
/// ```
/// use axum::http::{HeaderMap, HeaderValue};
/// use tempest_rust_sdk::auth::form_csrf::{FormCsrf, FormCsrfOptions};
///
/// let csrf: FormCsrf = FormCsrf::new(FormCsrfOptions::default());
/// assert_eq!(csrf.cookie_name(), "__Host-tempest_auth_csrf");
/// let mut request: HeaderMap = HeaderMap::new();
/// request.insert("cookie", HeaderValue::from_static("__Host-tempest_auth_csrf=abc"));
/// assert_eq!(csrf.issue(&request), "abc");
/// assert!(csrf.verify(&request, "abc"));
/// assert!(!csrf.verify(&request, "abd"));
/// ```
#[derive(Clone)]
pub struct FormCsrf {
    cookie_name: String,
    options: FormCsrfOptions,
    token_factory: FormCsrfTokenFactory,
}

impl fmt::Debug for FormCsrf {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FormCsrf")
            .field("cookie_name", &self.cookie_name)
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl FormCsrf {
    /// Configure the cookie. The name takes [`HOST_COOKIE_PREFIX`] when
    /// the cookie is `Secure` and its path is `/`.
    #[must_use]
    pub fn new(options: FormCsrfOptions) -> Self {
        let cookie_name: String = if options.secure && options.path == "/" {
            format!("{HOST_COOKIE_PREFIX}{}", options.cookie_name)
        } else {
            options.cookie_name.clone()
        };
        Self {
            cookie_name,
            options,
            token_factory: Arc::new(|| generate_opaque_token(FORM_CSRF_TOKEN_BYTES).0),
        }
    }

    /// Mint new tokens with `factory`.
    #[must_use]
    pub fn with_token_factory(mut self, factory: FormCsrfTokenFactory) -> Self {
        self.token_factory = factory;
        self
    }

    /// The name of the cookie holding the token, prefix included.
    #[must_use]
    pub fn cookie_name(&self) -> &str {
        &self.cookie_name
    }

    /// The configuration the cookie was built from.
    #[must_use]
    pub fn options(&self) -> &FormCsrfOptions {
        &self.options
    }

    /// The token to embed in the form being rendered.
    ///
    /// Reuses the request's token, so two tabs do not invalidate each
    /// other; mints a new one when the request carries none.
    #[must_use]
    pub fn issue(&self, request: &HeaderMap) -> String {
        request_cookie(request, &self.cookie_name)
            .filter(|current| !current.is_empty())
            .unwrap_or_else(|| (self.token_factory)())
    }

    /// Set the cookie carrying `token`, restarting its lifetime.
    ///
    /// # Errors
    ///
    /// [`CookieError`] when the configured name is not a legal cookie name.
    pub fn attach(&self, response: &mut HeaderMap, token: &str) -> Result<(), CookieError> {
        set_cookie(
            response,
            &self.cookie_name,
            token,
            &SetCookieOptions {
                max_age: Some(self.options.max_age_seconds),
                path: self.options.path.clone(),
                domain: None,
                http_only: true,
                secure: self.options.secure,
                samesite: self.options.samesite,
            },
        )
    }

    /// Compare the submitted field with the cookie, in constant time.
    /// `true` only when both are present and equal.
    #[must_use]
    pub fn verify(&self, request: &HeaderMap, submitted: &str) -> bool {
        let Some(expected) = request_cookie(request, &self.cookie_name) else {
            return false;
        };
        if expected.is_empty() || submitted.is_empty() {
            return false;
        }
        compare_digest(expected.as_bytes(), submitted.as_bytes())
    }
}

/// Whether `value` is a path on this site, safe to redirect to: Python's
/// `is_local_path`.
///
/// Accepts `/x`, `/x?y=1` and `/`. Refuses an absolute URL, a
/// scheme-relative `//host`, the `/\host` form some browsers normalize to
/// it, and control characters some parsers strip before resolving.
///
/// ```
/// use tempest_rust_sdk::auth::form_csrf::is_local_path;
///
/// assert!(is_local_path("/dash?tab=1"));
/// assert!(!is_local_path("//evil.example"));
/// assert!(!is_local_path("https://evil.example/"));
/// ```
#[must_use]
pub fn is_local_path(value: &str) -> bool {
    if !value.starts_with('/') || value.starts_with("//") || value.starts_with("/\\") {
        return false;
    }
    value
        .chars()
        .all(|character| u32::from(character) >= 0x20 && character != '\\')
}
