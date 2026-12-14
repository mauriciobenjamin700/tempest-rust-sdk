//! The panel's routes: the port of the core of
//! `tempest_fastapi_sdk.admin.router.make_admin_router`.

mod actions;
mod actors;
mod auth_routes;
mod bulk_edit;
mod create_handler;
mod dates;
mod export;
mod fk;
mod formset;
mod history;
mod impersonation;
mod import;
mod inlines;
mod m2m;
mod metrics;
mod multipart;
mod pages;
mod records;
mod related;
mod uploads;

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{RawPathParams, Request};
use axum::http::header::{CONTENT_TYPE, HOST, LOCATION};
use axum::http::{Extensions, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use chrono::{DateTime, Utc};
use minijinja::value::Serde;
use minijinja::{Environment, Value};
use sea_orm::DatabaseConnection;
use serde_json::{Value as Json, json};

use super::actions::{AdminAction, AdminActionPolicy};
use super::auth::AdminAuthBackend;
use super::config::AdminModel;
use super::impersonation::AdminImpersonateHandlers;
use super::session::{
    ADMIN_SESSION_MAX_AGE_SECONDS, AdminClock, AdminLoginCsrf, AdminRevocations, AdminSession,
    AdminTokenFactory, SignedCookieSessionStore, admin_credential_digest, token_urlsafe,
};
use super::site::{
    AdminAccessPolicy, AdminPermission, AdminRowScope, AdminSite, AdminSurface, AdminSurfacePolicy,
};
use super::templates::{TemplateObject, URL_BASE_KEY, environment};
use crate::core::UuidFactory;
use crate::encoding::sha256_hex;
use crate::exceptions::AppError;
use crate::python::compare_digest;
use crate::schemas::input::query_pairs;
use crate::schemas::link_headers::unquote;
use crate::throttle::{
    AttemptThrottle, AttemptThrottleOptions, InMemoryThrottleBackend, ThrottleBackend,
};

pub use export::ADMIN_EXPORT_MAX_ROWS;
pub use fk::{ADMIN_AUTOCOMPLETE_LIMIT, FK_OPTION_CAP};

/// Password attempts one identifier may spend on `/login` per window.
pub const ADMIN_LOGIN_THROTTLE_MAX_ATTEMPTS: i64 = 5;
/// Failed `/login` attempts one client IP may make per window.
pub const ADMIN_LOGIN_IP_THROTTLE_MAX_ATTEMPTS: i64 = 20;
/// Length, in seconds, of the default `/login` failure windows.
pub const ADMIN_LOGIN_THROTTLE_WINDOW_SECONDS: u64 = 900;
/// Wrong codes one principal may submit to `/mfa` per window.
pub const ADMIN_MFA_THROTTLE_MAX_ATTEMPTS: i64 = 5;
/// Length, in seconds, of the default `/mfa` failure window.
pub const ADMIN_MFA_THROTTLE_WINDOW_SECONDS: u64 = 900;
/// Longest global-search term, in characters, that runs a query.
pub const ADMIN_SEARCH_MAX_QUERY_LENGTH: usize = 200;
/// Most words a global-search term may have and still run a query.
pub const ADMIN_SEARCH_MAX_TERMS: usize = 8;
/// Rows the global search lists per model.
pub const ADMIN_SEARCH_RESULTS_PER_MODEL: u64 = 5;
/// Hex characters of the stylesheet digest appended as `?v=`.
pub const STYLESHEET_VERSION_LENGTH: usize = 12;

const ADMIN_CSS: &str = include_str!("../assets/admin.css");
const HTMX_JS: &str = include_str!("../assets/htmx.min.js");

/// A throttle option: the default budget, none, or one of your own.
/// Python's `AttemptThrottle | Literal[False] | None`.
#[derive(Debug, Clone, Default)]
pub enum AdminThrottle {
    /// The default budget, in memory.
    #[default]
    Default,
    /// No throttle (`False`).
    Disabled,
    /// This throttle.
    Custom(AttemptThrottle),
}

/// The options of [`make_admin_router`]: Python's keyword arguments.
pub struct AdminRouterOptions<B: AdminAuthBackend> {
    /// The database the models live in.
    pub db: DatabaseConnection,
    /// Who may sign in.
    pub auth_backend: B,
    /// Signs the session and login CSRF cookies; at least 32 bytes.
    pub secret_key: String,
    /// The mount path.
    pub prefix: String,
    /// Whether the cookies are `Secure`.
    pub cookie_secure: bool,
    /// Who may do what on each model; `None` allows everything.
    pub access_policy: Option<AdminAccessPolicy<B::Principal>>,
    /// The rows each principal reaches per model; `None` reaches all.
    pub row_scope: Option<AdminRowScope<B::Principal>>,
    /// Who may run each custom action; `None` asks `Edit` on the model.
    pub action_policy: Option<AdminActionPolicy<B::Principal>>,
    /// Who may open each non-model panel; `None` opens them all without
    /// an `access_policy` and none with one.
    pub surface_policy: Option<AdminSurfacePolicy<B::Principal>>,
    /// The "log in as" handler of each admin slug: Python's
    /// `AdminModel(impersonate=...)`. Needs the `Impersonate` permission,
    /// which no admin has without an `access_policy`.
    pub impersonate: AdminImpersonateHandlers<B::Principal>,
    /// Budget of wrong `/mfa` codes per principal.
    pub mfa_throttle: Option<AttemptThrottle>,
    /// Budget of `/login` attempts per identifier.
    pub login_throttle: AdminThrottle,
    /// Budget of failed `/login` attempts per client IP; the default
    /// applies only with `trusted_ip_header`.
    pub login_ip_throttle: AdminThrottle,
    /// Header carrying the client IP behind a proxy.
    pub trusted_ip_header: Option<String>,
    /// Rows the global search lists per model.
    pub search_results_per_model: u64,
    /// Most rows one CSV/JSON export writes; the rest is cut, as in Python.
    pub export_max_rows: u64,
    /// The clock of sessions, timestamps and TOTP.
    pub clock: AdminClock,
    /// Mints the CSRF tokens and session ids.
    pub token_factory: AdminTokenFactory,
    /// Mints the `id` of a created row.
    pub uuid_factory: UuidFactory,
}

impl<B: AdminAuthBackend> fmt::Debug for AdminRouterOptions<B> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AdminRouterOptions")
            .field("prefix", &self.prefix)
            .field("cookie_secure", &self.cookie_secure)
            .finish_non_exhaustive()
    }
}

