//! The route handlers of [`make_auth_router`](super::make_auth_router).

use std::sync::Arc;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{FromRequest, Path, Request};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use serde_json::{Map, Value};
use uuid::Uuid;

use super::{ACTIVATION_REQUEST_MESSAGE, RouterState};
use crate::api::extract::{body_value, reject};
use crate::api::get_client_ip_from_scope;
use crate::auth::exceptions::SignupThrottledException;
use crate::auth::login_flow::throttled_login;
use crate::auth::schemas::{
    ActivationRequestSchema, ActivationResendResponseSchema, ActivationResponseSchema,
    LoginResponseSchema, LoginSchema, LogoutSchema, RefreshSchema, SignupActivation, SignupPayload,
    SignupResponseSchema,
};
use crate::auth::service::{
    AuthSession, AuthUserModel, BackgroundEmails, UserAuthService, user_id,
};
use crate::auth::token_delivery::{apply_auth_cookies, clear_auth_cookies};
use crate::auth::token_types::{AMR_EMAIL_LINK, PASSWORD_AMR};
use crate::core::BoxFuture;
use crate::exceptions::{AppError, UnauthorizedException};
use crate::python::request_cookie;
use crate::schemas::input::parse_input;
use crate::schemas::{Loc, Schema};
use crate::throttle::ThrottleStatus;

/// A refusal on its way out: a validation `422` or an [`AppError`].
pub(super) struct Reply(pub(super) Response);

impl From<AppError> for Reply {
    fn from(error: AppError) -> Self {
        Self(error.into_response())
    }
}

pub(super) type Answer = Result<Response, Reply>;

/// A handler of the router: one request in, one response out.
pub(super) trait AuthHandler:
    Fn(Request) -> BoxFuture<'static, Response> + Clone + Send + Sync + 'static
{
}

impl<T> AuthHandler for T where
    T: Fn(Request) -> BoxFuture<'static, Response> + Clone + Send + Sync + 'static
{
}

/// Wrap `route` so each request runs with a background e-mail queue,
/// spawned only once the handler answered successfully.
pub(super) fn handler<U, F>(state: &Arc<RouterState<U>>, route: F) -> impl AuthHandler
where
    U: AuthUserModel,
    F: Fn(Arc<RouterState<U>>, Request) -> BoxFuture<'static, Answer>
        + Copy
        + Send
        + Sync
        + 'static,
{
    let state: Arc<RouterState<U>> = Arc::clone(state);
    move |request: Request| {
        let state: Arc<RouterState<U>> = Arc::clone(&state);
        Box::pin(async move {
            let background: BackgroundEmails = BackgroundEmails::new();
            match background.scope(route(state, request)).await {
                Ok(response) => {
                    background.spawn();
                    response
                }
                Err(Reply(response)) => response,
            }
        }) as BoxFuture<'static, Response>
    }
}

/// The JSON body, validated as Python's request model does.
pub(super) async fn body(request: Request) -> Result<(Parts, Value), Reply> {
    let (parts, body) = request.into_parts();
    let bytes: Bytes = Bytes::from_request(Request::from_parts(parts.clone(), body), &())
        .await
        .map_err(|rejection| Reply(rejection.into_response()))?;
    let value: Value = body_value(&parts.headers, &bytes).map_err(|error| Reply(reject(error)))?;
    Ok((parts, value))
}

/// The body of an authenticated route, read as FastAPI does: malformed
/// JSON answers `422` before the token is looked at, a missing body
/// only after it.
#[cfg(any(feature = "mfa", feature = "http", feature = "webauthn"))]
pub(super) async fn authenticated<U: AuthUserModel>(
    state: &RouterState<U>,
    request: Request,
) -> Result<(Parts, U::Model, Value), Reply> {
    let (parts, body) = request.into_parts();
    let bytes: Bytes = Bytes::from_request(Request::from_parts(parts.clone(), body), &())
        .await
        .map_err(|rejection| Reply(rejection.into_response()))?;
    let value: Option<Value> = if bytes.is_empty() {
        None
    } else {
        Some(body_value(&parts.headers, &bytes).map_err(|error| Reply(reject(error)))?)
    };
    let user: U::Model = state.current_user.authenticate(&parts).await?;
    let value: Value = match value {
        Some(value) => value,
        None => body_value(&parts.headers, &bytes).map_err(|error| Reply(reject(error)))?,
    };
    Ok((parts, user, value))
}

