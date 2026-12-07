//! The bundled auth routes: the account half of Python's
//! `make_auth_router`.
//!
//! Mounted today: `POST /signup`, `POST /activate/{token}`,
//! `POST /activation/request`, `POST /login`, `POST /refresh`,
//! `POST /logout` (DB-backed refresh tokens only), `GET /me`, the cookie
//! routes of `AUTH_TOKEN_DELIVERY=cookie|both`, the password and e-mail
//! routes (`/password-reset/*`, `/password-change`, `/email-change/*`,
//! `/email-verify/*`, `/email-recovery/request` with
//! `AUTH_EMAIL_RECOVERY_ENABLED`) and, with `AUTH_MFA_ENABLED` and the
//! `mfa` feature, `POST /mfa/enroll`, `/mfa/confirm`, `/mfa/disable` and
//! `/mfa/verify`; with `AUTH_OAUTH_ENABLED` and the `http` feature, the
//! social-login routes under `/oauth`; with `AUTH_WEBAUTHN_ENABLED` and the
//! `webauthn` feature, the passkey routes under `/webauthn`; with
//! `AUTH_BACKEND_LINKS` and the `email` feature, the HTML link pages
//! (`GET /activate/{token}`, `GET`/`POST /password-reset/{token}`,
//! `GET /email-change/{token}`, `GET /email-verify/{token}`). The login,
//! signup and second-factor pages are another router,
//! [`make_auth_pages_router`](crate::auth::pages::make_auth_pages_router),
//! that merges with this one.

mod account;
#[cfg(feature = "email")]
mod backend_links;
mod handlers;
mod mfa;
#[cfg(feature = "http")]
mod oauth;
#[cfg(feature = "webauthn")]
mod webauthn;

pub use mfa::{MFA_THROTTLE_MAX_ATTEMPTS, MFA_THROTTLE_WINDOW_SECONDS};

#[cfg(feature = "http")]
use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::routing::{get, post};
use sea_orm::DatabaseConnection;
use serde_json::Value;

use super::login_flow::LoginThrottles;
use super::schemas::{SignupPayload, SignupSchema};
use super::service::{
    AuthSession, AuthUserModel, CurrentUserOptions, MfaSecondFactor, SecondFactor, UserAuthService,
};
use super::token_delivery::AuthCookieConfig;
use super::user::JwtUserAuth;
#[cfg(feature = "http")]
use crate::api::oauth::OAuthClient;
#[cfg(feature = "webauthn")]
use crate::auth::webauthn::{WebAuthnService, WebAuthnServiceOptions};
use crate::core::BoxFuture;
#[cfg(feature = "email")]
use crate::email::EmailTemplates;
use crate::exceptions::AppError;
use crate::schemas::input::parse_input;
use crate::schemas::{Loc, Schema, ValidateError};
use crate::settings::{AuthSettings, TokenDelivery};
use crate::throttle::{AttemptThrottle, AttemptThrottleOptions, InMemoryThrottleBackend};

pub use account::{
    EMAIL_CHANGE_CONFIRM_MESSAGE, EMAIL_CHANGE_REQUEST_MESSAGE, EMAIL_RECOVERY_REQUEST_MESSAGE,
    EMAIL_VERIFY_CONFIRM_MESSAGE, EMAIL_VERIFY_REQUEST_MESSAGE, PASSWORD_RESET_REQUEST_MESSAGE,
};

/// Wrong passwords one e-mail may submit per window: Python's
/// `LOGIN_THROTTLE_MAX_ATTEMPTS`.
pub const LOGIN_THROTTLE_MAX_ATTEMPTS: i64 = 5;

/// Length of the default login failure window, in seconds: Python's
/// `LOGIN_THROTTLE_WINDOW_SECONDS`.
pub const LOGIN_THROTTLE_WINDOW_SECONDS: u64 = 900;

/// Message of `POST /activation/request`, the same for every address.
pub const ACTIVATION_REQUEST_MESSAGE: &str =
    "If the email matches a pending account, a link was sent.";

/// Parses a signup body into the payload the service reads: the port of
/// Python's `signup_schema=`. Build one with [`signup_schema`].
pub type SignupParser =
    Arc<dyn Fn(&Value) -> Result<Box<dyn SignupPayload>, ValidateError> + Send + Sync>;

