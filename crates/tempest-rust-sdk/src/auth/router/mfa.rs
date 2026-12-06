//! The MFA routes of [`make_auth_router`](super::make_auth_router):
//! `POST /mfa/enroll`, `/mfa/confirm`, `/mfa/disable` and `/mfa/verify`,
//! mounted when `AUTH_MFA_ENABLED` (and the `mfa` feature) is on, plus the
//! default login challenge and the per-account throttle.

use std::sync::Arc;

use super::MfaChallenge;
use crate::auth::service::{AuthUserModel, UserAuthService};
use crate::throttle::{AttemptThrottle, AttemptThrottleOptions, InMemoryThrottleBackend};

/// Wrong codes one account may submit per window: Python's
/// `MFA_THROTTLE_MAX_ATTEMPTS`.
pub const MFA_THROTTLE_MAX_ATTEMPTS: i64 = 5;

/// Length of the default MFA failure window, in seconds: Python's
/// `MFA_THROTTLE_WINDOW_SECONDS`.
pub const MFA_THROTTLE_WINDOW_SECONDS: u64 = 900;

/// The MFA throttle an option resolves to: the given one, or 5 failures
/// per 15 minutes per account, in memory.
pub(super) fn mfa_throttle(option: Option<Arc<AttemptThrottle>>) -> Option<Arc<AttemptThrottle>> {
    option.or_else(|| {
        AttemptThrottle::new(
            Arc::new(InMemoryThrottleBackend::new()),
            MFA_THROTTLE_MAX_ATTEMPTS,
            MFA_THROTTLE_WINDOW_SECONDS,
            AttemptThrottleOptions::default(),
        )
        .ok()
        .map(Arc::new)
    })
}

/// The challenge of the bundled flow: an enrolled account
/// ([`UserAuthService::is_mfa_enrolled`]) gets an `mfa_token` stamped with
/// what step one proved.
pub(super) fn service_challenge<U: AuthUserModel>(
    service: &UserAuthService<U>,
) -> MfaChallenge<U::Model> {
    let service: UserAuthService<U> = service.clone();
    Arc::new(move |user: &U::Model, amr: &[String]| {
        service
            .is_mfa_enrolled(user)
            .then(|| service.issue_mfa_token(user, Some(amr)))
    })
}

#[cfg(feature = "mfa")]
pub(super) use routes::mount;

#[cfg(feature = "mfa")]
mod routes {
    use std::sync::Arc;

    use axum::Router;
    use axum::body::Bytes;
    use axum::extract::{FromRequest, Request};
    use axum::http::request::Parts;
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::{IntoResponse, Response};
    use axum::routing::post;
    use serde_json::Value;

    use super::super::RouterState;
    use super::super::handlers::{AuthHandler, Reply, amr, body, handler, json, parse, service};
    use crate::api::extract::{body_value, reject};
    use crate::auth::schemas::{
        LoginResponseSchema, MfaConfirmSchema, MfaDisableSchema, MfaEnrollResponseSchema,
        MfaVerifySchema,
    };
    use crate::auth::service::{
        AuthSession, AuthUserModel, MfaConfirmOptions, MfaVerifyOptions, user_id,
    };
    use crate::auth::token_delivery::apply_auth_cookies;
    use crate::auth::token_types::MFA_AMR;

    /// Add the four routes under `prefix`.
    pub(in crate::auth::router) fn mount<U: AuthUserModel>(
        router: Router,
        prefix: &str,
        state: &Arc<RouterState<U>>,
    ) -> Router {
        router
            .route(&format!("{prefix}/mfa/enroll"), post(enroll(state)))
            .route(&format!("{prefix}/mfa/confirm"), post(confirm(state)))
            .route(&format!("{prefix}/mfa/disable"), post(disable(state)))
            .route(&format!("{prefix}/mfa/verify"), post(verify(state)))
    }

