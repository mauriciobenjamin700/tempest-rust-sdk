//! The social-login routes of [`make_auth_router`](super::make_auth_router):
//! `GET /oauth/{provider}/login`, `GET /oauth/{provider}/callback`,
//! `POST /oauth/{provider}/token`, `GET /oauth/accounts` and
//! `POST /oauth/accounts/unlink`, mounted with `AUTH_OAUTH_ENABLED`.
//!
//! The browser flow keeps its CSRF `state` in a cookie scoped to the router
//! prefix (`<provider>:<state>`); the callback compares it in constant time
//! and clears it on success.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Router;
use axum::extract::{FromRequestParts, Path, Request};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde_json::Value;
use uuid::Uuid;

use super::RouterState;
use super::handlers::{
    AuthHandler, Reply, amr, authenticated, body, handler, json, login_step, parse, service,
};
use crate::api::locale::query_value;
use crate::api::oauth::{
    OAUTH_STATE_BYTES, OAuthClient, OAuthTokens, OAuthUser, generate_oauth_state,
};
use crate::api::{ClearCookieOptions, CookieError, SameSite, SetCookieOptions};
use crate::auth::locale::{LOCALE_QUERY_PARAM, resolve_locale};
use crate::auth::schemas::{
    LoginResponseSchema, OAuthAccountSchema, OAuthTokenLoginSchema, OAuthUnlinkSchema,
};
use crate::auth::service::{AuthSession, AuthUserModel, OAuthLoginOptions, UserAuthService};
use crate::auth::token_delivery::apply_auth_cookies;
use crate::auth::token_types::AMR_EXTERNAL;
use crate::exceptions::{
    AppError, OAuthAudienceUnverifiableException, OAuthCodeMissingException,
    OAuthProviderDeniedException, OAuthProviderNotConfiguredException, OAuthStateMismatchException,
};
use crate::python::{compare_digest, request_cookie};
use crate::settings::{AuthLocale, AuthSettings};

/// The registered providers and the state cookie: what the routes add to
/// the router state.
pub(super) struct OAuthState {
    pub(super) clients: BTreeMap<String, Arc<dyn OAuthClient>>,
    pub(super) cookie_name: String,
    pub(super) cookie_ttl: i64,
    pub(super) cookie_path: String,
}

/// The social-login state of the router, or `None` without
/// `AUTH_OAUTH_ENABLED`.
///
/// Refuses a misconfiguration at build time, as Python's `RuntimeError`s
/// do: no client, a service without `oauth_accounts`, a user table without
/// `name`.
pub(super) fn state<U: AuthUserModel>(
    settings: &AuthSettings,
    service: &UserAuthService<U>,
    clients: BTreeMap<String, Arc<dyn OAuthClient>>,
    prefix: &str,
) -> Option<OAuthState> {
    if !settings.auth_oauth_enabled {
        return None;
    }
    assert!(
        !clients.is_empty(),
        "AUTH_OAUTH_ENABLED=True requires at least one configured client passed to \
         make_auth_router(AuthRouterOptions {{ oauth_clients, .. }}), keyed by the provider \
         name the URLs will use."
    );
    assert!(
        service.oauth_accounts_enabled(),
        "AUTH_OAUTH_ENABLED=True requires UserAuthServiceOptions {{ oauth_accounts: true }} \
         and the user_oauth_accounts table."
    );
    assert!(
        UserAuthService::<U>::has_user_column("name"),
        "AUTH_OAUTH_ENABLED=True requires a user model carrying a 'name' column: the callback \
         creates accounts and must store the display name the provider reports."
    );
    Some(OAuthState {
        clients,
        cookie_name: settings.auth_oauth_state_cookie_name.clone(),
        cookie_ttl: settings.auth_oauth_state_ttl_seconds,
        cookie_path: prefix.to_owned(),
    })
}

/// Add the five routes under `prefix`.
pub(super) fn mount<U: AuthUserModel>(
    router: Router,
    prefix: &str,
    state: &Arc<RouterState<U>>,
) -> Router {
    router
        .route(
            &format!("{prefix}/oauth/{{provider}}/login"),
            get(login(state)),
        )
        .route(
            &format!("{prefix}/oauth/{{provider}}/callback"),
            get(callback(state)),
        )
        .route(
            &format!("{prefix}/oauth/{{provider}}/token"),
            post(token(state)),
        )
        .route(
            &format!("{prefix}/oauth/accounts"),
            get(list_accounts(state)),
        )
        .route(
            &format!("{prefix}/oauth/accounts/unlink"),
            post(unlink_account(state)),
        )
}