pub(super) fn parse<T: Schema>(value: &Value) -> Result<T, Reply> {
    parse_input::<T>(value, &[Loc::from("body")]).map_err(|error| Reply(reject(error)))
}

pub(super) fn json<T: Serialize>(status: StatusCode, headers: HeaderMap, body: &T) -> Response {
    (status, headers, Json(body)).into_response()
}

pub(super) fn client_ip<U: AuthUserModel>(state: &RouterState<U>, parts: &Parts) -> String {
    get_client_ip_from_scope(
        &parts.headers,
        &parts.extensions,
        state.trusted_ip_header.as_deref(),
    )
}

pub(super) fn amr(methods: &[&str]) -> Vec<String> {
    methods.iter().map(|method| (*method).to_owned()).collect()
}

pub(super) fn service<U: AuthUserModel>(state: &RouterState<U>) -> &UserAuthService<U> {
    &state.service
}

/// Step one of a login-equivalent route: the MFA challenge, or the pair.
pub(super) async fn login_step<U: AuthUserModel>(
    state: &RouterState<U>,
    session: &mut AuthSession,
    user: &U::Model,
    methods: &[String],
) -> Result<LoginResponseSchema, AppError> {
    let id: Uuid = user_id::<U>(user);
    if let Some(mfa_token) = state
        .mfa_challenge
        .as_ref()
        .and_then(|challenge| challenge(user, methods))
    {
        session.commit().await?;
        return Ok(LoginResponseSchema::challenge(id, mfa_token));
    }
    let (access, refresh): (String, String) = service(state)
        .issue_token_pair(session, user, None, Some(methods))
        .await?;
    session.commit().await?;
    Ok(LoginResponseSchema::pair(id, access, refresh))
}

pub(super) fn signup<U: AuthUserModel>(state: &Arc<RouterState<U>>) -> impl AuthHandler {
    handler(state, |state: Arc<RouterState<U>>, request: Request| {
        Box::pin(async move {
            let (parts, value): (Parts, Value) = body(request).await?;
            let payload: Box<dyn SignupPayload> =
                (state.signup_schema)(&value).map_err(|error| Reply(reject(error)))?;
            if let Some(throttle) = &state.signup_throttle {
                let attempt: ThrottleStatus = throttle
                    .hit(&format!("signup:{}", client_ip(&state, &parts)))
                    .await
                    .map_err(AppError::from)?;
                if attempt.attempts > throttle.max_attempts {
                    return Err(AppError::from(SignupThrottledException {
                        message: Some(SignupThrottledException::MESSAGE.to_owned()),
                        retry_after_seconds: Some(attempt.retry_after_seconds),
                    })
                    .into());
                }
            }
            let columns = service(&state).signup_column_names();
            let fields: Map<String, Value> = payload
                .fields()
                .into_iter()
                .filter(|(key, _)| columns.contains(key))
                .collect();
            let mut session: AuthSession = AuthSession::new(state.db.clone());
            let (user, activation): (U::Model, SignupActivation) = service(&state)
                .signup(
                    &mut session,
                    payload.email(),
                    payload.password(),
                    payload.name(),
                    &fields,
                )
                .await?;
            if let Some(hook) = &state.on_signup {
                hook(&mut session, &user, payload.as_ref()).await?;
            }
            let id: Uuid = user_id::<U>(&user);
            if let SignupActivation::Active = activation {
                let (access, refresh): (String, String) = service(&state)
                    .issue_token_pair(&mut session, &user, None, Some(&amr(PASSWORD_AMR)))
                    .await?;
                session.commit().await?;
                return Ok(json(
                    StatusCode::CREATED,
                    HeaderMap::new(),
                    &SignupResponseSchema {
                        user_id: id,
                        activation_required: false,
                        activation_url: None,
                        access_token: Some(access),
                        refresh_token: Some(refresh),
                    },
                ));
            }
            session.commit().await?;
            let surfaced: bool = service(&state)
                .auth_settings()
                .auth_return_token_in_response
                || service(&state).email().is_none();
            let activation_url: Option<String> = match activation {
                SignupActivation::Token(token) if surfaced => Some(token.url),
                _ => None,
            };
            Ok(json(
                StatusCode::CREATED,
                HeaderMap::new(),
                &SignupResponseSchema {
                    user_id: id,
                    activation_required: true,
                    activation_url,
                    access_token: None,
                    refresh_token: None,
                },
            ))
        })
    })
}

