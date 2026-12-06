//! Extractors of the session module: Python's
//! `tempest_fastapi_sdk.sessions.dependencies`.
//!
//! `make_session_dependency` becomes [`CurrentSession`] (required) and
//! `Option<CurrentSession>`, configured by an optional [`SessionDependency`]
//! extension; `make_session_user_dependency` becomes [`SessionUser`] with a
//! [`SessionUserAuth`] extension (D33).

use std::fmt;
use std::future::Future;
use std::sync::Arc;

use axum::extract::{FromRequestParts, OptionalFromRequestParts};
use axum::http::header::{CONTENT_TYPE, LOCATION};
use axum::http::request::Parts;
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use uuid::Uuid;

use super::middleware::RequestSession;
use super::schemas::Session;
use super::service::SessionAuth;
use crate::auth::AMR_OTP;
use crate::authz::AuthUser;
use crate::core::BoxFuture;
use crate::exceptions::{AppError, ForbiddenException, UnauthorizedException, missing_extension};
use crate::python::quote;
use crate::schemas::link_headers::unquote;

/// Builds the response a session extractor rejects with when no session
/// resolves: Python's `MissingSessionHandler`, which returns the exception
/// to raise. Receives the request parts, so it can carry the path along.
pub type MissingSessionHandler = Arc<dyn Fn(&Parts) -> Response + Send + Sync>;

/// `303 See Other`, the default status of [`redirect_to`] and
/// [`redirect_to_login`]: the browser follows with a `GET`.
pub const DEFAULT_REDIRECT_STATUS: u16 = 303;

/// A redirect handler got a status outside `3xx`: Python's `ValueError`,
/// with its message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RedirectStatusError {
    function: &'static str,
    status_code: u16,
}

impl fmt::Display for RedirectStatusError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{} needs a 3xx status, got {}",
            self.function, self.status_code
        )
    }
}

impl std::error::Error for RedirectStatusError {}

/// The answer of a raw `HTTPException(status, headers={"Location": ...})`
/// that FastAPI renders: `{"detail": "<reason phrase>"}`.
fn redirect(status: StatusCode, location: &str) -> Response {
    let body: String = serde_json::json!({
        "detail": status.canonical_reason().unwrap_or_default(),
    })
    .to_string();
    let mut response: Response = (status, body).into_response();
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    if let Ok(location) = HeaderValue::try_from(location) {
        headers.insert(LOCATION, location);
    }
    response
}

fn redirect_status(
    function: &'static str,
    status_code: u16,
) -> Result<StatusCode, RedirectStatusError> {
    StatusCode::from_u16(status_code)
        .ok()
        .filter(StatusCode::is_redirection)
        .ok_or(RedirectStatusError {
            function,
            status_code,
        })
}

/// A [`MissingSessionHandler`] that sends the browser to `url`, for HTML
/// routes: Python's `redirect_to`.
///
/// ```
/// use tempest_rust_sdk::sessions::{DEFAULT_REDIRECT_STATUS, redirect_to};
///
/// assert!(redirect_to("/login", DEFAULT_REDIRECT_STATUS).is_ok());
/// assert_eq!(
///     redirect_to("/login", 200).err().unwrap().to_string(),
///     "redirect_to needs a 3xx status, got 200",
/// );
/// ```
///
/// # Errors
///
/// [`RedirectStatusError`] when `status_code` is not `3xx`.
pub fn redirect_to(
    url: impl Into<String>,
    status_code: u16,
) -> Result<MissingSessionHandler, RedirectStatusError> {
    let status: StatusCode = redirect_status("redirect_to", status_code)?;
    let url: String = url.into();
    Ok(Arc::new(move |_parts: &Parts| redirect(status, &url)))
}