fn oauth<U: AuthUserModel>(state: &RouterState<U>) -> &OAuthState {
    state
        .oauth
        .as_ref()
        .expect("the OAuth routes are mounted only with their state")
}

fn cookie_failure(error: &CookieError) -> AppError {
    tracing::error!(error = %error, "OAuth state cookie");
    AppError::default()
}

async fn provider_of(parts: &mut Parts) -> Result<String, Reply> {
    let Path(provider): Path<String> = Path::<String>::from_request_parts(parts, &())
        .await
        .map_err(|rejection| Reply(rejection.into_response()))?;
    Ok(provider)
}

/// Python's `_client_for`: the registered client, or a `404` that names
/// the known keys.
fn client_for<U: AuthUserModel>(
    state: &RouterState<U>,
    provider: &str,
) -> Result<Arc<dyn OAuthClient>, AppError> {
    let clients: &BTreeMap<String, Arc<dyn OAuthClient>> = &oauth(state).clients;
    clients.get(provider).cloned().ok_or_else(|| {
        OAuthProviderNotConfiguredException {
            provider: provider.to_owned(),
            known: clients.keys().cloned().collect(),
        }
        .into()
    })
}

/// Python's `_page_locale(request)`: `?lang=`, then `Accept-Language`,
/// then `AUTH_DEFAULT_LOCALE`.
fn page_locale<U: AuthUserModel>(state: &RouterState<U>, parts: &Parts) -> AuthLocale {
    resolve_locale(
        None,
        query_value(&parts.uri, LOCALE_QUERY_PARAM).as_deref(),
        parts
            .headers
            .get(header::ACCEPT_LANGUAGE)
            .and_then(|value| value.to_str().ok()),
        service(state).auth_settings().auth_default_locale,
    )
}

/// Resolve the identity, then answer like `POST /auth/login`: the MFA
/// challenge, or the pair as the delivery mode wants it.
async fn sign_in<U: AuthUserModel>(
    state: &RouterState<U>,
    profile: &OAuthUser,
    locale: AuthLocale,
    mut headers: HeaderMap,
) -> Result<Response, AppError> {
    let mut session: AuthSession = AuthSession::new(state.db.clone());
    let user: U::Model = service(state)
        .authenticate_oauth(&mut session, profile, locale, OAuthLoginOptions::default())
        .await?;
    let step: LoginResponseSchema =
        login_step(state, &mut session, &user, &amr(&[AMR_EXTERNAL])).await?;
    if step.mfa_required {
        return Ok(json(StatusCode::OK, headers, &step));
    }
    let access: &str = step.access_token.as_deref().unwrap_or_default();
    if state.cookie_enabled {
        apply_auth_cookies(
            &mut headers,
            access,
            step.refresh_token.as_deref(),
            &state.cookies,
        )?;
    }
    if !state.mount_bearer {
        let id: Uuid = step.user_id;
        return Ok(json(
            StatusCode::OK,
            headers,
            &LoginResponseSchema::user_only(id),
        ));
    }
    Ok(json(StatusCode::OK, headers, &step))
}

fn login<U: AuthUserModel>(state: &Arc<RouterState<U>>) -> impl AuthHandler {
    handler(state, |state: Arc<RouterState<U>>, request: Request| {
        Box::pin(async move {
            let (mut parts, _) = request.into_parts();
            let provider: String = provider_of(&mut parts).await?;
            let client: Arc<dyn OAuthClient> = client_for(&state, &provider)?;
            let settings: &OAuthState = oauth(&state);
            let drawn: String = generate_oauth_state(OAUTH_STATE_BYTES).map_err(|error| {
                tracing::error!(error = %error, "OAuth state");
                AppError::default()
            })?;
            let location: String = client.build_authorize_url(&drawn, &[]);
            let mut headers: HeaderMap = HeaderMap::new();
            headers.insert(
                header::LOCATION,
                HeaderValue::try_from(location).map_err(|_| AppError::default())?,
            );
            crate::api::set_cookie(
                &mut headers,
                &settings.cookie_name,
                &format!("{provider}:{drawn}"),
                &SetCookieOptions {
                    max_age: Some(settings.cookie_ttl),
                    path: settings.cookie_path.clone(),
                    domain: state.cookies.domain.clone(),
                    http_only: true,
                    secure: state.cookies.secure,
                    samesite: SameSite::Lax,
                },
            )
            .map_err(|error| cookie_failure(&error))?;
            Ok((StatusCode::FOUND, headers).into_response())
        })
    })
}

