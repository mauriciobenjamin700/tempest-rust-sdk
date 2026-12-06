//! The password and e-mail routes of
//! [`make_auth_router`](super::make_auth_router): reset, change, e-mail
//! change, verification and recovery.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode, header};
use axum::routing::post;
use serde_json::{Map, Value};
use uuid::Uuid;

use super::RouterState;
use super::handlers::{
    AuthHandler, Reply, amr, body, client_ip, handler, json, login_step, parse, service,
};
use crate::auth::schemas::{
    EmailChangeConfirmSchema, EmailChangeRequestSchema, EmailChangeResponseSchema,
    EmailChangeToken, EmailRecoveryRequestSchema, EmailVerificationToken, LoginResponseSchema,
    PasswordChangeSchema, PasswordResetConfirmSchema, PasswordResetRequestSchema,
    PasswordResetResponseSchema, PasswordResetToken,
};
use crate::auth::service::{
    AuthSession, AuthUserModel, EmailRecoveryOptions, SecondFactor, UserAuthService, user_id,
};
use crate::auth::token_delivery::apply_auth_cookies;
use crate::auth::token_types::{AMR_EMAIL_LINK, MFA_AMR, MFA_AMR_METHODS, PASSWORD_AMR, token_amr};
use crate::exceptions::{AppError, UnauthorizedException};

/// Message of `POST /auth/password-reset/request`, the same for every
/// address.
pub const PASSWORD_RESET_REQUEST_MESSAGE: &str =
    "If the email matches an account, a reset link was sent.";

/// Message of `POST /auth/email-change/request`.
pub const EMAIL_CHANGE_REQUEST_MESSAGE: &str = "Check your new inbox to confirm the change.";

/// Message of `POST /auth/email-change/confirm`.
pub const EMAIL_CHANGE_CONFIRM_MESSAGE: &str = "Your email was changed.";

/// Message of `POST /auth/email-verify/request`.
pub const EMAIL_VERIFY_REQUEST_MESSAGE: &str = "Check your inbox to verify your email.";

/// Message of `POST /auth/email-verify/confirm`.
pub const EMAIL_VERIFY_CONFIRM_MESSAGE: &str = "Your email was verified.";

/// Message of `POST /auth/email-recovery/request`, the same for every
/// outcome but a hard error.
pub const EMAIL_RECOVERY_REQUEST_MESSAGE: &str =
    "If the details match an account, a confirmation link was sent.";

/// Mount the password and e-mail routes under `prefix`.
pub(super) fn mount<U: AuthUserModel>(
    router: Router,
    state: &Arc<RouterState<U>>,
    prefix: &str,
) -> Router {
    let mut router: Router = router
        .route(
            &format!("{prefix}/password-reset/request"),
            post(password_reset_request(state)),
        )
        .route(
            &format!("{prefix}/password-reset/confirm"),
            post(password_reset_confirm(state)),
        )
        .route(
            &format!("{prefix}/password-change"),
            post(password_change(state)),
        )
        .route(
            &format!("{prefix}/email-change/request"),
            post(email_change_request(state)),
        )
        .route(
            &format!("{prefix}/email-change/confirm"),
            post(email_change_confirm(state)),
        )
        .route(
            &format!("{prefix}/email-verify/request"),
            post(email_verify_request(state)),
        )
        .route(
            &format!("{prefix}/email-verify/confirm"),
            post(email_verify_confirm(state)),
        );
    if service(state).auth_settings().auth_email_recovery_enabled {
        router = router.route(
            &format!("{prefix}/email-recovery/request"),
            post(email_recovery_request(state)),
        );
    }
    router
}

fn email_answer(status: StatusCode, message: &str, confirm_url: Option<String>) -> Reply {
    Reply(json(
        status,
        HeaderMap::new(),
        &EmailChangeResponseSchema {
            message: message.to_owned(),
            confirm_url,
        },
    ))
}

fn password_reset_request<U: AuthUserModel>(state: &Arc<RouterState<U>>) -> impl AuthHandler {
    handler(state, |state: Arc<RouterState<U>>, request: Request| {
        Box::pin(async move {
            let (_, value): (Parts, Value) = body(request).await?;
            let payload: PasswordResetRequestSchema = parse(&value)?;
            let mut session: AuthSession = AuthSession::new(state.db.clone());
            let token: Option<PasswordResetToken> = service(&state)
                .request_password_reset(&mut session, payload.email.as_str())
                .await?;
            session.commit().await?;
            Ok(json(
                StatusCode::ACCEPTED,
                HeaderMap::new(),
                &PasswordResetResponseSchema {
                    message: PASSWORD_RESET_REQUEST_MESSAGE.to_owned(),
                    reset_url: token.map(|token| token.url),
                },
            ))
        })
    })
}

