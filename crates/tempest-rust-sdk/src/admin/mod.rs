//! The server-rendered admin panel: Python's `tempest_fastapi_sdk.admin`.
//!
//! Register models on an [`AdminSite`] with [`AdminModel`] and mount
//! [`make_admin_router`]: the panel signs principals in (password, then a
//! TOTP second factor when enabled) through an [`AdminAuthBackend`], lists
//! each model with search, filters, sorting and pagination, and creates,
//! shows, edits (with an optimistic version check) and deletes single
//! rows, plus bulk activate, deactivate and delete. Pages are the Python
//! Jinja templates, rendered byte for byte by `minijinja`.
//!
//! This is the core slice of a 19 300-line Python module, extended with
//! CSV/JSON export, `row_scope` (D71) and foreign-key widgets, autocomplete
//! and target-scope checks (D72) and inlines, read-only (D74) and as an
//! editable formset (D75), many-to-many multi-selects (D76) and upload
//! fields (D98). The audit
//! log, impersonation, custom and bulk-edit actions, XLSX export and CSV
//! import and date filters are not ported yet
//! (metrics are, D99, the SQL console is, behind `admin-sql`, D100, so
//! are the tasks and logs pages, D101, and the storage browser, behind
//! `storage`, D102, and the location map, behind `geo`, D104): see D51 in
//! `docs/internal/decisions.md` for the full map.

mod actions;
mod audit;
mod auth;
mod column;
mod config;
mod csv_import;
mod dashboard;
mod display;
mod entity;
mod forms;
mod i18n;
mod impersonation;
mod inline;
mod junction;
mod lens;
#[cfg(feature = "geo")]
mod location_map;
mod m2m;
mod manual_payout;
#[cfg(all(feature = "mercado-pago", feature = "testing"))]
mod mercado_pago_simulation;
mod metrics;
mod related;
mod router;
mod schema_form;
mod series;
mod session;
mod site;
#[cfg(feature = "admin-sql")]
mod sql_shell;
#[cfg(feature = "storage")]
mod storage;
mod tasks;
mod templates;
mod theme;
mod upload;
mod value;
mod zone;