/// Runs after the insert and before the commit, so what it writes lands in
/// the same transaction: Python's `on_signup`.
pub type SignupHook<M> = Arc<
    dyn for<'a> Fn(
            &'a mut AuthSession,
            &'a M,
            &'a dyn SignupPayload,
        ) -> BoxFuture<'a, Result<(), AppError>>
        + Send
        + Sync,
>;

/// Decides whether a login-equivalent step stops at a second factor:
/// `Some(mfa_token)` for an enrolled account. Receives the `amr` step one
/// proved. The router's default asks the service
/// ([`UserAuthService::is_mfa_enrolled`], then
/// [`UserAuthService::issue_mfa_token`]), as Python's routes do.
pub type MfaChallenge<M> = Arc<dyn Fn(&M, &[String]) -> Option<String> + Send + Sync>;

/// The parser of a signup body shaped as `S`.
#[must_use]
pub fn signup_schema<S: Schema + SignupPayload>() -> SignupParser {
    Arc::new(|body: &Value| {
        parse_input::<S>(body, &[Loc::from("body")])
            .map(|payload: S| Box::new(payload) as Box<dyn SignupPayload>)
    })
}

/// The login throttle of [`AuthRouterOptions`]: Python's
/// `login_throttle: AttemptThrottle | Literal[False] | None`.
#[derive(Debug, Clone, Default)]
pub enum LoginThrottleOption {
    /// 5 failures per 15 minutes per e-mail, in memory.
    #[default]
    Default,
    /// No per-e-mail throttle.
    Disabled,
    /// This throttle.
    Custom(Arc<AttemptThrottle>),
}

/// The keyword arguments of Python's `make_auth_router` this router reads.
pub struct AuthRouterOptions<M> {
    /// The full path the routes live under. Default: `/auth`.
    pub prefix: String,
    /// Mount `POST /signup`. `None`: `AUTH_SIGNUP_ENABLED`.
    pub allow_signup: Option<bool>,
    /// The signup body. Default: [`SignupSchema`].
    pub signup_schema: SignupParser,
    /// Runs inside the signup transaction.
    pub on_signup: Option<SignupHook<M>>,
    /// Overrides `AUTH_TOKEN_DELIVERY`.
    pub token_delivery: Option<TokenDelivery>,
    /// Overrides the cookie configuration built from the settings.
    pub cookie_config: Option<AuthCookieConfig>,
    /// Refuse a token without `typ` on the authenticated routes.
    pub token_strict: bool,
    /// Legacy boolean claims accepted in place of `typ`.
    pub token_legacy_claims: Vec<String>,
    /// The per-e-mail login throttle.
    pub login_throttle: LoginThrottleOption,
    /// The per-IP login throttle.
    pub login_ip_throttle: Option<Arc<AttemptThrottle>>,
    /// The per-IP signup throttle.
    pub signup_throttle: Option<Arc<AttemptThrottle>>,
    /// Header holding the client IP behind a trusted proxy.
    pub trusted_ip_header: Option<String>,
    /// The second-factor gate. `None`: the service's own.
    pub mfa_challenge: Option<MfaChallenge<M>>,
    /// Failure budget of the second factor per account (`mfa:<user_id>`),
    /// shared by `/mfa/verify`, `/mfa/disable` and the default
    /// `second_factor`. `None`: 5 failures per 15 minutes, in memory.
    pub mfa_throttle: Option<Arc<AttemptThrottle>>,
    /// The second factor `POST /password-change` (with `code`) and
    /// `POST /email-recovery/request` check. `None`: the service's own
    /// ([`MfaSecondFactor`]: TOTP or recovery code under `mfa_throttle`);
    /// without the `mfa` feature no account is enrolled.
    pub second_factor: Option<Arc<dyn SecondFactor<M>>>,
    /// The social-login providers, keyed by the `{provider}` of the URLs
    /// (`google` serves `/auth/oauth/google/login`): Python's
    /// `oauth_clients`. Required, with a service built with
    /// `oauth_accounts`, when `AUTH_OAUTH_ENABLED`.
    #[cfg(feature = "http")]
    pub oauth_clients: BTreeMap<String, Arc<dyn OAuthClient>>,
    /// The passkey flow: Python's `webauthn=`. The router builds the
    /// [`WebAuthnService`] over its own service, which also points
    /// [`revoke_user_passkeys`](UserAuthService::revoke_user_passkeys) at
    /// the credential table. Required when `AUTH_WEBAUTHN_ENABLED`.
    #[cfg(feature = "webauthn")]
    pub webauthn: Option<WebAuthnServiceOptions>,
    /// Project folder overriding the bundled templates of the
    /// `AUTH_BACKEND_LINKS` pages, by file name (per-locale subfolder
    /// first): Python's `template_dir`.
    pub template_dir: Option<PathBuf>,
}

