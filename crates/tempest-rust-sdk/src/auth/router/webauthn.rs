//! The passkey routes of [`make_auth_router`](super::make_auth_router):
//! `POST /webauthn/register/begin`, `/register/complete`,
//! `/authenticate/begin`, `/authenticate/complete`,
//! `GET /webauthn/credentials` and `POST /webauthn/credentials/delete`,
//! mounted when `AUTH_WEBAUTHN_ENABLED` (and the `webauthn` feature) is on.

use std::sync::Arc;

use axum::Router;
use axum::extract::Request;
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use serde_json::Value;

use super::RouterState;
use super::account::invalid_mfa_code;
use super::handlers::{AuthHandler, amr, authenticated, body, handler, json, parse, service};
use crate::auth::schemas::{
    LoginResponseSchema, WebAuthnAuthenticateBeginSchema, WebAuthnAuthenticateCompleteSchema,
    WebAuthnCredentialSchema, WebAuthnDeleteSchema, WebAuthnOptionsSchema,
    WebAuthnRegisterBeginSchema, WebAuthnRegisterCompleteSchema,
};
use crate::auth::service::{AuthSession, AuthUserModel, SecondFactor, UserAuthService, user_id};
use crate::auth::token_types::AMR_HARDWARE_KEY;
use crate::auth::webauthn::{WebAuthnService, WebAuthnServiceOptions, websafe_decode};
use crate::db::user_webauthn_credential_model::Model as CredentialModel;
use crate::exceptions::{AppError, ValidationException};
use crate::settings::AuthSettings;

/// Add the six routes under `prefix`.
pub(super) fn mount<U: AuthUserModel>(
    router: Router,
    prefix: &str,
    state: &Arc<RouterState<U>>,
) -> Router {
    router
        .route(
            &format!("{prefix}/webauthn/register/begin"),
            post(register_begin(state)),
        )
        .route(
            &format!("{prefix}/webauthn/register/complete"),
            post(register_complete(state)),
        )
        .route(
            &format!("{prefix}/webauthn/authenticate/begin"),
            post(authenticate_begin(state)),
        )
        .route(
            &format!("{prefix}/webauthn/authenticate/complete"),
            post(authenticate_complete(state)),
        )
        .route(
            &format!("{prefix}/webauthn/credentials"),
            get(list_credentials(state)),
        )
        .route(
            &format!("{prefix}/webauthn/credentials/delete"),
            post(delete_credential(state)),
        )
}

/// The passkey service an option resolves to, built over `service`.
///
/// # Panics
///
/// `AUTH_WEBAUTHN_ENABLED` without `options`, or `options` with an empty
/// `AUTH_WEBAUTHN_RP_ID`.
pub(super) fn state<U: AuthUserModel>(
    settings: &AuthSettings,
    service: &UserAuthService<U>,
    options: Option<WebAuthnServiceOptions>,
) -> Option<WebAuthnService<U>> {
    let passkeys: Option<WebAuthnService<U>> = options.map(|options| {
        WebAuthnService::new(service.clone(), options).unwrap_or_else(|error| panic!("{error}"))
    });
    assert!(
        !settings.auth_webauthn_enabled || passkeys.is_some(),
        "AUTH_WEBAUTHN_ENABLED=True requires a configured WebAuthnServiceOptions passed to \
         make_auth_router(AuthRouterOptions {{ webauthn: Some(...), .. }})."
    );
    passkeys
}

fn passkeys<U: AuthUserModel>(state: &RouterState<U>) -> Result<&WebAuthnService<U>, AppError> {
    state.webauthn.as_ref().ok_or_else(AppError::default)
}

/// Python's `reauthenticate` with the router's second factor: the
/// password, then, for an enrolled account, a code spent as at login.
async fn reauthenticate<U: AuthUserModel>(
    state: &RouterState<U>,
    session: &mut AuthSession,
    user: &U::Model,
    payload: &WebAuthnRegisterBeginSchema,
) -> Result<U::Model, AppError> {
    service(state).verify_current_password(user, &payload.current_password)?;
    let user: U::Model = service(state).get_user(session, user_id::<U>(user)).await?;
    let enrolled: Option<&Arc<dyn SecondFactor<U::Model>>> = state
        .second_factor
        .as_ref()
        .filter(|second_factor| second_factor.is_enrolled(&user));
    let Some(second_factor) = enrolled else {
        return Ok(user);
    };
    let Some(code) = payload.code.as_deref() else {
        return Err(invalid_mfa_code());
    };
    if !second_factor.verify(session, &user, code).await? {
        return Err(invalid_mfa_code());
    }
    Ok(user)
}