pub use actions::{
    AdminAction, AdminActionContext, AdminActionFuture, AdminActionHandler, AdminActionOutcome,
    AdminActionPolicy, AdminActionResult, AdminCreateHandler, AdminSecret,
};
pub use audit::{
    ADMIN_AUDIT_HISTORY_LIMIT, AdminAuditEntry, AdminAuditLog, AdminAuditRecord, AdminAuditWrite,
};
pub use auth::{AdminAuthBackend, AdminAuthError, AuthenticateResult, UserModelAuthBackend};
pub use config::{
    AdminConfigError, AdminCountStrategy, AdminEditValidator, AdminModel, AdminModelOptions,
    AdminReadonlyFieldsFor,
};
pub use csv_import::{
    ADMIN_IMPORT_MAX_BYTES, ADMIN_IMPORT_PREVIEW_MAX_AGE_SECONDS, ADMIN_IMPORT_PREVIEW_ROWS,
};
pub use dashboard::{
    CardCompute, CardData, CardFuture, MetricCard, MetricPartition, MetricTrend, MetricValue,
    card_entry, card_kind,
};
pub use display::{
    ACRONYMS, CellView, UUID_PREFIX_LENGTH, cell_view, format_number, humanize_field,
    short_identity,
};
pub use entity::{
    AdminBulkUpdate, AdminColumn, AdminEntity, AdminForeignKey, AdminInsert, AdminRow, AdminUpdate,
    ColumnKind, PageQuery,
};
pub use forms::{
    FormField, FormValues, build_form_fields, duplicate_values, fk_fields, fk_label,
    parse_password_submission, parse_submission,
};
pub use i18n::{
    ADMIN_LOCALES, AdminLocale, DEFAULT_ADMIN_LOCALE, admin_messages, admin_plural, admin_text,
};
pub use impersonation::{
    ADMIN_IMPERSONATION_EVENT, ADMIN_IMPERSONATION_FAILED_EVENT, ADMIN_IMPERSONATION_TTL,
    AdminImpersonateHandler, AdminImpersonateHandlers, AdminImpersonation, AdminImpersonationError,
    IMPERSONATION_TOKEN_PLACEHOLDER, make_jwt_impersonation_handler,
};
pub use inline::{ADMIN_INLINE_ROW_LIMIT, AdminInline};
pub use lens::AdminLens;
#[cfg(feature = "geo")]
pub use location_map::{
    BR_LOCATION_MAP_CITY_LIMIT, BrLocationCounter, BrLocationMap, BrLocationMapError,
    BrLocationMapOptions, BrLocationWhere,
};
pub use m2m::{AdminLinks, AdminManyToMany};
pub use manual_payout::{
    MARK_PAID_ACTION, ManualPayoutAdminOptions, ManualPayoutLedger, RECEIPT_CONTENT_TYPES,
    REJECT_ACTION, STATUS_LABELS, make_mark_paid_action, make_reject_action, manual_payout_admin,
};
#[cfg(all(feature = "mercado-pago", feature = "testing"))]
pub use mercado_pago_simulation::{
    DANGEROUS_TRANSITIONS, DEFAULT_SIMULATION_TRANSITIONS, MercadoPagoSimulationActionsOptions,
    SIMULATION_ACTION_LABELS, SIMULATION_ACTION_PREFIX, mercado_pago_simulation_actions,
};
pub use metrics::{
    DateRange, DateRangeError, DateRangeFilter, DateRangeProblem, MetricField, MetricFieldValue,
    MetricLevel, MetricsArea, MetricsAreaOptions, MetricsConfigError, MetricsFuture, MetricsPage,
    MetricsProvider, MetricsRecord, Threshold, build_metrics_page,
};
pub use related::AdminRelatedCount;
pub use router::{
    ADMIN_AUTOCOMPLETE_LIMIT, ADMIN_EXPORT_MAX_ROWS, ADMIN_LOGIN_IP_THROTTLE_MAX_ATTEMPTS,
    ADMIN_LOGIN_THROTTLE_MAX_ATTEMPTS, ADMIN_LOGIN_THROTTLE_WINDOW_SECONDS,
    ADMIN_MFA_THROTTLE_MAX_ATTEMPTS, ADMIN_MFA_THROTTLE_WINDOW_SECONDS,
    ADMIN_SEARCH_MAX_QUERY_LENGTH, ADMIN_SEARCH_MAX_TERMS, ADMIN_SEARCH_RESULTS_PER_MODEL,
    AdminRouterError, AdminRouterOptions, AdminThrottle, FK_OPTION_CAP, STYLESHEET_VERSION_LENGTH,
    make_admin_router,
};
pub use schema_form::{parse_schema_submission, schema_form_fields};
pub use series::{
    MARKER_LIMIT, MAX_TICKS, MetricSeries, MetricSeriesKind, SeriesLabel, series_view, tick_indices,
};
pub use session::{
    ADMIN_CREDENTIAL_DIGEST_SALT, ADMIN_LOGIN_CSRF_COOKIE, ADMIN_LOGIN_CSRF_MAX_AGE_SECONDS,
    ADMIN_LOGIN_CSRF_SALT, ADMIN_SESSION_MAX_AGE_SECONDS, ADMIN_SESSION_REVOKED_PREFIX,
    ADMIN_SESSION_SALT, ADMIN_SUBMISSION_NONCE_MAX_LENGTH, ADMIN_SUBMISSION_NONCE_PREFIX,
    AdminClock, AdminSession, AdminTokenFactory, SignedCookieSessionStore, admin_credential_digest,
    token_urlsafe,
};
pub use site::{
    AdminAccessPolicy, AdminPermission, AdminRowScope, AdminSite, AdminSiteError, AdminSiteOptions,
    AdminSurface, AdminSurfacePolicy,
};
#[cfg(feature = "admin-sql")]
pub use sql_shell::{
    ACTION_PRAGMAS, INTROSPECTION_PRAGMAS, SqlAudit, SqlAuditor, SqlCapability, SqlCell,
    SqlDialect, SqlMonotonic, SqlResult, SqlShellError, SqlShellPolicy, SqlShellService,
    SqlShellServiceOptions, SqlStatement, analyze_sql, check_policy,
};
#[cfg(feature = "storage")]
pub use storage::{
    AdminStorageClient, DEFAULT_STORAGE_MAX_TEXT_BYTES, DEFAULT_STORAGE_MAX_UPLOAD_BYTES,
    DEFAULT_STORAGE_PAGE_SIZE, STORAGE_KEY_MAX_BYTES, STORAGE_STAT_CONCURRENCY,
    StorageBrowserError, StorageBrowserOptions, StorageBrowserService, StorageCrumb, StorageEntry,
    StorageListing, StorageObjectView, StoragePreviewEnum, TEXT_MEDIA_TYPES, check_storage_key,
    guess_storage_content_type, normalize_storage_prefix, storage_preview_for,
};
pub use tasks::{
    AdminJob, AdminJobStore, CANCELLABLE_JOB_STATUSES, JobStatusEnum, ScheduledTask,
    TaskPanelService, TaskTrigger,
};
pub use theme::{
    AdminTheme, AdminThemeError, DARK_CHROME_BG, DARK_TEXT, DEFAULT_HEADER_BG, LIGHT_TEXT,
};
#[cfg(feature = "s3")]
pub use upload::S3UploadStorage;
pub use upload::{LocalUploadStorage, UploadResult, UploadStorage};
pub use value::AdminValue;
