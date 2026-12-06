//! [`make_session_router`]: the bundled login / logout / list endpoints,
//! Python's `tempest_fastapi_sdk.sessions.router`.

use std::fmt;

use axum::extract::{FromRequest, Path, Request};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{delete, get, post};
use axum::{Extension, Router};

use super::dependencies::CurrentSession;
use super::middleware::RequestSession;
use super::schemas::{SessionLoginSchema, SessionResponseSchema};
use super::service::{LoginOptions, SessionAuth, SessionLoginUser};
use crate::api::{
    ClearCookieOptions, SetCookieOptions, ValidJson, clear_cookie, get_client_ip_from_scope,
    set_cookie,
};
use crate::exceptions::AppError;
use crate::python::{latin1, request_cookie};
use crate::settings::{SessionCookieDeleteKwargs, SessionCookieKwargs};

/// The keyword arguments of [`make_session_router`].
///
/// Python's `tags` and `docs_locale` document the routes in OpenAPI; the
/// Rust router is not documented there yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRouterOptions {
    /// URL prefix of the five routes. Default `"/auth/session"`.
    pub prefix: String,
}

impl Default for SessionRouterOptions {
    fn default() -> Self {
        Self {
            prefix: "/auth/session".to_owned(),
        }
    }
}

/// [`make_session_router`] got a service without a user table: Python's
/// `ValueError`, with its message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionRouterError;

impl fmt::Display for SessionRouterError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(
            "make_session_router needs a SessionAuth built with user_model=; a SessionAuth from \
             authenticator= / from_credentials() has no user table for the bundled JSON login. \
             Write the login route with SessionAuth.login_with_credentials() instead.",
        )
    }
}

impl std::error::Error for SessionRouterError {}

fn with_session_cookie(mut response: Response, auth: &SessionAuth, plaintext: &str) -> Response {
    let kwargs: SessionCookieKwargs = auth.settings().session_cookie_kwargs();
    let options: SetCookieOptions = SetCookieOptions::from(&kwargs);
    match set_cookie(response.headers_mut(), &kwargs.key, plaintext, &options) {
        Ok(()) => response,
        Err(error) => {
            tracing::error!(error = %error, "cannot write the session cookie");
            AppError::default().into_response()
        }
    }
}

fn without_session_cookie(mut response: Response, auth: &SessionAuth) -> Response {
    let kwargs: SessionCookieDeleteKwargs = auth.settings().session_cookie_delete_kwargs();
    let options: ClearCookieOptions = ClearCookieOptions::from(&kwargs);
    match clear_cookie(response.headers_mut(), &kwargs.key, &options) {
        Ok(()) => response,
        Err(error) => {
            tracing::error!(error = %error, "cannot clear the session cookie");
            AppError::default().into_response()
        }
    }
}

async fn login(auth: SessionAuth, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let ip: String = get_client_ip_from_scope(&parts.headers, &parts.extensions, None);
    let user_agent: Option<String> = parts
        .headers
        .get("user-agent")
        .map(|value| latin1(value.as_bytes()));
    let previous: Option<String> =
        request_cookie(&parts.headers, &auth.settings().session_cookie_name);
    let payload: SessionLoginSchema =
        match ValidJson::<SessionLoginSchema>::from_request(Request::from_parts(parts, body), &())
            .await
        {
            Ok(ValidJson(payload)) => payload,
            Err(rejection) => return rejection,
        };
    let user: SessionLoginUser = match auth.authenticate(&payload.email, &payload.password).await {
        Ok(user) => user,
        Err(error) => return error.into_response(),
    };
    let options: LoginOptions = LoginOptions {
        ip: Some(ip),
        user_agent,
        previous_session_id: previous,
    };
    match auth.login(user.id, options).await {
        Ok((session, plaintext)) => {
            let body: SessionResponseSchema = SessionResponseSchema {
                user_id: user.id,
                expires_at: session.expires_at,
            };
            with_session_cookie(Json(body).into_response(), &auth, &plaintext)
        }
        Err(error) => error.into_response(),
    }
}

async fn logout(auth: SessionAuth, request: Request) -> Response {
    let cookie: Option<String> =
        request_cookie(request.headers(), &auth.settings().session_cookie_name);
    if let Some(cookie) = cookie.filter(|cookie| !cookie.is_empty())
        && let Err(error) = auth.revoke(&cookie).await
    {
        return error.into_response();
    }
    without_session_cookie(StatusCode::NO_CONTENT.into_response(), &auth)
}

async fn list_sessions(
    auth: SessionAuth,
    session: CurrentSession,
    request_session: Option<Extension<RequestSession>>,
) -> Response {
    let current: Option<String> =
        request_session.and_then(|Extension(resolved)| resolved.plaintext);
    match auth
        .list_sessions(session.0.user_id, current.as_deref())
        .await
    {
        Ok(summaries) => Json(summaries).into_response(),
        Err(error) => error.into_response(),
    }
}

async fn revoke_one(auth: SessionAuth, public_id: String, session: CurrentSession) -> Response {
    if let Err(error) = auth
        .revoke_by_public_id(session.0.user_id, &public_id)
        .await
    {
        return error.into_response();
    }
    let response: Response = StatusCode::NO_CONTENT.into_response();
    if session.0.session_id.starts_with(&public_id) {
        return without_session_cookie(response, &auth);
    }
    response
}

/// The bundled session router: Python's `make_session_router`.
///
/// Five routes under `options.prefix`:
///
/// - `POST /login`: check e-mail and password, open a session, set the
///   cookie (rotating the one the request carried).
/// - `POST /logout`: revoke the current session and clear the cookie;
///   idempotent, always `204`.
/// - `GET /me`: the live session.
/// - `GET /list`: the caller's sessions, `is_current` on this one.
/// - `DELETE /{public_id}`: revoke one of them; revoking your own clears
///   the cookie too.
///
/// The routes read the session [`SessionMiddleware`](super::SessionMiddleware)
/// resolved: add the middleware to the app.
///
/// # Errors
///
/// [`SessionRouterError`] when `service` checks an authenticator instead of
/// a user table: the JSON login takes an e-mail.
pub fn make_session_router<S>(
    service: SessionAuth,
    options: &SessionRouterOptions,
) -> Result<Router<S>, SessionRouterError>
where
    S: Clone + Send + Sync + 'static,
{
    if !service.has_user_table() {
        return Err(SessionRouterError);
    }
    let prefix: &str = options.prefix.trim_end_matches('/');
    let (on_login, on_logout, on_list, on_revoke) =
        (service.clone(), service.clone(), service.clone(), service);
    Ok(Router::new()
        .route(
            &format!("{prefix}/login"),
            post(move |request: Request| login(on_login.clone(), request)),
        )
        .route(
            &format!("{prefix}/logout"),
            post(move |request: Request| logout(on_logout.clone(), request)),
        )
        .route(
            &format!("{prefix}/me"),
            get(|CurrentSession(session): CurrentSession| async move { Json(session) }),
        )
        .route(
            &format!("{prefix}/list"),
            get(
                move |session: CurrentSession,
                      request_session: Option<Extension<RequestSession>>| {
                    list_sessions(on_list.clone(), session, request_session)
                },
            ),
        )
        .route(
            &format!("{prefix}/{{public_id}}"),
            delete(
                move |Path(public_id): Path<String>, session: CurrentSession| {
                    revoke_one(on_revoke.clone(), public_id, session)
                },
            ),
        ))
}
