//! Database layer on `SeaORM`: the port of `tempest_fastapi_sdk.db`.
//!
//! Behind the `db` feature, which `sqlite` and `postgres` turn on with
//! their driver.

pub mod audit;
pub mod backup;
mod bulk;
pub mod connection;
pub mod enum_sync;
pub mod errors;
pub mod explain;
pub mod expressions;
pub mod filters;
pub(crate) mod handle;
pub mod inbox;
pub mod integrity;
pub mod model;
pub mod outbox;
pub mod q;
pub mod reads;
pub mod repository;
pub mod search;
pub mod signals;
pub mod slow_query;
pub mod tenant;
pub mod user;
pub(crate) mod values;

pub use audit::{
    AUDIT_EVENT_MAX_LENGTH, AUDIT_IP_MAX_LENGTH, AUDIT_REDACTED, AUDIT_RESERVED_COLUMNS,
    AUDIT_USER_AGENT_MAX_LENGTH, AuditActionEnum, AuditEntryError, AuditEntryOptions,
    AuditRequestContext, BaseAuditLogModel, DEFAULT_AUDIT_REDACT, audit_redacted_columns,
    audit_update_changes, diff_snapshots, redact_snapshot, snapshot_model,
};
pub use backup::{BACKUP_DIR_MODE, BACKUP_FILE_MODE, BackupError, DatabaseBackup};
pub use bulk::UpsertConflict;
pub use connection::{
    AsyncDatabaseManager, DatabaseOptions, is_memory_sqlite_url, is_sqlite_url, normalize_url,
};
pub use enum_sync::{
    EnumChange, EnumColumnRef, EnumSync, EnumTypeState, OLD_TYPE_SUFFIX, RegisterEntity,
    apply_enum_change, postgresql_replace_statements, quote_identifier,
};
pub use errors::is_integrity_error;
pub use explain::{
    ExplainDetailEnum, ExplainReport, POSTGRESQL_ANALYZE_PREFIX, POSTGRESQL_PLAN_PREFIX, QueryPlan,
    SQLITE_PLAN_PREFIX, explain_queries,
};
pub use expressions::{F, Values};
pub use filters::{
    COMPARISON_OPERATORS, FILTER_OPERATORS, Filters, build_filter_condition, escape_like,
    filters_condition, resolve_filter_key,
};
pub use inbox::{
    BaseWebhookEventModel, DEFAULT_WEBHOOK_BACKOFF_SECONDS, DEFAULT_WEBHOOK_MAX_ATTEMPTS,
    InboxDrainReport, STALE_WEBHOOK_ERROR, WebhookEventStatusEnum, WebhookHandler, WebhookInbox,
    WebhookInboxOptions, webhook_event_indexes,
};
pub use integrity::{
    IntegrityFailure, IntegrityViolationEnum, WITHHELD_NOTICE, describe_database_error,
    parse_integrity_error, parse_integrity_message,
};
pub use model::{PrimaryKeyKind, TempestModel, stamp, utc_now};
pub use outbox::{
    BaseOutboxModel, NewEventOptions, OutboxPublish, OutboxRelay, OutboxRelayOptions,
    OutboxStatusEnum, RunOptions,
};
pub use q::{Connector, Q, Where};
pub use reads::{ChangesSinceOptions, DEFAULT_SYNC_WATERMARK_LAG, FullTextSearchOptions, ModelRef};
pub use repository::{
    BaseRepository, CursorPaginateOptions, ExceptionFactory, GetOptions, ListOptions,
    PaginateOptions, RepositoryConfigError, RepositoryOptions, SearchOptions, WhereOptions,
    conflict_exception, not_found_exception,
};
pub use search::{
    ALWAYS_SECRET_COLUMNS, FullTextOptions, TextSearchLanguageEnum, TextSearchWeightEnum,
    TokenMatchEnum, full_text_condition, full_text_rank, like_search_condition,
    resolve_search_column, supports_full_text, tokenize,
};
pub use signals::{
    RepositorySignalEnum, SignalHandler, SignalInstance, clear_signals, connect, disconnect, emit,
    handlers_for, has_handlers,
};
pub use slow_query::{SlowQueryLogger, SlowQueryOptions};
pub use tempest_rust_sdk_macros::model;
pub use tenant::{DEFAULT_TENANT_FIELD, TenantScope, TenantScopedRepository};
pub use user::{
    BaseUserModel, UserTokenPurposeEnum, stamp_user, user_oauth_account_model,
    user_recovery_code_model, user_refresh_token_model, user_token_model,
    user_webauthn_credential_model,
};
