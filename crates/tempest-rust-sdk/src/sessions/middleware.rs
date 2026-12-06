//! [`SessionMiddleware`]: resolves the session cookie once per request,
//! Python's `tempest_fastapi_sdk.sessions.middleware`.

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use axum::extract::Request;
use axum::response::{IntoResponse, Response};
use tower::{Layer, Service};

use super::schemas::Session;
use super::service::SessionAuth;
use crate::python::request_cookie;

/// What [`SessionMiddleware`] found, as a request extension: Python's
/// `request.state.session` and `request.state.session_id_plaintext`.
///
/// The extractors of this module read it before resolving the cookie
/// themselves.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RequestSession {
    /// The live session, `None` when the cookie is absent or resolves to
    /// nothing.
    pub session: Option<Session>,
    /// The raw cookie value, when the request carried one.
    pub plaintext: Option<String>,
}

impl RequestSession {
    /// Read the cookie of `headers` and resolve it with `auth`; an empty
    /// cookie is not looked up.
    pub(crate) async fn resolve(
        auth: &SessionAuth,
        headers: &axum::http::HeaderMap,
    ) -> Result<Self, crate::exceptions::AppError> {
        let plaintext: Option<String> =
            request_cookie(headers, &auth.settings().session_cookie_name);
        let session: Option<Session> = match plaintext.as_deref() {
            Some(cookie) if !cookie.is_empty() => auth.resolve(cookie).await?,
            _ => None,
        };
        Ok(Self { session, plaintext })
    }
}

/// Resolves the session cookie before the handler and stores a
/// [`RequestSession`] in the request extensions: Python's
/// `SessionMiddleware`.
///
/// The cookie name comes from the service's settings (Python passes the
/// settings separately). A store failure answers `500`.
///
/// ```
/// use std::sync::Arc;
/// use axum::{Router, routing::get};
/// use tempest_rust_sdk::sessions::{CurrentSession, MemorySessionStore, SessionAuth, SessionMiddleware};
/// use tempest_rust_sdk::settings::{BaseAppSettings, SessionSettings, SettingsSources};
///
/// let settings: SessionSettings = SessionSettings::load_from(SettingsSources::new()).unwrap();
/// let auth: SessionAuth =
///     SessionAuth::from_credentials("root", "s3cret", Arc::new(MemorySessionStore::new()), settings, None)
///         .unwrap();
/// let app: Router = Router::new()
///     .route("/me", get(|CurrentSession(session): CurrentSession| async move { session.user_id.to_string() }))
///     .layer(SessionMiddleware::new(auth));
/// ```
#[derive(Debug, Clone)]
pub struct SessionMiddleware {
    auth: SessionAuth,
}

impl SessionMiddleware {
    /// Resolve cookies with `auth`.
    #[must_use]
    pub const fn new(auth: SessionAuth) -> Self {
        Self { auth }
    }
}

impl<S> Layer<S> for SessionMiddleware {
    type Service = SessionMiddlewareService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        SessionMiddlewareService {
            inner,
            auth: self.auth.clone(),
        }
    }
}

/// The service [`SessionMiddleware`] wraps around the app.
#[derive(Debug, Clone)]
pub struct SessionMiddlewareService<S> {
    inner: S,
    auth: SessionAuth,
}

type ResponseFuture<E> = Pin<Box<dyn Future<Output = Result<Response, E>> + Send>>;

impl<S> Service<Request> for SessionMiddlewareService<S>
where
    S: Service<Request, Response = Response> + Clone + Send + 'static,
    S::Future: Send + 'static,
{
    type Response = Response;
    type Error = S::Error;
    type Future = ResponseFuture<S::Error>;

    fn poll_ready(&mut self, context: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(context)
    }

    fn call(&mut self, mut request: Request) -> Self::Future {
        let clone: S = self.inner.clone();
        let mut inner: S = std::mem::replace(&mut self.inner, clone);
        let auth: SessionAuth = self.auth.clone();
        Box::pin(async move {
            match RequestSession::resolve(&auth, request.headers()).await {
                Ok(resolved) => {
                    request.extensions_mut().insert(resolved);
                    inner.call(request).await
                }
                Err(error) => Ok(error.into_response()),
            }
        })
    }
}