fn password_reset_confirm<U: AuthUserModel>(state: &Arc<RouterState<U>>) -> impl AuthHandler {
    handler(state, |state: Arc<RouterState<U>>, request: Request| {
        Box::pin(async move {
            let (_, value): (Parts, Value) = body(request).await?;
            let payload: PasswordResetConfirmSchema = parse(&value)?;
            let mut session: AuthSession = AuthSession::new(state.db.clone());
            let user: U::Model = service(&state)
                .confirm_password_reset(
                    &mut session,
                    &payload.token,
                    &payload.new_password,
                    true,
                    true,
                )
                .await?;
            let step: LoginResponseSchema =
                login_step(&state, &mut session, &user, &amr(&[AMR_EMAIL_LINK])).await?;
            Ok(json(StatusCode::OK, HeaderMap::new(), &step))
        })
    })
}

/// The `amr` a password change keeps from the caller's access token: its
/// methods minus any second factor, or `["pwd"]` when nothing is left.
fn kept_amr(claims: &Map<String, Value>) -> Vec<String> {
    let kept: Vec<String> = token_amr(claims)
        .unwrap_or_default()
        .into_iter()
        .filter(|method| !MFA_AMR_METHODS.contains(&method.as_str()))
        .collect();
    if kept.is_empty() {
        amr(PASSWORD_AMR)
    } else {
        kept
    }
}

pub(super) fn invalid_mfa_code() -> AppError {
    UnauthorizedException {
        message: Some("invalid MFA code".to_owned()),
        ..UnauthorizedException::default()
    }
    .into()
}

/// Whether the request authenticated with an `Authorization: Bearer`
/// header rather than the access cookie.
fn bearer_caller(parts: &Parts) -> bool {
    parts
        .headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.to_ascii_lowercase().starts_with("bearer "))
}

/// What a password change answers once the password is written: the MFA
/// challenge (`Err`), or the `amr` of the new pair (`Ok`).
async fn password_change_step<U: AuthUserModel>(
    state: &RouterState<U>,
    session: &mut AuthSession,
    user: &U::Model,
    claims: &Map<String, Value>,
    payload: &PasswordChangeSchema,
) -> Result<(U::Model, Result<Vec<String>, LoginResponseSchema>), AppError> {
    let account: &UserAuthService<U> = service(state);
    let enrolled: Option<&Arc<dyn SecondFactor<U::Model>>> = state
        .second_factor
        .as_ref()
        .filter(|second_factor| second_factor.is_enrolled(user));
    let (Some(second_factor), Some(code)) = (enrolled, payload.code.as_deref()) else {
        let changed: U::Model = account
            .change_password(
                session,
                user,
                &payload.current_password,
                &payload.new_password,
                true,
            )
            .await?;
        let challenge: Option<String> = enrolled
            .and(state.mfa_challenge.as_ref())
            .and_then(|challenge| challenge(&changed, &amr(PASSWORD_AMR)));
        let next: Result<Vec<String>, LoginResponseSchema> = match challenge {
            Some(mfa_token) => Err(LoginResponseSchema::challenge(
                user_id::<U>(&changed),
                mfa_token,
            )),
            None => Ok(kept_amr(claims)),
        };
        return Ok((changed, next));
    };
    account.verify_current_password(user, &payload.current_password)?;
    if !second_factor.verify(session, user, code).await? {
        return Err(invalid_mfa_code());
    }
    let changed: U::Model = account
        .change_password(
            session,
            user,
            &payload.current_password,
            &payload.new_password,
            true,
        )
        .await?;
    Ok((changed, Ok(amr(MFA_AMR))))
}

fn password_change<U: AuthUserModel>(state: &Arc<RouterState<U>>) -> impl AuthHandler {
    handler(state, |state: Arc<RouterState<U>>, request: Request| {
        Box::pin(async move {
            let (parts, value): (Parts, Value) = body(request).await?;
            let user: U::Model = state.current_user.authenticate(&parts).await?;
            let claims: Map<String, Value> = state.current_user.bearer().verify(&parts)?;
            let payload: PasswordChangeSchema = parse(&value)?;
            let mut session: AuthSession = AuthSession::new(state.db.clone());
            let (user, next) =
                password_change_step(&state, &mut session, &user, &claims, &payload).await?;
            let methods: Vec<String> = match next {
                Ok(methods) => methods,
                Err(challenge) => {
                    session.commit().await?;
                    return Ok(json(StatusCode::OK, HeaderMap::new(), &challenge));
                }
            };
            let id: Uuid = user_id::<U>(&user);
            let (access, refresh): (String, String) = service(&state)
                .issue_token_pair(&mut session, &user, None, Some(&methods))
                .await?;
            session.commit().await?;
            if state.cookie_enabled && !bearer_caller(&parts) {
                let mut headers: HeaderMap = HeaderMap::new();
                apply_auth_cookies(&mut headers, &access, Some(&refresh), &state.cookies)?;
                return Ok(json(
                    StatusCode::OK,
                    headers,
                    &LoginResponseSchema::user_only(id),
                ));
            }
            Ok(json(
                StatusCode::OK,
                HeaderMap::new(),
                &LoginResponseSchema::pair(id, access, refresh),
            ))
        })
    })
}

