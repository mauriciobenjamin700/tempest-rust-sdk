//! Server-side login, signup and activation pages over a cookie session:
//! the port of `tempest_fastapi_sdk.auth.pages`.
//!
//! [`make_auth_router`](crate::auth::router::make_auth_router) speaks JSON
//! to a separate frontend. A service that serves its own HTML needs the
//! same flows as pages: the browser gets a form, posts it without
//! JavaScript, and the session is a cookie. [`make_auth_pages_router`]
//! mounts them over the same [`UserAuthService`] and an opaque, revocable
//! [`SessionAuth`] session.
//!
//! Every rule the JSON routes enforce holds here too, because both call
//! the same code: the login budget ([`throttled_login`]), the generic
//! refusal for a wrong password, the second-factor anti-replay and budget
//! of [`UserAuthService::mfa_verify`], the signup kill-switch and the
//! resend answer that does not tell accounts apart. What the pages add is
//! what HTML needs: a CSRF field on every form ([`FormCsrf`], login
//! included), a `next` that can only point back into the site, and the MFA
//! step held in an `HttpOnly` cookie rather than the URL.
//!
//! [`throttled_login`]: crate::auth::login_flow::throttled_login
//! [`FormCsrf`]: crate::auth::form_csrf::FormCsrf

mod handlers;

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::routing::{get, post};
use sea_orm::DatabaseConnection;
use serde_json::{Value, json};
use uuid::Uuid;

use super::form_csrf::{FormCsrf, FormCsrfOptions, FormCsrfTokenFactory};
use super::login_flow::LoginThrottles;
use super::router::{
    LOGIN_THROTTLE_MAX_ATTEMPTS, LOGIN_THROTTLE_WINDOW_SECONDS, MFA_THROTTLE_MAX_ATTEMPTS,
    MFA_THROTTLE_WINDOW_SECONDS, SignupHook, SignupParser, signup_schema,
};
use super::schemas::SignupSchema;
use super::service::{AuthUserModel, SessionRevoker, UserAuthService};
use crate::email::EmailTemplates;
use crate::exceptions::AppError;
use crate::sessions::SessionAuth;
use crate::throttle::{AttemptThrottle, AttemptThrottleOptions, InMemoryThrottleBackend};

/// Cookie holding the pending second-factor token between the two steps.
///
/// `HttpOnly` and scoped to `{AUTH_PAGES_PREFIX}/login`, the one path that
/// reads it (`/login/mfa`): the token is a short-lived JWT proving the
/// password step, so it never goes in a URL nor along with every request.
pub const AUTH_PAGES_MFA_COOKIE: &str = "tempest_auth_mfa";

/// Resend requests one client IP may make per window on the pages.
pub const ACTIVATION_THROTTLE_MAX_ATTEMPTS: i64 = 5;

/// Length, in seconds, of the resend window.
pub const ACTIVATION_THROTTLE_WINDOW_SECONDS: u64 = 900;

/// Signups one client IP may submit per window on the pages.
pub const SIGNUP_THROTTLE_MAX_ATTEMPTS: i64 = 10;

/// Length, in seconds, of the signup window.
pub const SIGNUP_THROTTLE_WINDOW_SECONDS: u64 = 3600;

/// Status of a signup form with invalid fields.
pub const UNPROCESSABLE_STATUS: u16 = 422;

/// One input of the signup form: what Python's `_signup_form_fields` reads
/// off the schema's `model_fields`.
///
/// Rust has no field introspection, so a project whose signup schema adds
/// fields lists them in [`AuthPagesOptions::signup_fields`] (D11).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignupFormField {
    /// The field name, also the form input name.
    pub name: String,
    /// The label; `None` labels `email`, `password` and `name` from the
    /// page catalog and any other field by its name, capitalized with `_`
    /// as space (Python's `title` fallback).
    pub label: Option<String>,
    /// The `<input type>`: `password`, `email`, `number`, `checkbox` or
    /// `text`.
    pub input_type: String,
    /// Whether the input carries `required`.
    pub required: bool,
    /// The `autocomplete` attribute.
    pub autocomplete: String,
}