impl<B: AdminAuthBackend> AdminRouterOptions<B> {
    /// The defaults of `make_admin_router(site, db=db, auth_backend=...,
    /// secret_key=...)`.
    #[must_use]
    pub fn new(db: DatabaseConnection, auth_backend: B, secret_key: impl Into<String>) -> Self {
        Self {
            db,
            auth_backend,
            secret_key: secret_key.into(),
            prefix: "/admin".to_owned(),
            cookie_secure: true,
            access_policy: None,
            row_scope: None,
            action_policy: None,
            surface_policy: None,
            impersonate: AdminImpersonateHandlers::new(),
            mfa_throttle: None,
            login_throttle: AdminThrottle::Default,
            login_ip_throttle: AdminThrottle::Default,
            trusted_ip_header: None,
            search_results_per_model: ADMIN_SEARCH_RESULTS_PER_MODEL,
            export_max_rows: ADMIN_EXPORT_MAX_ROWS,
            clock: Arc::new(crate::db::utc_now),
            token_factory: Arc::new(token_urlsafe),
            uuid_factory: Arc::new(uuid::Uuid::new_v4),
        }
    }
}

/// A router refused at construction: Python's `ValueError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminRouterError(pub String);

impl fmt::Display for AdminRouterError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for AdminRouterError {}

/// Everything the routes share.
pub(crate) struct AdminState<B: AdminAuthBackend> {
    pub(crate) site: AdminSite,
    pub(crate) db: DatabaseConnection,
    pub(crate) backend: B,
    pub(crate) secret_key: String,
    pub(crate) prefix: String,
    pub(crate) access_policy: Option<AdminAccessPolicy<B::Principal>>,
    pub(crate) row_scope: Option<AdminRowScope<B::Principal>>,
    pub(crate) action_policy: Option<AdminActionPolicy<B::Principal>>,
    pub(crate) surface_policy: Option<AdminSurfacePolicy<B::Principal>>,
    pub(crate) impersonate: AdminImpersonateHandlers<B::Principal>,
    pub(crate) store: SignedCookieSessionStore,
    pub(crate) login_csrf: AdminLoginCsrf,
    pub(crate) revocations: AdminRevocations,
    pub(crate) templates: Environment<'static>,
    pub(crate) stylesheet_version: String,
    pub(crate) mfa_throttle: AttemptThrottle,
    pub(crate) login_throttle: Option<AttemptThrottle>,
    pub(crate) login_ip_throttle: Option<AttemptThrottle>,
    pub(crate) trusted_ip_header: Option<String>,
    pub(crate) search_results_per_model: u64,
    pub(crate) export_max_rows: u64,
    pub(crate) clock: AdminClock,
    pub(crate) token_factory: AdminTokenFactory,
    pub(crate) uuid_factory: UuidFactory,
}