impl<M> Default for AuthRouterOptions<M> {
    fn default() -> Self {
        Self {
            prefix: "/auth".to_owned(),
            allow_signup: None,
            signup_schema: signup_schema::<SignupSchema>(),
            on_signup: None,
            token_delivery: None,
            cookie_config: None,
            token_strict: false,
            token_legacy_claims: Vec::new(),
            login_throttle: LoginThrottleOption::Default,
            login_ip_throttle: None,
            signup_throttle: None,
            trusted_ip_header: None,
            mfa_challenge: None,
            mfa_throttle: None,
            second_factor: None,
            #[cfg(feature = "http")]
            oauth_clients: BTreeMap::new(),
            #[cfg(feature = "webauthn")]
            webauthn: None,
            template_dir: None,
        }
    }
}

impl<M> fmt::Debug for AuthRouterOptions<M> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AuthRouterOptions")
            .field("prefix", &self.prefix)
            .field("allow_signup", &self.allow_signup)
            .field("token_delivery", &self.token_delivery)
            .finish_non_exhaustive()
    }
}

/// What every handler shares.
struct RouterState<U: AuthUserModel> {
    service: UserAuthService<U>,
    db: DatabaseConnection,
    signup_schema: SignupParser,
    on_signup: Option<SignupHook<U::Model>>,
    cookies: AuthCookieConfig,
    throttles: LoginThrottles,
    signup_throttle: Option<Arc<AttemptThrottle>>,
    trusted_ip_header: Option<String>,
    mfa_challenge: Option<MfaChallenge<U::Model>>,
    #[cfg_attr(
        not(feature = "mfa"),
        expect(dead_code, reason = "only the TOTP routes of the mfa feature spend it")
    )]
    mfa_throttle: Option<Arc<AttemptThrottle>>,
    second_factor: Option<Arc<dyn SecondFactor<U::Model>>>,
    cookie_enabled: bool,
    #[cfg(feature = "http")]
    mount_bearer: bool,
    current_user: JwtUserAuth<U::Model>,
    #[cfg(feature = "http")]
    oauth: Option<oauth::OAuthState>,
    #[cfg(feature = "webauthn")]
    webauthn: Option<WebAuthnService<U>>,
    #[cfg(feature = "email")]
    prefix: String,
    #[cfg(feature = "email")]
    templates: EmailTemplates,
}

/// The cookie configuration Python builds from the settings.
fn default_cookies<U: AuthUserModel>(
    service: &UserAuthService<U>,
    cookie_base: &str,
) -> AuthCookieConfig {
    let settings = service.auth_settings();
    AuthCookieConfig {
        access_name: settings.auth_access_cookie_name.clone(),
        refresh_name: settings.auth_refresh_cookie_name.clone(),
        access_max_age: service.jwt_settings().jwt_access_ttl_seconds,
        refresh_max_age: service.jwt_settings().jwt_refresh_ttl_seconds,
        refresh_path: if cookie_base.is_empty() {
            "/".to_owned()
        } else {
            cookie_base.to_owned()
        },
        secure: settings.auth_cookie_secure,
        samesite: settings.auth_cookie_samesite.into(),
        domain: settings.auth_cookie_domain.clone(),
        http_only: true,
    }
}

/// The per-e-mail login throttle an option resolves to.
fn login_throttle(option: LoginThrottleOption) -> Option<Arc<AttemptThrottle>> {
    match option {
        LoginThrottleOption::Disabled => None,
        LoginThrottleOption::Custom(throttle) => Some(throttle),
        LoginThrottleOption::Default => AttemptThrottle::new(
            Arc::new(InMemoryThrottleBackend::new()),
            LOGIN_THROTTLE_MAX_ATTEMPTS,
            LOGIN_THROTTLE_WINDOW_SECONDS,
            AttemptThrottleOptions::default(),
        )
        .ok()
        .map(Arc::new),
    }
}