impl SignupFormField {
    /// A `text` field, not required, `autocomplete="off"`.
    #[must_use]
    pub fn text(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            label: None,
            input_type: "text".to_owned(),
            required: false,
            autocomplete: "off".to_owned(),
        }
    }

    /// The three fields of [`SignupSchema`]: `email` and `password`
    /// required, `name` optional.
    #[must_use]
    pub fn base() -> Vec<Self> {
        vec![
            Self {
                input_type: "email".to_owned(),
                required: true,
                autocomplete: "email".to_owned(),
                ..Self::text("email")
            },
            Self {
                input_type: "password".to_owned(),
                required: true,
                autocomplete: "new-password".to_owned(),
                ..Self::text("password")
            },
            Self {
                autocomplete: "name".to_owned(),
                ..Self::text("name")
            },
        ]
    }
}

/// The keyword arguments of Python's `make_auth_pages_router`.
pub struct AuthPagesOptions<M> {
    /// Project folder overriding the bundled templates, by file name
    /// (per-locale subfolder first).
    pub template_dir: Option<PathBuf>,
    /// Mount `/signup`. `None`: `AUTH_SIGNUP_ENABLED`.
    pub allow_signup: Option<bool>,
    /// The signup form's schema. Default: [`SignupSchema`].
    pub signup_schema: SignupParser,
    /// The inputs of the signup form, in order. Default:
    /// [`SignupFormField::base`].
    pub signup_fields: Vec<SignupFormField>,
    /// Runs after the insert, before the commit, as in the JSON route.
    pub on_signup: Option<SignupHook<M>>,
    /// Per-e-mail login budget. `None`: 5 failures per 15 minutes, in
    /// memory. Mounted next to `make_auth_router`, pass both the same
    /// instance, or each router keeps its own budget.
    pub login_throttle: Option<Arc<AttemptThrottle>>,
    /// Per-IP login budget; off when `None`.
    pub login_ip_throttle: Option<Arc<AttemptThrottle>>,
    /// Per-IP signup budget. `None`: [`SIGNUP_THROTTLE_MAX_ATTEMPTS`] per
    /// window.
    pub signup_throttle: Option<Arc<AttemptThrottle>>,
    /// Per-account second-factor budget. `None`: 5 failures per 15
    /// minutes, in memory.
    pub mfa_throttle: Option<Arc<AttemptThrottle>>,
    /// Per-IP resend budget. `None`: [`ACTIVATION_THROTTLE_MAX_ATTEMPTS`]
    /// per window.
    pub activation_throttle: Option<Arc<AttemptThrottle>>,
    /// Header carrying the client IP for the IP budgets.
    pub trusted_ip_header: Option<String>,
    /// Mints the token of a form rendered without one. `None`: 32 random
    /// bytes, URL-safe base64 (Python's `secrets.token_urlsafe`).
    pub csrf_token_factory: Option<FormCsrfTokenFactory>,
}

impl<M> Default for AuthPagesOptions<M> {
    fn default() -> Self {
        Self {
            template_dir: None,
            allow_signup: None,
            signup_schema: signup_schema::<SignupSchema>(),
            signup_fields: SignupFormField::base(),
            on_signup: None,
            login_throttle: None,
            login_ip_throttle: None,
            signup_throttle: None,
            mfa_throttle: None,
            activation_throttle: None,
            trusted_ip_header: None,
            csrf_token_factory: None,
        }
    }
}

impl<M> fmt::Debug for AuthPagesOptions<M> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AuthPagesOptions")
            .field("template_dir", &self.template_dir)
            .field("allow_signup", &self.allow_signup)
            .field("signup_fields", &self.signup_fields)
            .finish_non_exhaustive()
    }
}