/// A refusal as FastAPI writes it: `HTTPException`, a `422`, or a `500`.
#[derive(Debug)]
pub(crate) enum AdminError {
    Http {
        status: StatusCode,
        detail: String,
        location: Option<String>,
    },
    Validation(Vec<Json>),
    Internal,
}

impl AdminError {
    pub(crate) fn http(status: StatusCode, detail: &str) -> Self {
        Self::Http {
            status,
            detail: detail.to_owned(),
            location: None,
        }
    }

    pub(crate) fn see_other(detail: &str, location: String) -> Self {
        Self::Http {
            status: StatusCode::SEE_OTHER,
            detail: detail.to_owned(),
            location: Some(location),
        }
    }

    pub(crate) fn missing(location: &str, name: &str) -> Json {
        json!({"type": "missing", "loc": [location, name], "msg": "Field required", "input": null})
    }
}

impl From<AppError> for AdminError {
    fn from(error: AppError) -> Self {
        tracing::error!(status = error.status_code, message = %error.message, "admin route failed");
        Self::Internal
    }
}

fn json_response(status: StatusCode, body: &Json) -> Response {
    let mut response: Response =
        Response::new(Body::from(crate::python::dumps_compact(body, false)));
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}

impl IntoResponse for AdminError {
    fn into_response(self) -> Response {
        match self {
            Self::Http {
                status,
                detail,
                location,
            } => {
                let mut response: Response = json_response(status, &json!({"detail": detail}));
                if let Some(target) =
                    location.and_then(|target| HeaderValue::from_str(&target).ok())
                {
                    response.headers_mut().insert(LOCATION, target);
                }
                response
            }
            Self::Validation(items) => {
                json_response(StatusCode::UNPROCESSABLE_ENTITY, &json!({"detail": items}))
            }
            Self::Internal => {
                let mut response: Response = Response::new(Body::from("Internal Server Error"));
                *response.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
                response.headers_mut().insert(
                    CONTENT_TYPE,
                    HeaderValue::from_static("text/plain; charset=utf-8"),
                );
                response
            }
        }
    }
}

pub(crate) type AdminResult = Result<Response, AdminError>;

/// What a route reads off the request.
pub(crate) struct Incoming {
    pub(crate) headers: HeaderMap,
    pub(crate) extensions: Extensions,
    pub(crate) path: String,
    pub(crate) query: Vec<(String, String)>,
    pub(crate) form: Vec<(String, String)>,
    pub(crate) files: Vec<multipart::UploadedFile>,
    pub(crate) url_base: String,
}

impl Incoming {
    pub(crate) async fn read(request: Request, prefix: &str) -> Result<Self, AdminError> {
        let (parts, body) = request.into_parts();
        let bytes = to_bytes(body, usize::MAX)
            .await
            .map_err(|_| AdminError::Internal)?;
        let host: String = parts
            .headers
            .get(HOST)
            .map(|value| crate::python::latin1(value.as_bytes()))
            .or_else(|| parts.uri.authority().map(ToString::to_string))
            .unwrap_or_default();
        let scheme: String = parts.uri.scheme_str().unwrap_or("http").to_owned();
        let boundary: Option<String> = parts
            .headers
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(multipart::boundary);
        let (form, files) = match boundary {
            Some(boundary) => multipart::parse(&bytes, &boundary),
            None => (query_pairs(&String::from_utf8_lossy(&bytes)), Vec::new()),
        };
        Ok(Self {
            path: parts.uri.path().to_owned(),
            query: parts.uri.query().map(query_pairs).unwrap_or_default(),
            form,
            files,
            url_base: format!("{scheme}://{host}{prefix}"),
            headers: parts.headers,
            extensions: parts.extensions,
        })
    }