/// Build the auth router over `service`, opening each request's
/// [`AuthSession`] on `db`: Python's `make_auth_router`.
///
/// The routes carry the full `prefix`, so the result merges into the app
/// as is.
///
/// ```no_run
/// # #[cfg(all(feature = "auth", feature = "api", feature = "sqlite", feature = "settings"))]
/// # fn build<U: tempest_rust_sdk::auth::service::AuthUserModel>(
/// #     service: tempest_rust_sdk::auth::service::UserAuthService<U>,
/// #     db: sea_orm::DatabaseConnection,
/// # ) -> axum::Router {
/// use tempest_rust_sdk::auth::router::{AuthRouterOptions, make_auth_router};
///
/// axum::Router::new().merge(make_auth_router(service, db, AuthRouterOptions::default()))
/// # }
/// ```
///
/// # Panics
///
/// With `AUTH_OAUTH_ENABLED`, when no `oauth_clients` are given, the
/// service was built without `oauth_accounts`, the user table has no
/// `name` column, or the `http` feature is off: Python's `RuntimeError`
/// at router construction. With `AUTH_WEBAUTHN_ENABLED`, when no
/// `webauthn` is given or the `webauthn` feature is off; and whenever
/// `webauthn` is given with an empty `AUTH_WEBAUTHN_RP_ID` (Python's
/// `ValueError` from `WebAuthnService`). With `AUTH_BACKEND_LINKS` and the
/// `email` feature off (Python's `RuntimeError` when Jinja2 is missing).
pub fn make_auth_router<U: AuthUserModel>(
    service: UserAuthService<U>,
    db: DatabaseConnection,
    options: AuthRouterOptions<U::Model>,
) -> Router {
    let settings = service.auth_settings().clone();
    let delivery: TokenDelivery = options
        .token_delivery
        .unwrap_or(settings.auth_token_delivery);
    let mount_bearer: bool = matches!(delivery, TokenDelivery::Bearer | TokenDelivery::Both);
    let cookie_enabled: bool = matches!(delivery, TokenDelivery::Cookie | TokenDelivery::Both);
    let cookie_suffix: &str = if delivery == TokenDelivery::Both {
        "/cookie"
    } else {
        ""
    };
    let prefix: String = options.prefix;
    let cookie_base: String = format!("{prefix}{cookie_suffix}");
    let cookies: AuthCookieConfig = options
        .cookie_config
        .unwrap_or_else(|| default_cookies(&service, &cookie_base));
    let per_email: Option<Arc<AttemptThrottle>> = login_throttle(options.login_throttle);
    let current_user: JwtUserAuth<U::Model> = service.current_user_auth(CurrentUserOptions {
        cookie_name: cookie_enabled.then(|| cookies.access_name.clone()),
        strict: options.token_strict,
        legacy_claims: options.token_legacy_claims,
        ..CurrentUserOptions::default()
    });
    let signup_enabled: bool = options.allow_signup.unwrap_or(settings.auth_signup_enabled);
    let refresh_tokens: bool = service.refresh_tokens_enabled();
    let mfa_challenge: MfaChallenge<U::Model> = options
        .mfa_challenge
        .unwrap_or_else(|| mfa::service_challenge(&service));
    let mfa_throttle: Option<Arc<AttemptThrottle>> = mfa::mfa_throttle(options.mfa_throttle);
    let second_factor: Arc<dyn SecondFactor<U::Model>> = options
        .second_factor
        .unwrap_or_else(|| Arc::new(MfaSecondFactor::new(service.clone(), mfa_throttle.clone())));
    #[cfg(feature = "http")]
    let oauth_state: Option<oauth::OAuthState> =
        oauth::state(&settings, &service, options.oauth_clients, &prefix);
    #[cfg(feature = "webauthn")]
    let passkeys: Option<WebAuthnService<U>> =
        webauthn::state(&settings, &service, options.webauthn);
    require_features(&settings);
    let state: Arc<RouterState<U>> = Arc::new(RouterState {
        service,
        db,
        signup_schema: options.signup_schema,
        on_signup: options.on_signup,
        cookies,
        throttles: LoginThrottles {
            per_email,
            per_ip: options.login_ip_throttle,
        },
        signup_throttle: options.signup_throttle,
        trusted_ip_header: options.trusted_ip_header,
        mfa_challenge: Some(mfa_challenge),
        mfa_throttle,
        second_factor: Some(second_factor),
        cookie_enabled,
        #[cfg(feature = "http")]
        mount_bearer,
        current_user,
        #[cfg(feature = "http")]
        oauth: oauth_state,
        #[cfg(feature = "webauthn")]
        webauthn: passkeys,
        #[cfg(feature = "email")]
        prefix: prefix.clone(),
        #[cfg(feature = "email")]
        templates: EmailTemplates::new(options.template_dir.as_deref()),
    });
    let mut router: Router = Router::new();
    if signup_enabled {
        router = router.route(&format!("{prefix}/signup"), post(handlers::signup(&state)));
    }
    router = router
        .route(
            &format!("{prefix}/activate/{{token}}"),
            post(handlers::activate(&state)),
        )
        .route(
            &format!("{prefix}/activation/request"),
            post(handlers::activation_request(&state)),
        )
        .route(&format!("{prefix}/me"), get(handlers::me(&state)));
    router = account::mount(router, &state, &prefix);
    #[cfg(feature = "email")]
    if settings.auth_backend_links {
        router = backend_links::mount(router, &state, &prefix);
    }
    if mount_bearer {
        router = mount_bearer_routes(router, &state, &prefix, refresh_tokens);
    }
    if cookie_enabled {
        router = mount_cookie_routes(router, &state, &cookie_base);
    }
    mount_flow_routes(router, &state, &prefix, &settings)
}