/// A [`MissingSessionHandler`] that sends the browser to `login_path` with
/// the requested path and query as `?next=`: Python's `redirect_to_login`.
///
/// # Errors
///
/// [`RedirectStatusError`] when `status_code` is not `3xx`.
pub fn redirect_to_login(
    login_path: impl Into<String>,
    status_code: u16,
) -> Result<MissingSessionHandler, RedirectStatusError> {
    let status: StatusCode = redirect_status("redirect_to_login", status_code)?;
    let login_path: String = login_path.into();
    Ok(Arc::new(move |parts: &Parts| {
        let mut target: String = unquote(parts.uri.path());
        if let Some(query) = parts.uri.query().filter(|query| !query.is_empty()) {
            target.push('?');
            target.push_str(query);
        }
        redirect(
            status,
            &format!("{login_path}?next={}", quote(&target, b"/")),
        )
    }))
}

/// The configuration of [`CurrentSession`], as a request extension:
/// the keyword arguments of Python's `make_session_dependency`.
///
/// Without it the extractors read only what [`SessionMiddleware`](super::SessionMiddleware)
/// resolved and answer `401` when there is nothing: Python's
/// `make_session_dependency()`. Put one per route with
/// `.route_layer(Extension(...))` to change that.
#[derive(Clone, Default)]
pub struct SessionDependency {
    session_auth: Option<SessionAuth>,
    on_missing: Option<MissingSessionHandler>,
}

impl fmt::Debug for SessionDependency {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SessionDependency")
            .field("session_auth", &self.session_auth)
            .field("on_missing", &self.on_missing.is_some())
            .finish()
    }
}

impl SessionDependency {
    /// Read only what the middleware resolved, `401` without a session.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Resolve the cookie with `auth` when the middleware did not run, so
    /// the route needs no middleware: Python's `session_auth=`.
    #[must_use]
    pub fn session_auth(mut self, auth: SessionAuth) -> Self {
        self.session_auth = Some(auth);
        self
    }

    /// Answer with `handler` instead of the `401`: Python's `on_missing=`.
    /// `Option<CurrentSession>` never calls it.
    #[must_use]
    pub fn on_missing(mut self, handler: MissingSessionHandler) -> Self {
        self.on_missing = Some(handler);
        self
    }

    /// The request's session, resolved by the middleware or, failing
    /// that, by the configured service, whose result is stored for the
    /// next extractor.
    async fn session(&self, parts: &mut Parts) -> Result<Option<Session>, AppError> {
        if let Some(RequestSession {
            session: Some(session),
            ..
        }) = parts.extensions.get::<RequestSession>()
        {
            return Ok(Some(session.clone()));
        }
        let Some(auth) = &self.session_auth else {
            return Ok(None);
        };
        let resolved: RequestSession = RequestSession::resolve(auth, &parts.headers).await?;
        let session: Option<Session> = resolved.session.clone();
        parts.extensions.insert(resolved);
        Ok(session)
    }

    fn missing(&self, parts: &Parts) -> Response {
        match &self.on_missing {
            Some(handler) => handler(parts),
            None => session_required().into_response(),
        }
    }
}

fn session_required() -> AppError {
    UnauthorizedException {
        message: Some("session required".to_owned()),
        ..Default::default()
    }
    .into()
}

fn dependency(parts: &Parts) -> SessionDependency {
    parts
        .extensions
        .get::<SessionDependency>()
        .cloned()
        .unwrap_or_default()
}

/// The request's live session: Python's
/// `Depends(make_session_dependency())`.
///
/// Rejects with `401 session required`, or what the
/// [`SessionDependency`] extension's `on_missing` builds. Extract
/// `Option<CurrentSession>` for Python's `required=False`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurrentSession(pub Session);

impl<S: Send + Sync> FromRequestParts<S> for CurrentSession {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let config: SessionDependency = dependency(parts);
        match config.session(parts).await {
            Ok(Some(session)) => Ok(Self(session)),
            Ok(None) => Err(config.missing(parts)),
            Err(error) => Err(error.into_response()),
        }
    }
}