    /// The last value of a query parameter, as Starlette's
    /// `query_params.get`.
    pub(crate) fn query_param(&self, name: &str) -> Option<&str> {
        self.query
            .iter()
            .rev()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    /// The last value of a form field, as Starlette's `form.get`.
    pub(crate) fn form_field(&self, name: &str) -> Option<&str> {
        self.form
            .iter()
            .rev()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    /// Every value of a form field, as `form.getlist`.
    pub(crate) fn form_list(&self, name: &str) -> Vec<String> {
        self.form
            .iter()
            .filter(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
            .collect()
    }

    /// The required form fields `names`, a FastAPI `422` listing the
    /// missing ones; an empty value counts as missing, as FastAPI reads
    /// `Form(...)`.
    pub(crate) fn require_form(&self, names: &[&str]) -> Result<Vec<String>, AdminError> {
        let mut missing: Vec<Json> = Vec::new();
        let mut values: Vec<String> = Vec::new();
        for name in names {
            match self.form_field(name).filter(|value| !value.is_empty()) {
                Some(value) => values.push(value.to_owned()),
                None => missing.push(AdminError::missing("body", name)),
            }
        }
        if missing.is_empty() {
            Ok(values)
        } else {
            Err(AdminError::Validation(missing))
        }
    }

    /// The form as `form.get` reads it, last value winning.
    pub(crate) fn form_values(&self) -> super::forms::FormValues {
        self.form.iter().cloned().collect()
    }
}

/// The models a principal may view, for the sidebar.
pub(crate) struct Nav {
    pub(crate) models: Vec<Value>,
    pub(crate) searchable: bool,
    pub(crate) surfaces: Vec<AdminSurface>,
}

/// A `303` to `location` with an empty body, as `RedirectResponse`.
pub(crate) fn redirect(location: &str) -> Response {
    let mut response: Response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::SEE_OTHER;
    if let Ok(target) = HeaderValue::from_str(location) {
        response.headers_mut().insert(LOCATION, target);
    }
    response
}

/// The `none` template value.
pub(crate) fn none() -> Value {
    Value::from(())
}

/// The `admin` of a template: Python's `AdminModel` as the pages read it.
pub(crate) fn admin_object(admin: &AdminModel) -> Value {
    let strings = |names: &[String]| Value::from(names.to_vec());
    Value::from_object(TemplateObject {
        attributes: BTreeMap::from([
            ("search_fields", strings(&admin.options.search_fields)),
            ("list_filter", strings(&admin.options.list_filter)),
            ("can_import", Value::from(admin.options.can_import)),
            ("can_create", Value::from(admin.options.can_create)),
            ("upload_fields", strings(&admin.options.upload_fields)),
            (
                "audit_model",
                admin
                    .options
                    .audit_model
                    .as_ref()
                    .map_or_else(none, |audit| Value::from(audit.model_name())),
            ),
        ]),
        methods: BTreeMap::from([
            ("get_verbose_name", Value::from(admin.get_verbose_name())),
            (
                "get_verbose_name_plural",
                Value::from(admin.get_verbose_name_plural()),
            ),
            ("get_slug", Value::from(admin.get_slug())),
        ]),
    })
}

fn optional(value: Option<&String>) -> Value {
    value.map_or_else(none, |text| Value::from(text.clone()))
}

fn site_object(site: &AdminSite) -> Value {
    let theme = &site.theme;
    let theme_object: Value = Value::from_object(TemplateObject {
        attributes: BTreeMap::from([
            ("favicon_url", optional(theme.favicon_url.as_ref())),
            ("custom_css_url", optional(theme.custom_css_url.as_ref())),
            ("logo_url", optional(theme.logo_url.as_ref())),
            ("logo_alt", Value::from(theme.logo_alt.clone())),
            ("footer_text", Value::from(theme.footer_text.clone())),
        ]),
        methods: BTreeMap::from([("to_css", Value::from(theme.to_css()))]),
    });
    Value::from_object(TemplateObject {
        attributes: BTreeMap::from([
            ("title", Value::from(site.title.clone())),
            ("brand_text", Value::from(site.brand_text().to_owned())),
            ("index_subtitle", Value::from(site.index_subtitle.clone())),
            ("site_url", optional(site.site_url.as_ref())),
            ("display_timezone", optional(site.display_timezone.as_ref())),
            ("theme", theme_object),
        ]),
        methods: BTreeMap::new(),
    })
}

/// A page's context, keyed as the Python routes key it.
pub(crate) type Context = BTreeMap<&'static str, Value>;

impl<B: AdminAuthBackend> AdminState<B> {
    pub(crate) fn now(&self) -> DateTime<Utc> {
        (self.clock)()
    }

    pub(crate) fn token(&self, nbytes: usize) -> String {
        (self.token_factory)(nbytes)
    }

    pub(crate) fn locale(&self) -> &str {
        &self.site.locale
    }

    pub(crate) fn text(&self, key: &str) -> String {
        super::i18n::admin_text(self.locale(), key, &[])
    }

    /// The session of the request, unless absent, forged or revoked.
    pub(crate) async fn load_session(&self, headers: &HeaderMap) -> Option<AdminSession> {
        let session: AdminSession = self.store.load(headers)?;
        if self.revocations.is_revoked(&session).await {
            return None;
        }
        Some(session)
    }

    /// Python's `_require_session`.
    pub(crate) async fn require_session(
        &self,
        headers: &HeaderMap,
    ) -> Result<AdminSession, AdminError> {
        let Some(session) = self.load_session(headers).await else {
            return Err(AdminError::see_other(
                "login required",
                format!("{}/login", self.prefix),
            ));
        };
        if session.mfa_pending {
            return Err(AdminError::see_other(
                "mfa required",
                format!("{}/mfa", self.prefix),
            ));
        }
        Ok(session)
    }

    pub(crate) fn credential_digest(&self, principal: &B::Principal) -> String {
        admin_credential_digest(
            &self.secret_key,
            self.backend.credential_fingerprint(principal).as_deref(),
        )
    }

    pub(crate) fn credential_matches(
        &self,
        session: &AdminSession,
        principal: &B::Principal,
    ) -> bool {
        compare_digest(
            session.credential_digest.as_bytes(),
            self.credential_digest(principal).as_bytes(),
        )
    }

    /// Python's `_allows`.
    pub(crate) fn allows(
        &self,
        principal: &B::Principal,
        admin: &AdminModel,
        action: AdminPermission,
    ) -> bool {
        match &self.access_policy {
            None => action != AdminPermission::Impersonate,
            Some(policy) => policy(principal, admin, action),
        }
    }

    /// Python's `allows_custom_action`: `Edit` without an action policy,
    /// else `View` and the policy's approval.
    pub(crate) fn allows_custom_action(
        &self,
        principal: &B::Principal,
        admin: &AdminModel,
        action: &AdminAction,
    ) -> bool {
        match &self.action_policy {
            None => self.allows(principal, admin, AdminPermission::Edit),
            Some(policy) => {
                self.allows(principal, admin, AdminPermission::View)
                    && policy(principal, admin, action)
            }
        }
    }

    /// Python's `AdminModel.scope_for`: the condition the principal's rows
    /// of `admin` match, `None` when unrestricted.
    pub(crate) fn scope_for(
        &self,
        principal: &B::Principal,
        admin: &AdminModel,
    ) -> Option<sea_orm::Condition> {
        self.row_scope
            .as_ref()
            .and_then(|scope| scope(principal, admin))
    }

    /// Python's `_require_access`.
    pub(crate) fn require_access(
        &self,
        principal: &B::Principal,
        admin: &AdminModel,
        action: AdminPermission,
    ) -> Result<(), AdminError> {
        if self.allows(principal, admin, action) {
            Ok(())
        } else {
            Err(AdminError::http(StatusCode::FORBIDDEN, "forbidden"))
        }
    }

    /// Python's `_check_csrf`.
    pub(crate) fn check_csrf(session: &AdminSession, token: &str) -> Result<(), AdminError> {
        if compare_digest(session.csrf_token.as_bytes(), token.as_bytes()) {
            Ok(())
        } else {
            Err(AdminError::http(
                StatusCode::FORBIDDEN,
                "csrf token mismatch",
            ))
        }
    }

    /// Python's `_resolve_principal`: the principal of a valid session,
    /// plus the sidebar it may see.
    pub(crate) async fn resolve_principal(
        &self,
        session: &AdminSession,
    ) -> Result<(B::Principal, Nav), AdminError> {
        let principal: Option<B::Principal> = self
            .backend
            .load_principal(&self.db, &session.principal_id)
            .await?;
        let Some(principal) =
            principal.filter(|principal| self.credential_matches(session, principal))
        else {
            return Err(AdminError::see_other(
                "login required",
                format!("{}/login", self.prefix),
            ));
        };
        let mut models: Vec<Value> = Vec::new();
        let mut searchable: bool = false;
        for admin in self.site.iter_models() {
            if self.allows(&principal, admin, AdminPermission::View) {
                searchable |= !admin.options.search_fields.is_empty();
                models.push(Value::from(Serde(BTreeMap::from([
                    ("label", admin.get_verbose_name_plural()),
                    ("url", format!("{}/m/{}/", self.prefix, admin.get_slug())),
                ]))));
            }
        }
        let surfaces: Vec<AdminSurface> = self.allowed_surfaces(&principal);
        let nav: Nav = Nav {
            models,
            searchable,
            surfaces,
        };
        Ok((principal, nav))
    }

    /// The context every page of a signed-in principal starts from.
    pub(crate) fn user_context(&self, session: &AdminSession, principal: &B::Principal) -> Context {
        BTreeMap::from([
            ("user", Value::from(true)),
            (
                "session",
                Value::from(Serde(BTreeMap::from([(
                    "csrf_token",
                    session.csrf_token.clone(),
                )]))),
            ),
            (
                "user_display",
                Value::from(self.backend.display_name(principal)),
            ),
        ])
    }

    /// Python's `_render`.
    pub(crate) fn render(
        &self,
        incoming: &Incoming,
        template: &str,
        mut context: Context,
        status: StatusCode,
        nav: Option<&Nav>,
    ) -> AdminResult {
        let prefix: &str = &self.prefix;
        let query: BTreeMap<String, String> = incoming.query.iter().cloned().collect();
        let defaults: [(&'static str, Value); 15] = [
            ("site", site_object(&self.site)),
            ("messages", Value::from(Vec::<Value>::new())),
            ("static_url", Value::from(format!("{prefix}/static"))),
            (
                "stylesheet_version",
                Value::from(self.stylesheet_version.clone()),
            ),
            ("htmx_url", Value::from(format!("{prefix}/_ssr/htmx.js"))),
            (
                "nav_models",
                Value::from(nav.map(|nav| nav.models.clone()).unwrap_or_default()),
            ),
            ("nav_location_maps", Value::from(Vec::<Value>::new())),
            ("nav_index_url", Value::from(format!("{prefix}/"))),
            (
                "nav_search_url",
                if nav.is_some_and(|nav| nav.searchable) {
                    Value::from(format!("{prefix}/search"))
                } else {
                    none()
                },
            ),
            ("nav_logs_url", none()),
            ("nav_sql_url", none()),
            ("nav_tasks_url", none()),
            ("nav_metrics_areas", self.nav_metrics_areas(nav)),
            ("nav_storage_url", none()),
            (
                "request",
                Value::from(Serde(
                    json!({"url": {"path": incoming.path}, "query_params": query}),
                )),
            ),
        ];
        for (key, value) in defaults {
            context.entry(key).or_insert(value);
        }
        context.insert(URL_BASE_KEY, Value::from(incoming.url_base.clone()));
        let rendered: String = self
            .templates
            .get_template(template)
            .and_then(|page| page.render(&context))
            .map_err(|error| {
                tracing::error!(%error, template, "admin template failed");
                AdminError::Internal
            })?;
        let mut response: Response = Response::new(Body::from(rendered));
        *response.status_mut() = status;
        response.headers_mut().insert(
            CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        );
        Ok(response)
    }

    /// The model `slug` when `allowed` holds, else `404 not found`:
    /// Python's `_require_admin`.
    pub(crate) fn require_admin(
        &self,
        slug: &str,
        allowed: impl Fn(&AdminModel) -> bool,
    ) -> Result<&AdminModel, AdminError> {
        self.site
            .get(slug)
            .filter(|admin| allowed(admin))
            .ok_or_else(|| AdminError::http(StatusCode::NOT_FOUND, "not found"))
    }

    /// The model `slug`, else `404 unknown admin`.
    pub(crate) fn known_admin(&self, slug: &str) -> Result<&AdminModel, AdminError> {
        self.site
            .get(slug)
            .ok_or_else(|| AdminError::http(StatusCode::NOT_FOUND, "unknown admin"))
    }
}

fn throttle_backend(clock: &AdminClock) -> Arc<dyn ThrottleBackend> {
    let clock: AdminClock = Arc::clone(clock);
    Arc::new(InMemoryThrottleBackend::with_clock(Arc::new(move || {
        let now: DateTime<Utc> = clock();
        #[expect(
            clippy::cast_precision_loss,
            reason = "a POSIX timestamp fits a float, as in Python"
        )]
        let seconds: f64 = now.timestamp() as f64 + f64::from(now.timestamp_subsec_micros()) / 1e6;
        seconds
    })))
}

fn default_throttle(
    clock: &AdminClock,
    max_attempts: i64,
    window_seconds: u64,
) -> Result<AttemptThrottle, AdminRouterError> {
    AttemptThrottle::new(
        throttle_backend(clock),
        max_attempts,
        window_seconds,
        AttemptThrottleOptions::default(),
    )
    .map_err(|error| AdminRouterError(error.0))
}

fn static_file(content: &'static str, content_type: &'static str) -> Response {
    let mut response: Response = Response::new(Body::from(content));
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    response
}

/// The limits `make_admin_router` refuses: Python's `ValueError`s.
fn check_options<B: AdminAuthBackend>(
    site: &AdminSite,
    options: &AdminRouterOptions<B>,
) -> Result<(), AdminRouterError> {
    let unknown: Vec<&str> = options
        .impersonate
        .keys()
        .filter(|slug| site.get(slug).is_none())
        .map(String::as_str)
        .collect();
    if !unknown.is_empty() {
        return Err(AdminRouterError(format!(
            "make_admin_router `impersonate` names admins the site does not have: {}",
            unknown.join(", ")
        )));
    }
    if options.search_results_per_model < 1 {
        return Err(AdminRouterError(
            "make_admin_router `search_results_per_model` must be >= 1".to_owned(),
        ));
    }
    if options.export_max_rows < 1 {
        return Err(AdminRouterError(
            "make_admin_router `export_max_rows` must be >= 1".to_owned(),
        ));
    }
    if options.secret_key.len() < 32 {
        return Err(AdminRouterError(
            "secret_key must be at least 32 bytes long".to_owned(),
        ));
    }
    Ok(())
}

/// The admin panel's router: Python's `make_admin_router`, with the
/// routes mounted under `options.prefix`.
///
/// Serves sign-in (password, then TOTP when enrolled), the dashboard, the
/// global search, and per model the list (search, filters, sort,
/// pagination, bulk actions), its CSV/JSON export, and the detail,
/// create, edit and delete pages.
///
/// # Errors
///
/// [`AdminRouterError`] when `secret_key` is shorter than 32 bytes,
/// `search_results_per_model` or `export_max_rows` is 0, or `impersonate`
/// names a slug the site does not register.
pub fn make_admin_router<B: AdminAuthBackend>(
    site: AdminSite,
    options: AdminRouterOptions<B>,
) -> Result<Router, AdminRouterError> {
    check_options(&site, &options)?;
    let prefix: String = options.prefix.clone();
    let clock: AdminClock = Arc::clone(&options.clock);
    let login_throttle: Option<AttemptThrottle> = match options.login_throttle {
        AdminThrottle::Disabled => None,
        AdminThrottle::Custom(throttle) => Some(throttle),
        AdminThrottle::Default => Some(default_throttle(
            &clock,
            ADMIN_LOGIN_THROTTLE_MAX_ATTEMPTS,
            ADMIN_LOGIN_THROTTLE_WINDOW_SECONDS,
        )?),
    };
    let login_ip_throttle: Option<AttemptThrottle> = match options.login_ip_throttle {
        AdminThrottle::Custom(throttle) => Some(throttle),
        AdminThrottle::Default if options.trusted_ip_header.is_some() => Some(default_throttle(
            &clock,
            ADMIN_LOGIN_IP_THROTTLE_MAX_ATTEMPTS,
            ADMIN_LOGIN_THROTTLE_WINDOW_SECONDS,
        )?),
        AdminThrottle::Default | AdminThrottle::Disabled => None,
    };
    let mfa_throttle: AttemptThrottle = match options.mfa_throttle {
        Some(throttle) => throttle,
        None => default_throttle(
            &clock,
            ADMIN_MFA_THROTTLE_MAX_ATTEMPTS,
            ADMIN_MFA_THROTTLE_WINDOW_SECONDS,
        )?,
    };
    let state: Arc<AdminState<B>> = Arc::new(AdminState {
        templates: environment(&site.locale),
        store: SignedCookieSessionStore::new(
            &options.secret_key,
            options.cookie_secure,
            &prefix,
            Arc::clone(&clock),
        ),
        login_csrf: AdminLoginCsrf::new(
            &options.secret_key,
            options.cookie_secure,
            &prefix,
            Arc::clone(&clock),
        ),
        revocations: AdminRevocations {
            backend: throttle_backend(&clock),
            ttl_seconds: u64::try_from(ADMIN_SESSION_MAX_AGE_SECONDS).unwrap_or_default(),
        },
        stylesheet_version: sha256_hex(ADMIN_CSS)[..STYLESHEET_VERSION_LENGTH].to_owned(),
        site,
        db: options.db,
        backend: options.auth_backend,
        secret_key: options.secret_key,
        prefix: prefix.clone(),
        access_policy: options.access_policy,
        row_scope: options.row_scope,
        action_policy: options.action_policy,
        surface_policy: options.surface_policy,
        impersonate: options.impersonate,
        mfa_throttle,
        login_throttle,
        login_ip_throttle,
        trusted_ip_header: options.trusted_ip_header,
        search_results_per_model: options.search_results_per_model,
        export_max_rows: options.export_max_rows,
        clock,
        token_factory: options.token_factory,
        uuid_factory: options.uuid_factory,
    });
    let path = |tail: &str| format!("{prefix}{tail}");
    Ok(Router::new()
        .route(
            &path("/static/{*path}"),
            get(
                |axum::extract::Path(file): axum::extract::Path<String>| async move {
                    if file == "admin.css" {
                        static_file(ADMIN_CSS, "text/css; charset=utf-8")
                    } else {
                        AdminError::http(StatusCode::NOT_FOUND, "not found").into_response()
                    }
                },
            ),
        )
        .route(
            &path("/_ssr/htmx.js"),
            get(|| async { static_file(HTMX_JS, "application/javascript") }),
        )
        .merge(auth_routes::routes(&prefix, &state))
        .merge(pages::routes(&prefix, &state))
        .merge(metrics::routes(&prefix, &state))
        .merge(export::routes(&prefix, &state))
        .merge(fk::routes(&prefix, &state))
        .merge(formset::routes(&prefix, &state))
        .merge(impersonation::routes(&prefix, &state))
        .merge(history::routes(&prefix, &state))
        .merge(import::routes(&prefix, &state))
        .merge(uploads::routes(&prefix, &state))
        .merge(records::routes(&prefix, &state)))
}

/// A route's path parameters, decoded, in declaration order.
pub(crate) type Params = Vec<(String, String)>;

/// The value of path parameter `name`.
pub(crate) fn param<'a>(params: &'a Params, name: &str) -> &'a str {
    params
        .iter()
        .find(|(key, _)| key == name)
        .map_or("", |(_, value)| value.as_str())
}

type Pending = Pin<Box<dyn Future<Output = Response> + Send>>;

/// An axum handler running `run` over the request, its errors written
/// as FastAPI writes them.
pub(crate) fn endpoint<B, F, Fut>(
    state: &Arc<AdminState<B>>,
    run: F,
) -> impl Fn(RawPathParams, Request) -> Pending + Clone + Send + Sync + 'static
where
    B: AdminAuthBackend,
    F: Fn(Arc<AdminState<B>>, Incoming, Params) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = AdminResult> + Send + 'static,
{
    let state: Arc<AdminState<B>> = Arc::clone(state);
    move |raw: RawPathParams, request: Request| -> Pending {
        let state: Arc<AdminState<B>> = Arc::clone(&state);
        let run: F = run.clone();
        let params: Params = raw
            .iter()
            .map(|(name, value)| (name.to_owned(), unquote(value)))
            .collect();
        Box::pin(async move {
            let incoming: Incoming = match Incoming::read(request, &state.prefix).await {
                Ok(incoming) => incoming,
                Err(error) => return error.into_response(),
            };
            run(state, incoming, params)
                .await
                .unwrap_or_else(IntoResponse::into_response)
        })
    }
}