    /// The body of an authenticated route, read as FastAPI does: malformed
    /// JSON answers `422` before the token is looked at, a missing body
    /// only after it.
    async fn authenticated<U: AuthUserModel>(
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

    /// Whether the caller sent `Authorization: Bearer ...`, Python's
    /// `headers.get("authorization", "").lower().startswith("bearer ")`.
    fn bearer_caller(parts: &Parts) -> bool {
        parts.headers.get("authorization").is_some_and(|value| {
            value
                .as_bytes()
                .get(..7)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"bearer "))
        })
    }

    fn enroll<U: AuthUserModel>(state: &Arc<RouterState<U>>) -> impl AuthHandler {
        handler(state, |state: Arc<RouterState<U>>, request: Request| {
            Box::pin(async move {
                let (parts, _) = request.into_parts();
                let user: U::Model = state.current_user.authenticate(&parts).await?;
                let mut session: AuthSession = AuthSession::new(state.db.clone());
                let (secret, provisioning_uri, recovery_codes): (String, String, Vec<String>) =
                    service(&state).mfa_enroll(&mut session, &user).await?;
                session.commit().await?;
                Ok(json(
                    StatusCode::OK,
                    HeaderMap::new(),
                    &MfaEnrollResponseSchema {
                        secret,
                        provisioning_uri,
                        provisioning_qr: None,
                        recovery_codes,
                    },
                ))
            })
        })
    }

    fn confirm<U: AuthUserModel>(state: &Arc<RouterState<U>>) -> impl AuthHandler {
        handler(state, |state: Arc<RouterState<U>>, request: Request| {
            Box::pin(async move {
                let (parts, user, value): (Parts, U::Model, Value) =
                    authenticated(&state, request).await?;
                let payload: MfaConfirmSchema = parse(&value)?;
                let mut session: AuthSession = AuthSession::new(state.db.clone());
                service(&state)
                    .mfa_confirm(
                        &mut session,
                        &user,
                        &payload.code,
                        MfaConfirmOptions::default(),
                    )
                    .await?;
                let (access, refresh): (String, String) = service(&state)
                    .issue_token_pair(&mut session, &user, None, Some(&amr(MFA_AMR)))
                    .await?;
                session.commit().await?;
                let id = user_id::<U>(&user);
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

    fn disable<U: AuthUserModel>(state: &Arc<RouterState<U>>) -> impl AuthHandler {
        handler(state, |state: Arc<RouterState<U>>, request: Request| {
            Box::pin(async move {
                let (_, user, value): (Parts, U::Model, Value) =
                    authenticated(&state, request).await?;
                let payload: MfaDisableSchema = parse(&value)?;
                let mut session: AuthSession = AuthSession::new(state.db.clone());
                service(&state)
                    .mfa_disable(
                        &mut session,
                        &user,
                        &payload.password,
                        &payload.code,
                        MfaVerifyOptions {
                            throttle: state.mfa_throttle.clone(),
                        },
                    )
                    .await?;
                session.commit().await?;
                Ok(StatusCode::NO_CONTENT.into_response())
            })
        })
    }

    fn verify<U: AuthUserModel>(state: &Arc<RouterState<U>>) -> impl AuthHandler {
        handler(state, |state: Arc<RouterState<U>>, request: Request| {
            Box::pin(async move {
                let (_, value): (Parts, Value) = body(request).await?;
                let payload: MfaVerifySchema = parse(&value)?;
                let mut session: AuthSession = AuthSession::new(state.db.clone());
                let user: U::Model = service(&state)
                    .mfa_verify(
                        &mut session,
                        &payload.mfa_token,
                        &payload.code,
                        MfaVerifyOptions {
                            throttle: state.mfa_throttle.clone(),
                        },
                    )
                    .await?;
                let methods: Vec<String> = service(&state).second_factor_amr(&payload.mfa_token);
                let (access, refresh): (String, String) = service(&state)
                    .issue_token_pair(&mut session, &user, None, Some(&methods))
                    .await?;
                session.commit().await?;
                let response: Response = json(
                    StatusCode::OK,
                    HeaderMap::new(),
                    &LoginResponseSchema::pair(user_id::<U>(&user), access, refresh),
                );
                Ok(response)
            })
        })
    }
}