pub(super) fn activate<U: AuthUserModel>(state: &Arc<RouterState<U>>) -> impl AuthHandler {
    handler(state, |state: Arc<RouterState<U>>, request: Request| {
        Box::pin(async move {
            let (mut parts, _) = request.into_parts();
            let Path(token): Path<String> =
                <Path<String> as axum::extract::FromRequestParts<()>>::from_request_parts(
                    &mut parts,
                    &(),
                )
                .await
                .map_err(
                    |rejection: axum::extract::rejection::PathRejection| {
                        Reply(rejection.into_response())
                    },
                )?;
            let mut session: AuthSession = AuthSession::new(state.db.clone());
            let user: U::Model = service(&state).activate(&mut session, &token).await?;
            let step: LoginResponseSchema =
                login_step(&state, &mut session, &user, &amr(&[AMR_EMAIL_LINK])).await?;
            Ok(json(
                StatusCode::OK,
                HeaderMap::new(),
                &ActivationResponseSchema {
                    user_id: step.user_id,
                    access_token: step.access_token,
                    refresh_token: step.refresh_token,
                    mfa_required: step.mfa_required,
                    mfa_token: step.mfa_token,
                },
            ))
        })
    })
}

pub(super) fn activation_request<U: AuthUserModel>(
    state: &Arc<RouterState<U>>,
) -> impl AuthHandler {
    handler(state, |state: Arc<RouterState<U>>, request: Request| {
        Box::pin(async move {
            let (_, value): (Parts, Value) = body(request).await?;
            let payload: ActivationRequestSchema = parse(&value)?;
            let mut session: AuthSession = AuthSession::new(state.db.clone());
            let token = service(&state)
                .request_activation(&mut session, payload.email.as_str())
                .await?;
            session.commit().await?;
            Ok(json(
                StatusCode::ACCEPTED,
                HeaderMap::new(),
                &ActivationResendResponseSchema {
                    message: ACTIVATION_REQUEST_MESSAGE.to_owned(),
                    activation_url: token.map(|token| token.url),
                },
            ))
        })
    })
}

async fn throttled<U: AuthUserModel>(
    state: &RouterState<U>,
    session: &mut AuthSession,
    parts: &Parts,
    payload: &LoginSchema,
) -> Result<U::Model, AppError> {
    throttled_login(
        service(state),
        session,
        payload.email.as_str(),
        &payload.password,
        &client_ip(state, parts),
        &state.throttles,
    )
    .await
}

pub(super) fn login<U: AuthUserModel>(state: &Arc<RouterState<U>>) -> impl AuthHandler {
    handler(state, |state: Arc<RouterState<U>>, request: Request| {
        Box::pin(async move {
            let (parts, value): (Parts, Value) = body(request).await?;
            let payload: LoginSchema = parse(&value)?;
            let mut session: AuthSession = AuthSession::new(state.db.clone());
            let user: U::Model = throttled(&state, &mut session, &parts, &payload).await?;
            let step: LoginResponseSchema =
                login_step(&state, &mut session, &user, &amr(PASSWORD_AMR)).await?;
            Ok(json(StatusCode::OK, HeaderMap::new(), &step))
        })
    })
}

pub(super) fn refresh<U: AuthUserModel>(state: &Arc<RouterState<U>>) -> impl AuthHandler {
    handler(state, |state: Arc<RouterState<U>>, request: Request| {
        Box::pin(async move {
            let (_, value): (Parts, Value) = body(request).await?;
            let payload: RefreshSchema = parse(&value)?;
            let mut session: AuthSession = AuthSession::new(state.db.clone());
            let (user, access, refresh): (U::Model, String, String) = service(&state)
                .refresh_tokens(&mut session, &payload.refresh_token)
                .await?;
            session.commit().await?;
            Ok(json(
                StatusCode::OK,
                HeaderMap::new(),
                &LoginResponseSchema::pair(user_id::<U>(&user), access, refresh),
            ))
        })
    })
}