impl<S: Send + Sync> OptionalFromRequestParts<S> for CurrentSession {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        _state: &S,
    ) -> Result<Option<Self>, Self::Rejection> {
        dependency(parts)
            .session(parts)
            .await
            .map(|session| session.map(Self))
            .map_err(IntoResponse::into_response)
    }
}

/// Loads the account of a session's `user_id`; `Ok(None)` when it is gone.
pub type SessionUserLoaderFn<U> =
    Arc<dyn Fn(Uuid) -> BoxFuture<'static, Result<Option<U>, AppError>> + Send + Sync>;

/// The configuration of [`SessionUser`], as a request extension: Python's
/// `make_session_user_dependency(user_model, session_factory, ...)`.
///
/// The loader replaces the model and the database session (D20): it runs
/// on every request, so an account deactivated after the login loses
/// access on its next request.
pub struct SessionUserAuth<U> {
    dependency: SessionDependency,
    loader: SessionUserLoaderFn<U>,
    require_mfa: bool,
}

impl<U> Clone for SessionUserAuth<U> {
    fn clone(&self) -> Self {
        Self {
            dependency: self.dependency.clone(),
            loader: Arc::clone(&self.loader),
            require_mfa: self.require_mfa,
        }
    }
}

impl<U> fmt::Debug for SessionUserAuth<U> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SessionUserAuth")
            .field("dependency", &self.dependency)
            .field("require_mfa", &self.require_mfa)
            .finish_non_exhaustive()
    }
}

impl<U: AuthUser + Send + Sync + 'static> SessionUserAuth<U> {
    /// Resolve the cookie with `session_auth` and load the account with
    /// `loader`.
    #[must_use]
    pub fn new<F, Fut>(session_auth: SessionAuth, loader: F) -> Self
    where
        F: Fn(Uuid) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Option<U>, AppError>> + Send + 'static,
    {
        Self {
            dependency: SessionDependency::new().session_auth(session_auth),
            loader: Arc::new(move |user_id: Uuid| Box::pin(loader(user_id))),
            require_mfa: false,
        }
    }

    /// Answer with `handler` instead of the `401`, also for an account
    /// that is gone or inactive: Python's `on_missing=`.
    #[must_use]
    pub fn on_missing(mut self, handler: MissingSessionHandler) -> Self {
        self.dependency = self.dependency.on_missing(handler);
        self
    }

    /// Also require the second factor (`otp` in [`Session::amr`]); without
    /// it the answer is `403 this action requires MFA`.
    #[must_use]
    pub const fn require_mfa(mut self, require_mfa: bool) -> Self {
        self.require_mfa = require_mfa;
        self
    }

    async fn user(&self, parts: &mut Parts) -> Result<U, Response> {
        let session: Option<Session> = self
            .dependency
            .session(parts)
            .await
            .map_err(IntoResponse::into_response)?;
        let Some(session) = session else {
            return Err(self.dependency.missing(parts));
        };
        let user: Option<U> = (self.loader)(session.user_id)
            .await
            .map_err(IntoResponse::into_response)?;
        let Some(user) = user.filter(AuthUser::is_active) else {
            return Err(self.dependency.missing(parts));
        };
        if self.require_mfa && !session.amr.iter().any(|method| method == AMR_OTP) {
            return Err(AppError::from(ForbiddenException {
                message: Some("this action requires MFA".to_owned()),
                ..Default::default()
            })
            .into_response());
        }
        Ok(user)
    }
}

/// The active account behind the request's session: Python's
/// `Depends(make_session_user_dependency(...))`.
///
/// Reads the `SessionUserAuth<U>` extension; without it the request fails
/// with `500`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionUser<U>(pub U);

impl<S: Send + Sync, U: AuthUser + Send + Sync + 'static> FromRequestParts<S> for SessionUser<U> {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let config: SessionUserAuth<U> = parts
            .extensions
            .get::<SessionUserAuth<U>>()
            .cloned()
            .ok_or_else(|| missing_extension("SessionUserAuth").into_response())?;
        config.user(parts).await.map(Self)
    }
}