/// What every page handler shares.
struct PagesState<U: AuthUserModel> {
    service: UserAuthService<U>,
    db: DatabaseConnection,
    session_auth: SessionAuth,
    templates: EmailTemplates,
    csrf: FormCsrf,
    prefix: String,
    signup_enabled: bool,
    signup_schema: SignupParser,
    signup_fields: Vec<SignupFormField>,
    on_signup: Option<SignupHook<U::Model>>,
    throttles: LoginThrottles,
    signup_throttle: Arc<AttemptThrottle>,
    mfa_throttle: Arc<AttemptThrottle>,
    activation_throttle: Arc<AttemptThrottle>,
    trusted_ip_header: Option<String>,
}

impl<U: AuthUserModel> PagesState<U> {
    fn login_path(&self) -> String {
        format!("{}/login", self.prefix)
    }

    fn mfa_path(&self) -> String {
        format!("{}/login/mfa", self.prefix)
    }

    fn signup_field_json(&self, locale: crate::settings::AuthLocale) -> Value {
        Value::Array(
            self.signup_fields
                .iter()
                .map(|field| {
                    json!({
                        "name": field.name,
                        "label": field_label(field, locale),
                        "type": field.input_type,
                        "required": field.required,
                        "autocomplete": field.autocomplete,
                    })
                })
                .collect(),
        )
    }
}

/// The label of a signup input: the page catalog for the base fields, the
/// declared label, or the name capitalized with `_` as space.
fn field_label(field: &SignupFormField, locale: crate::settings::AuthLocale) -> String {
    if ["email", "password", "name"].contains(&field.name.as_str()) {
        let key: String = format!("field_{}", field.name);
        if let Some(text) = super::locale::auth_page_message(locale, &key) {
            return text.to_owned();
        }
    }
    if let Some(label) = field.label.as_ref().filter(|label| !label.is_empty()) {
        return label.clone();
    }
    let spaced: String = field.name.replace('_', " ");
    let mut characters = spaced.chars();
    characters.next().map_or_else(String::new, |first| {
        first
            .to_uppercase()
            .chain(characters.flat_map(char::to_lowercase))
            .collect()
    })
}

fn in_memory(max_attempts: i64, window_seconds: u64) -> Arc<AttemptThrottle> {
    Arc::new(
        AttemptThrottle::new(
            Arc::new(InMemoryThrottleBackend::new()),
            max_attempts,
            window_seconds,
            AttemptThrottleOptions::default(),
        )
        .expect("the default budgets are positive"),
    )
}

/// Register `session_auth.revoke_all` on the service, so every flow that
/// revokes the user's sessions ends the cookie sessions too.
fn session_revoker(session_auth: &SessionAuth) -> SessionRevoker {
    let session_auth: SessionAuth = session_auth.clone();
    Arc::new(move |user_id: Uuid| {
        let session_auth: SessionAuth = session_auth.clone();
        Box::pin(async move {
            let revoked: usize = session_auth.revoke_all(user_id).await?;
            Ok::<u64, AppError>(u64::try_from(revoked).unwrap_or(u64::MAX))
        })
    })
}