fn register_begin<U: AuthUserModel>(state: &Arc<RouterState<U>>) -> impl AuthHandler {
    handler(state, |state: Arc<RouterState<U>>, request: Request| {
        Box::pin(async move {
            let (_, user, value): (Parts, U::Model, Value) = authenticated(&state, request).await?;
            let payload: WebAuthnRegisterBeginSchema = parse(&value)?;
            let mut session: AuthSession = AuthSession::new(state.db.clone());
            let user: U::Model = reauthenticate(&state, &mut session, &user, &payload).await?;
            session.commit().await?;
            let mut session: AuthSession = AuthSession::new(state.db.clone());
            let (options, challenge_id): (Value, String) = passkeys(&state)?
                .register_begin(&mut session, &user)
                .await?;
            Ok(json(
                StatusCode::OK,
                HeaderMap::new(),
                &WebAuthnOptionsSchema {
                    challenge_id,
                    options,
                },
            ))
        })
    })
}

fn register_complete<U: AuthUserModel>(state: &Arc<RouterState<U>>) -> impl AuthHandler {
    handler(state, |state: Arc<RouterState<U>>, request: Request| {
        Box::pin(async move {
            let (_, user, value): (Parts, U::Model, Value) = authenticated(&state, request).await?;
            let payload: WebAuthnRegisterCompleteSchema = parse(&value)?;
            let mut session: AuthSession = AuthSession::new(state.db.clone());
            let record: CredentialModel = passkeys(&state)?
                .register_complete(
                    &mut session,
                    &user,
                    &payload.challenge_id,
                    &payload.credential,
                    payload.name.as_deref(),
                )
                .await?;
            session.commit().await?;
            Ok(json(
                StatusCode::OK,
                HeaderMap::new(),
                &WebAuthnCredentialSchema::from(record),
            ))
        })
    })
}

fn authenticate_begin<U: AuthUserModel>(state: &Arc<RouterState<U>>) -> impl AuthHandler {
    handler(state, |state: Arc<RouterState<U>>, request: Request| {
        Box::pin(async move {
            let (_, value): (Parts, Value) = body(request).await?;
            let payload: WebAuthnAuthenticateBeginSchema = parse(&value)?;
            let mut session: AuthSession = AuthSession::new(state.db.clone());
            let (options, challenge_id): (Value, String) = passkeys(&state)?
                .authenticate_begin(&mut session, payload.email.as_deref())
                .await?;
            Ok(json(
                StatusCode::OK,
                HeaderMap::new(),
                &WebAuthnOptionsSchema {
                    challenge_id,
                    options,
                },
            ))
        })
    })
}

fn authenticate_complete<U: AuthUserModel>(state: &Arc<RouterState<U>>) -> impl AuthHandler {
    handler(state, |state: Arc<RouterState<U>>, request: Request| {
        Box::pin(async move {
            let (_, value): (Parts, Value) = body(request).await?;
            let payload: WebAuthnAuthenticateCompleteSchema = parse(&value)?;
            let mut session: AuthSession = AuthSession::new(state.db.clone());
            let user: U::Model = passkeys(&state)?
                .authenticate_complete(&mut session, &payload.challenge_id, &payload.credential)
                .await?;
            let (access, refresh): (String, String) = service(&state)
                .issue_token_pair(&mut session, &user, None, Some(&amr(&[AMR_HARDWARE_KEY])))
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

fn list_credentials<U: AuthUserModel>(state: &Arc<RouterState<U>>) -> impl AuthHandler {
    handler(state, |state: Arc<RouterState<U>>, request: Request| {
        Box::pin(async move {
            let (parts, _) = request.into_parts();
            let user: U::Model = state.current_user.authenticate(&parts).await?;
            let mut session: AuthSession = AuthSession::new(state.db.clone());
            let records: Vec<CredentialModel> = passkeys(&state)?
                .list_credentials(&mut session, &user)
                .await?;
            let listed: Vec<WebAuthnCredentialSchema> = records
                .into_iter()
                .map(WebAuthnCredentialSchema::from)
                .collect();
            Ok(json(StatusCode::OK, HeaderMap::new(), &listed))
        })
    })
}

fn delete_credential<U: AuthUserModel>(state: &Arc<RouterState<U>>) -> impl AuthHandler {
    handler(state, |state: Arc<RouterState<U>>, request: Request| {
        Box::pin(async move {
            let (_, user, value): (Parts, U::Model, Value) = authenticated(&state, request).await?;
            let payload: WebAuthnDeleteSchema = parse(&value)?;
            let credential_id: Vec<u8> = websafe_decode(&payload.credential_id).map_err(|_| {
                AppError::from(ValidationException {
                    message: Some("credential_id is not valid base64url".to_owned()),
                    ..ValidationException::default()
                })
            })?;
            let mut session: AuthSession = AuthSession::new(state.db.clone());
            passkeys(&state)?
                .delete_credential(&mut session, &user, &credential_id)
                .await?;
            session.commit().await?;
            Ok(StatusCode::NO_CONTENT.into_response())
        })
    })
}
