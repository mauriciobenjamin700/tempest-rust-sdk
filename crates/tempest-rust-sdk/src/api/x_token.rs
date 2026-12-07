//! The shared-secret header gate: Python's `make_token_dependency` and
//! `require_x_token`.
//!
//! Python declares it as a dependency that also writes `Cache-Control:
//! no-store` on the response. A dependency that touches the response is a
//! middleware in axum, so [`TokenAuth`] is a [`Layer`]: put it on the gated
//! routes with `.route_layer(auth)`.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::extract::Request;
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderName, HeaderValue};
use axum::response::{IntoResponse, Response};
use tower::{Layer, Service};

use crate::exceptions::{AppError, UnauthorizedException};

/// Default `detail` of the `401` of the shared-secret gate.
pub const INVALID_X_TOKEN_MESSAGE: &str = "Invalid or missing token";

/// The keyword arguments of Python's `make_token_dependency`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenOptions {
    /// The header carrying the secret. Defaults to `X-Token`.
    pub header_name: String,
    /// `detail` of the `401 UNAUTHORIZED` on a mismatch.
    pub error_message: String,
    /// Accept an empty secret and let every request through: for a local
    /// run nothing else reaches.
    pub allow_unauthenticated: bool,
}

impl Default for TokenOptions {
    fn default() -> Self {
        Self {
            header_name: "X-Token".to_owned(),
            error_message: INVALID_X_TOKEN_MESSAGE.to_owned(),
            allow_unauthenticated: false,
        }
    }
}

/// An empty (or whitespace-only) secret without `allow_unauthenticated`:
/// Python's `ValueError`, raised while the gate is built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmptySecretError {
    caller: &'static str,
}

impl fmt::Display for EmptySecretError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{}() got an empty secret, which would let every request through. Set \
             TOKEN_SECRET (e.g. with `tempest secrets init`), or pass \
             allow_unauthenticated=True for a local run nothing else reaches.",
            self.caller
        )
    }
}

impl std::error::Error for EmptySecretError {}

/// Python's `_refuse_empty_secret`: whitespace is Python's `str.strip`.
fn refuse_empty_secret(
    secret: &str,
    allow_unauthenticated: bool,
    caller: &'static str,
) -> Result<(), EmptySecretError> {
    if !crate::python::strip(secret).is_empty() || allow_unauthenticated {
        Ok(())
    } else {
        Err(EmptySecretError { caller })
    }
}

/// `hmac.compare_digest`: the time depends on the length, not on where the
/// bytes differ.
fn compare_digest(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let difference: u8 = left
        .iter()
        .zip(right)
        .fold(0, |accumulated, (left, right)| {
            std::hint::black_box(accumulated | (left ^ right))
        });
    difference == 0
}

#[derive(Debug)]
struct TokenInner {
    secret: String,
    header_name: HeaderName,
    error_message: String,
}

/// The shared-secret gate: Python's `make_token_dependency`, as a
/// [`Layer`]. Cheap to clone.
///
/// The header is compared in constant time. While the check is enforced,
/// every response the route answers itself carries `Cache-Control:
/// no-store`, so a response cache in front of the app never serves a gated
/// response to a request that did not show the secret; an error envelope
/// (the gate's `401`, a handler's `AppError`, a `422` of query validation)
/// goes out without it, as in Python.
///
/// ```
/// use axum::{Router, routing::get};
/// use tempest_rust_sdk::api::{TokenAuth, TokenOptions};
///
/// let gate = TokenAuth::new("shared-secret", TokenOptions::default()).expect("a secret");
/// let app: Router = Router::new().route("/internal", get(|| async { "ok" }).route_layer(gate));
/// ```
#[derive(Debug, Clone)]
pub struct TokenAuth {
    inner: Arc<TokenInner>,
}

impl TokenAuth {
    /// Compare the `options.header_name` header with `secret`.
    ///
    /// # Errors
    ///
    /// [`EmptySecretError`] when `secret` is empty or whitespace and
    /// `allow_unauthenticated` is `false`. A header name that is not a
    /// valid HTTP name never matches a request header, so the gate refuses
    /// every request, as Python's does.
    pub fn new(secret: impl Into<String>, options: TokenOptions) -> Result<Self, EmptySecretError> {
        let secret: String = secret.into();
        refuse_empty_secret(
            &secret,
            options.allow_unauthenticated,
            "make_token_dependency",
        )?;
        let header_name: HeaderName = HeaderName::try_from(options.header_name.as_str())
            .unwrap_or_else(|_| HeaderName::from_static("x-tempest-invalid-header-name"));
        Ok(Self {
            inner: Arc::new(TokenInner {
                secret,
                header_name,
                error_message: options.error_message,
            }),
        })
    }