/// Build the server-side login, signup and activation pages: Python's
/// `make_auth_pages_router`.
///
/// Routes, under `AUTH_PAGES_PREFIX` (site root by default):
///
/// * `GET`/`POST /login`: e-mail and password. An account with MFA goes to
///   `/login/mfa` without a session; otherwise the session opens and the
///   browser goes to `next` or `AUTH_PAGES_LOGIN_REDIRECT`.
/// * `GET`/`POST /login/mfa`: TOTP or recovery code over the step held in
///   the [`AUTH_PAGES_MFA_COOKIE`] cookie.
/// * `GET`/`POST /signup`: only with signup enabled. Ends on "check your
///   e-mail", or in a session with `AUTH_AUTO_ACTIVATE`.
/// * `GET /activate/{token}`: activates and opens the session
///   (`amr=["email"]`); an account with MFA goes to `/login/mfa`.
/// * `GET`/`POST /activation/request`: resend the link; the same answer with
///   or without an account.
/// * `POST /logout`: revokes the session in the store.
///
/// Every `POST` requires the form's `csrf_token`; a missing or mismatched
/// one re-renders the form with `403` before anything else runs.
/// `session_auth.revoke_all` is registered on `service` as a session
/// revoker.
///
/// ```no_run
/// # #[cfg(all(feature = "sessions", feature = "email", feature = "sqlite"))]
/// # fn build<U: tempest_rust_sdk::auth::service::AuthUserModel>(
/// #     service: tempest_rust_sdk::auth::service::UserAuthService<U>,
/// #     db: sea_orm::DatabaseConnection,
/// #     sessions: tempest_rust_sdk::sessions::SessionAuth,
/// # ) -> axum::Router {
/// use tempest_rust_sdk::auth::pages::{AuthPagesOptions, make_auth_pages_router};
///
/// axum::Router::new().merge(make_auth_pages_router(service, db, sessions, AuthPagesOptions::default()))
/// # }
/// ```
pub fn make_auth_pages_router<U: AuthUserModel>(
    service: UserAuthService<U>,
    db: DatabaseConnection,
    session_auth: SessionAuth,
    options: AuthPagesOptions<U::Model>,
) -> Router {
    let settings = service.auth_settings().clone();
    let prefix: String = settings.auth_pages_prefix.clone();
    let signup_enabled: bool = options.allow_signup.unwrap_or(settings.auth_signup_enabled);
    service.add_session_revoker(session_revoker(&session_auth));
    let session_settings = session_auth.settings().clone();
    let mut csrf: FormCsrf = FormCsrf::new(FormCsrfOptions {
        secure: session_settings.session_cookie_secure,
        samesite: session_settings.session_cookie_samesite.into(),
        ..FormCsrfOptions::default()
    });
    if let Some(factory) = options.csrf_token_factory {
        csrf = csrf.with_token_factory(factory);
    }
    let state: Arc<PagesState<U>> = Arc::new(PagesState {
        service,
        db,
        session_auth,
        templates: EmailTemplates::new(options.template_dir.as_deref()),
        csrf,
        prefix: prefix.clone(),
        signup_enabled,
        signup_schema: options.signup_schema,
        signup_fields: options.signup_fields,
        on_signup: options.on_signup,
        throttles: LoginThrottles {
            per_email: Some(options.login_throttle.unwrap_or_else(|| {
                in_memory(LOGIN_THROTTLE_MAX_ATTEMPTS, LOGIN_THROTTLE_WINDOW_SECONDS)
            })),
            per_ip: options.login_ip_throttle,
        },
        signup_throttle: options.signup_throttle.unwrap_or_else(|| {
            in_memory(SIGNUP_THROTTLE_MAX_ATTEMPTS, SIGNUP_THROTTLE_WINDOW_SECONDS)
        }),
        mfa_throttle: options
            .mfa_throttle
            .unwrap_or_else(|| in_memory(MFA_THROTTLE_MAX_ATTEMPTS, MFA_THROTTLE_WINDOW_SECONDS)),
        activation_throttle: options.activation_throttle.unwrap_or_else(|| {
            in_memory(
                ACTIVATION_THROTTLE_MAX_ATTEMPTS,
                ACTIVATION_THROTTLE_WINDOW_SECONDS,
            )
        }),
        trusted_ip_header: options.trusted_ip_header,
    });
    let mut router: Router = Router::new()
        .route(
            &format!("{prefix}/login"),
            get(handlers::login_form(&state)).post(handlers::login_submit(&state)),
        )
        .route(
            &format!("{prefix}/login/mfa"),
            get(handlers::mfa_form(&state)).post(handlers::mfa_submit(&state)),
        );
    if signup_enabled {
        router = router.route(
            &format!("{prefix}/signup"),
            get(handlers::signup_form(&state)).post(handlers::signup_submit(&state)),
        );
    }
    router
        .route(
            &format!("{prefix}/activate/{{token}}"),
            get(handlers::activate(&state)),
        )
        .route(
            &format!("{prefix}/activation/request"),
            get(handlers::resend_form(&state)).post(handlers::resend_submit(&state)),
        )
        .route(&format!("{prefix}/logout"), post(handlers::logout(&state)))
}