fn email_change_request<U: AuthUserModel>(state: &Arc<RouterState<U>>) -> impl AuthHandler {
    handler(state, |state: Arc<RouterState<U>>, request: Request| {
        Box::pin(async move {
            let (parts, value): (Parts, Value) = body(request).await?;
            let user: U::Model = state.current_user.authenticate(&parts).await?;
            let payload: EmailChangeRequestSchema = parse(&value)?;
            let mut session: AuthSession = AuthSession::new(state.db.clone());
            let token: Option<EmailChangeToken> = service(&state)
                .request_email_change(
                    &mut session,
                    &user,
                    &payload.current_password,
                    payload.new_email.as_str(),
                )
                .await?;
            session.commit().await?;
            let Reply(response) = email_answer(
                StatusCode::ACCEPTED,
                EMAIL_CHANGE_REQUEST_MESSAGE,
                token.map(|token| token.url),
            );
            Ok(response)
        })
    })
}

fn email_change_confirm<U: AuthUserModel>(state: &Arc<RouterState<U>>) -> impl AuthHandler {
    handler(state, |state: Arc<RouterState<U>>, request: Request| {
        Box::pin(async move {
            let (_, value): (Parts, Value) = body(request).await?;
            let payload: EmailChangeConfirmSchema = parse(&value)?;
            let mut session: AuthSession = AuthSession::new(state.db.clone());
            service(&state)
                .confirm_email_change(&mut session, &payload.token, true)
                .await?;
            session.commit().await?;
            let Reply(response) = email_answer(StatusCode::OK, EMAIL_CHANGE_CONFIRM_MESSAGE, None);
            Ok(response)
        })
    })
}

fn email_verify_request<U: AuthUserModel>(state: &Arc<RouterState<U>>) -> impl AuthHandler {
    handler(state, |state: Arc<RouterState<U>>, request: Request| {
        Box::pin(async move {
            let (parts, _): (Parts, Body) = request.into_parts();
            let user: U::Model = state.current_user.authenticate(&parts).await?;
            let mut session: AuthSession = AuthSession::new(state.db.clone());
            let token: Option<EmailVerificationToken> = service(&state)
                .request_email_verification(&mut session, &user)
                .await?;
            session.commit().await?;
            let Reply(response) = email_answer(
                StatusCode::ACCEPTED,
                EMAIL_VERIFY_REQUEST_MESSAGE,
                token.map(|token| token.url),
            );
            Ok(response)
        })
    })
}

fn email_verify_confirm<U: AuthUserModel>(state: &Arc<RouterState<U>>) -> impl AuthHandler {
    handler(state, |state: Arc<RouterState<U>>, request: Request| {
        Box::pin(async move {
            let (_, value): (Parts, Value) = body(request).await?;
            let payload: EmailChangeConfirmSchema = parse(&value)?;
            let mut session: AuthSession = AuthSession::new(state.db.clone());
            service(&state)
                .confirm_email_verification(&mut session, &payload.token)
                .await?;
            session.commit().await?;
            let Reply(response) = email_answer(StatusCode::OK, EMAIL_VERIFY_CONFIRM_MESSAGE, None);
            Ok(response)
        })
    })
}

fn email_recovery_request<U: AuthUserModel>(state: &Arc<RouterState<U>>) -> impl AuthHandler {
    handler(state, |state: Arc<RouterState<U>>, request: Request| {
        Box::pin(async move {
            let (parts, value): (Parts, Value) = body(request).await?;
            let payload: EmailRecoveryRequestSchema = parse(&value)?;
            let ip: String = client_ip(&state, &parts);
            let mut session: AuthSession = AuthSession::new(state.db.clone());
            let token: Option<EmailChangeToken> = service(&state)
                .request_email_recovery(
                    &mut session,
                    payload.email.as_str(),
                    payload.new_email.as_str(),
                    &payload.current_password,
                    EmailRecoveryOptions {
                        mfa_code: payload.mfa_code.as_deref(),
                        second_factor: state.second_factor.as_deref(),
                        login_throttle: state.throttles.per_email.as_deref(),
                        login_ip_throttle: state.throttles.per_ip.as_deref(),
                        client_ip: Some(&ip),
                    },
                )
                .await?;
            session.commit().await?;
            let Reply(response) = email_answer(
                StatusCode::ACCEPTED,
                EMAIL_RECOVERY_REQUEST_MESSAGE,
                token.map(|token| token.url),
            );
            Ok(response)
        })
    })
}