    /// Whether the gate checks at all: `false` only for the empty secret
    /// `allow_unauthenticated` accepted.
    #[must_use]
    pub fn enforced(&self) -> bool {
        !self.inner.secret.is_empty()
    }

    /// Check a token against the secret.
    ///
    /// # Errors
    ///
    /// `401 UNAUTHORIZED` with [`TokenOptions::error_message`] on a
    /// mismatch.
    pub fn verify(&self, token: &[u8]) -> Result<(), AppError> {
        if !self.enforced() || compare_digest(token, self.inner.secret.as_bytes()) {
            Ok(())
        } else {
            Err(unauthorized(&self.inner.error_message))
        }
    }
}

fn unauthorized(message: &str) -> AppError {
    UnauthorizedException {
        message: Some(message.to_owned()),
        ..UnauthorizedException::default()
    }
    .into()
}

impl<S> Layer<S> for TokenAuth {
    type Service = TokenAuthService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        TokenAuthService {
            inner,
            auth: self.clone(),
        }
    }
}

/// The service [`TokenAuth`] wraps around a route.
#[derive(Debug, Clone)]
pub struct TokenAuthService<S> {
    inner: S,
    auth: TokenAuth,
}

type BoxFuture<T, E> = Pin<Box<dyn Future<Output = Result<T, E>> + Send>>;

impl<S> Service<Request> for TokenAuthService<S>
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
        if !self.auth.enforced() {
            return Box::pin(self.inner.call(request));
        }
        let token: Vec<u8> = request
            .headers()
            .get(&self.auth.inner.header_name)
            .map(|value| value.as_bytes().to_vec())
            .unwrap_or_default();
        if let Err(error) = self.auth.verify(&token) {
            let response: Response = error.into_response();
            return Box::pin(async move { Ok(response) });
        }
        let future: S::Future = self.inner.call(request);
        Box::pin(async move {
            let mut response: Response = future.await?;
            let raised: bool = response.extensions().get::<AppError>().is_some()
                || response
                    .extensions()
                    .get::<super::extract::RequestValidationError>()
                    .is_some();
            if !raised {
                response
                    .headers_mut()
                    .append(CACHE_CONTROL, HeaderValue::from_static("no-store"));
            }
            Ok(response)
        })
    }
}

/// The keyword arguments of Python's `require_x_token`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequireXTokenOptions {
    /// `detail` of the `401 UNAUTHORIZED` on a mismatch.
    pub error_message: String,
    /// Accept an empty secret and let the call through.
    pub allow_unauthenticated: bool,
}

impl Default for RequireXTokenOptions {
    fn default() -> Self {
        Self {
            error_message: INVALID_X_TOKEN_MESSAGE.to_owned(),
            allow_unauthenticated: false,
        }
    }
}

/// Why [`require_x_token`] refused.
#[derive(Debug, Clone, PartialEq)]
#[expect(
    clippy::large_enum_variant,
    reason = "an error path, built once per refused call; boxing would only cost the caller a deref"
)]
pub enum RequireXTokenError {
    /// The secret is empty: Python's `ValueError`, a configuration error.
    EmptySecret(EmptySecretError),
    /// The token does not match: the `401 UNAUTHORIZED`.
    Unauthorized(AppError),
}

impl fmt::Display for RequireXTokenError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptySecret(error) => error.fmt(formatter),
            Self::Unauthorized(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for RequireXTokenError {}

/// The imperative variant of [`TokenAuth`], for a check outside the router
/// (a WebSocket handler, a background task): Python's `require_x_token`.
///
/// # Errors
///
/// [`RequireXTokenError::EmptySecret`] as [`TokenAuth::new`];
/// [`RequireXTokenError::Unauthorized`] when the tokens differ.
pub fn require_x_token(
    secret: &str,
    token: &str,
    options: &RequireXTokenOptions,
) -> Result<(), RequireXTokenError> {
    refuse_empty_secret(secret, options.allow_unauthenticated, "require_x_token")
        .map_err(RequireXTokenError::EmptySecret)?;
    if secret.is_empty() || compare_digest(token.as_bytes(), secret.as_bytes()) {
        Ok(())
    } else {
        Err(RequireXTokenError::Unauthorized(unauthorized(
            &options.error_message,
        )))
    }
}