fn callback<U: AuthUserModel>(state: &Arc<RouterState<U>>) -> impl AuthHandler {
    handler(state, |state: Arc<RouterState<U>>, request: Request| {
        Box::pin(async move {
            let (mut parts, _) = request.into_parts();
            let provider: String = provider_of(&mut parts).await?;
            let client: Arc<dyn OAuthClient> = client_for(&state, &provider)?;
            let settings: &OAuthState = oauth(&state);
            let query =
                |name: &str| query_value(&parts.uri, name).filter(|value| !value.is_empty());
            if let Some(error) = query("error") {
                return Err(
                    AppError::from(OAuthProviderDeniedException { provider, error }).into(),
                );
            }
            let expected: Option<String> =
                query("state").map(|state| format!("{provider}:{state}"));
            let presented: Option<String> = request_cookie(&parts.headers, &settings.cookie_name)
                .filter(|value| !value.is_empty());
            let matches: bool = match (&presented, &expected) {
                (Some(presented), Some(expected)) => {
                    compare_digest(presented.as_bytes(), expected.as_bytes())
                }
                _ => false,
            };
            if !matches {
                return Err(AppError::from(OAuthStateMismatchException { provider }).into());
            }
            let Some(code) = query("code") else {
                return Err(AppError::from(OAuthCodeMissingException { provider }).into());
            };
            let tokens: OAuthTokens = client.exchange_code(&code).await?;
            let profile: OAuthUser = client.fetch_user(&tokens).await?;
            let mut headers: HeaderMap = HeaderMap::new();
            crate::api::clear_cookie(
                &mut headers,
                &settings.cookie_name,
                &ClearCookieOptions {
                    path: settings.cookie_path.clone(),
                    domain: state.cookies.domain.clone(),
                    http_only: true,
                    secure: state.cookies.secure,
                    samesite: SameSite::Lax,
                },
            )
            .map_err(|error| cookie_failure(&error))?;
            Ok(sign_in(&state, &profile, page_locale(&state, &parts), headers).await?)
        })
    })
}

fn token<U: AuthUserModel>(state: &Arc<RouterState<U>>) -> impl AuthHandler {
    handler(state, |state: Arc<RouterState<U>>, request: Request| {
        Box::pin(async move {
            let (mut parts, value): (Parts, Value) = body(request).await?;
            let payload: OAuthTokenLoginSchema = parse(&value)?;
            let provider: String = provider_of(&mut parts).await?;
            let client: Arc<dyn OAuthClient> = client_for(&state, &provider)?;
            let Some(verifier) = client.audience_verifier() else {
                return Err(AppError::from(OAuthAudienceUnverifiableException {
                    provider,
                    reason: None,
                })
                .into());
            };
            let tokens: OAuthTokens =
                OAuthTokens::presented(&payload.access_token, &payload.token_type);
            verifier.verify_token_audience(&tokens).await?;
            let profile: OAuthUser = client.fetch_user(&tokens).await?;
            Ok(sign_in(
                &state,
                &profile,
                page_locale(&state, &parts),
                HeaderMap::new(),
            )
            .await?)
        })
    })
}

fn list_accounts<U: AuthUserModel>(state: &Arc<RouterState<U>>) -> impl AuthHandler {
    handler(state, |state: Arc<RouterState<U>>, request: Request| {
        Box::pin(async move {
            let (parts, _) = request.into_parts();
            let user: U::Model = state.current_user.authenticate(&parts).await?;
            let mut session: AuthSession = AuthSession::new(state.db.clone());
            let accounts: Vec<OAuthAccountSchema> = service(&state)
                .list_oauth_accounts(&mut session, &user)
                .await?
                .into_iter()
                .map(OAuthAccountSchema::from)
                .collect();
            Ok(json(StatusCode::OK, HeaderMap::new(), &accounts))
        })
    })
}

fn unlink_account<U: AuthUserModel>(state: &Arc<RouterState<U>>) -> impl AuthHandler {
    handler(state, |state: Arc<RouterState<U>>, request: Request| {
        Box::pin(async move {
            let (_, user, value): (Parts, U::Model, Value) = authenticated(&state, request).await?;
            let payload: OAuthUnlinkSchema = parse(&value)?;
            let mut session: AuthSession = AuthSession::new(state.db.clone());
            service(&state)
                .unlink_oauth_account(&mut session, &user, &payload.provider)
                .await?;
            session.commit().await?;
            Ok(StatusCode::NO_CONTENT.into_response())
        })
    })
}