/// Refuse a flow switched on whose feature is off: Python's
/// `RuntimeError` at router construction, where the import would fail.
fn require_features(settings: &AuthSettings) {
    #[cfg(not(feature = "http"))]
    assert!(
        !settings.auth_oauth_enabled,
        "AUTH_OAUTH_ENABLED=True requires the `http` feature: the provider clients live in \
         tempest_rust_sdk::api::oauth."
    );
    #[cfg(not(feature = "email"))]
    assert!(
        !settings.auth_backend_links,
        "AUTH_BACKEND_LINKS=True renders HTML pages with the bundled templates, which need the \
         `email` feature."
    );
    #[cfg(not(feature = "webauthn"))]
    assert!(
        !settings.auth_webauthn_enabled,
        "AUTH_WEBAUTHN_ENABLED=True requires the `webauthn` feature: the ceremonies live in \
         tempest_rust_sdk::auth::webauthn."
    );
    let _ = settings;
}

/// The MFA, social-login and passkey routes, each when switched on.
fn mount_flow_routes<U: AuthUserModel>(
    router: Router,
    state: &Arc<RouterState<U>>,
    prefix: &str,
    settings: &AuthSettings,
) -> Router {
    #[cfg_attr(
        not(any(feature = "mfa", feature = "http", feature = "webauthn")),
        expect(unused_mut, reason = "no optional flow is compiled in to mount")
    )]
    let mut router: Router = router;
    #[cfg(feature = "mfa")]
    if settings.auth_mfa_enabled {
        router = mfa::mount(router, prefix, state);
    }
    #[cfg(feature = "http")]
    if state.oauth.is_some() {
        router = oauth::mount(router, prefix, state);
    }
    #[cfg(feature = "webauthn")]
    if settings.auth_webauthn_enabled {
        router = webauthn::mount(router, prefix, state);
    }
    let _ = (state, prefix, settings);
    router
}

/// The cookie-delivery login, refresh and logout under `cookie_base`.
fn mount_cookie_routes<U: AuthUserModel>(
    router: Router,
    state: &Arc<RouterState<U>>,
    cookie_base: &str,
) -> Router {
    router
        .route(
            &format!("{cookie_base}/login"),
            post(handlers::login_cookie(state)),
        )
        .route(
            &format!("{cookie_base}/refresh"),
            post(handlers::refresh_cookie(state)),
        )
        .route(
            &format!("{cookie_base}/logout"),
            post(handlers::logout_cookie(state)),
        )
}

/// The bearer login and refresh under `prefix`, and the logout when refresh
/// tokens are stored (it has nothing to revoke otherwise).
fn mount_bearer_routes<U: AuthUserModel>(
    router: Router,
    state: &Arc<RouterState<U>>,
    prefix: &str,
    refresh_tokens: bool,
) -> Router {
    let router: Router = router
        .route(&format!("{prefix}/login"), post(handlers::login(state)))
        .route(&format!("{prefix}/refresh"), post(handlers::refresh(state)));
    if refresh_tokens {
        return router.route(&format!("{prefix}/logout"), post(handlers::logout(state)));
    }
    router
}