pub(super) fn logout<U: AuthUserModel>(state: &Arc<RouterState<U>>) -> impl AuthHandler {
    handler(state, |state: Arc<RouterState<U>>, request: Request| {
        Box::pin(async move {
            let (_, value): (Parts, Value) = body(request).await?;
            let payload: LogoutSchema = parse(&value)?;
            let mut session: AuthSession = AuthSession::new(state.db.clone());
            service(&state)
                .revoke_refresh_token(&mut session, &payload.refresh_token, payload.all_sessions)
                .await?;
            session.commit().await?;
            Ok(StatusCode::NO_CONTENT.into_response())
        })
    })
}

pub(super) fn me<U: AuthUserModel>(state: &Arc<RouterState<U>>) -> impl AuthHandler {
    handler(state, |state: Arc<RouterState<U>>, request: Request| {
        Box::pin(async move {
            let (parts, _) = request.into_parts();
            let user: U::Model = state.current_user.authenticate(&parts).await?;
            Ok(json(
                StatusCode::OK,
                HeaderMap::new(),
                &service(&state).user_schema(&user),
            ))
        })
    })
}

pub(super) fn login_cookie<U: AuthUserModel>(state: &Arc<RouterState<U>>) -> impl AuthHandler {
    handler(state, |state: Arc<RouterState<U>>, request: Request| {
        Box::pin(async move {
            let (parts, value): (Parts, Value) = body(request).await?;
            let payload: LoginSchema = parse(&value)?;
            let mut session: AuthSession = AuthSession::new(state.db.clone());
            let user: U::Model = throttled(&state, &mut session, &parts, &payload).await?;
            let step: LoginResponseSchema =
                login_step(&state, &mut session, &user, &amr(PASSWORD_AMR)).await?;
            if step.mfa_required {
                return Ok(json(StatusCode::OK, HeaderMap::new(), &step));
            }
            let mut headers: HeaderMap = HeaderMap::new();
            apply_auth_cookies(
                &mut headers,
                step.access_token.as_deref().unwrap_or_default(),
                step.refresh_token.as_deref(),
                &state.cookies,
            )?;
            Ok(json(
                StatusCode::OK,
                headers,
                &LoginResponseSchema::user_only(step.user_id),
            ))
        })
    })
}

pub(super) fn refresh_cookie<U: AuthUserModel>(state: &Arc<RouterState<U>>) -> impl AuthHandler {
    handler(state, |state: Arc<RouterState<U>>, request: Request| {
        Box::pin(async move {
            let Some(token) = request_cookie(request.headers(), &state.cookies.refresh_name)
                .filter(|token| !token.is_empty())
            else {
                return Err(AppError::from(UnauthorizedException {
                    message: Some("Missing refresh token cookie".to_owned()),
                    ..UnauthorizedException::default()
                })
                .into());
            };
            let mut session: AuthSession = AuthSession::new(state.db.clone());
            let (user, access, refresh): (U::Model, String, String) =
                service(&state).refresh_tokens(&mut session, &token).await?;
            session.commit().await?;
            let mut headers: HeaderMap = HeaderMap::new();
            apply_auth_cookies(&mut headers, &access, Some(&refresh), &state.cookies)?;
            Ok(json(
                StatusCode::OK,
                headers,
                &LoginResponseSchema::user_only(user_id::<U>(&user)),
            ))
        })
    })
}

pub(super) fn logout_cookie<U: AuthUserModel>(state: &Arc<RouterState<U>>) -> impl AuthHandler {
    handler(state, |state: Arc<RouterState<U>>, request: Request| {
        Box::pin(async move {
            let token: Option<String> =
                request_cookie(request.headers(), &state.cookies.refresh_name)
                    .filter(|token| !token.is_empty());
            if let Some(token) = token
                && service(&state).refresh_tokens_enabled()
            {
                let mut session: AuthSession = AuthSession::new(state.db.clone());
                service(&state)
                    .revoke_refresh_token(&mut session, &token, false)
                    .await?;
                session.commit().await?;
            }
            let mut headers: HeaderMap = HeaderMap::new();
            clear_auth_cookies(&mut headers, &state.cookies)?;
            Ok((StatusCode::NO_CONTENT, headers).into_response())
        })
    })
}
