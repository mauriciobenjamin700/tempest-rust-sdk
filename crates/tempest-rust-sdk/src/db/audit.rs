//! Per-entity audit trail: who changed what, when, with a before/after
//! diff. The port of `tempest_fastapi_sdk.db.audit` and of the audited
//! writes of `BaseRepository`.
//!
//! The audit table belongs to the service: declare it with
//! `#[model(name = "AuditLogModel", audit_log)]` (plus `audit_request` for
//! the `event` / `ip` / `user_agent` columns of `AuditRequestMixin`), and add
//! an `actor_id` or any domain column on the struct. The entry is written in
//! the **same transaction** as the change, so the trail never references a
//! change that was rolled back.

use std::collections::BTreeSet;
use std::fmt;

use sea_orm::sea_query::ColumnType;
use sea_orm::{
    ActiveModelBehavior, ActiveModelTrait, ActiveValue, ColumnTrait, ConnectionTrait,
    DatabaseTransaction, DbErr, EntityTrait, IdenStatic, IntoActiveModel, Iterable, ModelTrait,
    QueryFilter, TransactionTrait,
};
use serde_json::{Map, Value as Json};
use uuid::Uuid;

use crate::db::model::{TempestModel, set_column};
use crate::db::repository::{BaseRepository, column_named};
use crate::db::values::{DatetimeText, bind, python_json};
use crate::exceptions::AppError;

/// The kind of change an audit entry records.
///
/// `Event` marks a domain event recorded without a row mutation
/// (`"consent.granted"`), see [`BaseAuditLogModel::for_event`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AuditActionEnum {
    /// A row was inserted.
    Create,
    /// A row was changed.
    Update,
    /// A row was deleted.
    Delete,
    /// A domain event with no row mutation.
    Event,
}

impl AuditActionEnum {
    /// The stored value: `create`, `update`, `delete` or `event`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Update => "update",
            Self::Delete => "delete",
            Self::Event => "event",
        }
    }
}

impl fmt::Display for AuditActionEnum {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Width of the `event` column; a longer name is refused.
pub const AUDIT_EVENT_MAX_LENGTH: usize = 128;

/// Width of the `ip` column; a longer value is refused.
pub const AUDIT_IP_MAX_LENGTH: usize = 64;

/// Width of the `user_agent` column.
///
/// A longer `User-Agent` is truncated to this length rather than refused:
/// the header is client-controlled, and an oversized one must not turn the
/// audited business write into a database error.
pub const AUDIT_USER_AGENT_MAX_LENGTH: usize = 512;

/// Audit columns `columns` refuses to set: the entry fills them itself or
/// takes them through an option of their own. Sorted.
pub const AUDIT_RESERVED_COLUMNS: [&str; 14] = [
    "action",
    "actor",
    "actor_id",
    "changes",
    "context",
    "created_at",
    "entity",
    "entity_id",
    "event",
    "id",
    "ip",
    "is_active",
    "updated_at",
    "user_agent",
];

/// What an audit entry stores in place of a redacted column's value.
///
/// A constant rather than a digest on purpose: a short hash of a
/// low-entropy secret is brute-forced offline, and a full one still says
/// whether two rows share a value. `null` stays `null`, so the entry still
/// tells "not set" from "set".
pub const AUDIT_REDACTED: &str = "[redacted]";

/// Columns redacted on every model that has them, declared or not.
pub const DEFAULT_AUDIT_REDACT: [&str; 1] = ["hashed_password"];

/// The request origin an audit entry records: client IP and user agent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuditRequestContext {
    /// The client IP, or `None` when unknown.
    pub ip: Option<String>,
    /// The `User-Agent` header, or `None`.
    pub user_agent: Option<String>,
}

impl AuditRequestContext {
    /// Read the client IP and `User-Agent` of a request: Python's
    /// `AuditRequestContext.from_request`.
    ///
    /// `trusted_ip_header` has no default on purpose: whether a proxy
    /// header is trustworthy is a deployment fact the caller has to state
    /// (see [`get_client_ip_from_scope`](crate::api::get_client_ip_from_scope)).
    /// A resolved value that is not an IP address is stored as `None`, so
    /// the column only ever holds addresses; an empty `User-Agent` is
    /// `None`.
    #[cfg(feature = "api")]
    #[must_use]
    pub fn from_request(
        headers: &axum::http::HeaderMap,
        extensions: &axum::http::Extensions,
        trusted_ip_header: Option<&str>,
    ) -> Self {
        let raw: String =
            crate::api::get_client_ip_from_scope(headers, extensions, trusted_ip_header);
        let user_agent: Option<String> = headers
            .get(axum::http::header::USER_AGENT)
            .map(|value| crate::python::latin1(value.as_bytes()))
            .filter(|value| !value.is_empty());
        Self {
            ip: crate::api::parse_client_ip(&raw),
            user_agent,
        }
    }
}

/// The optional values of an audit entry: the keyword arguments of
/// Python's `new_entry` and `for_*`, with the same names.
///
/// `event`, `ip` and `user_agent` need the `AuditRequestMixin` columns
/// (`#[model(..., audit_log, audit_request)]`); `actor_id` needs an
/// `actor_id` column on the audit table; `columns` writes domain columns
/// the audit table declares (`subject_id`, `tenant_id`). A value for a
/// column the table lacks is refused rather than dropped.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AuditEntryOptions {
    /// Who performed the change (user id, e-mail, `"system"`).
    pub actor: Option<String>,
    /// Extra metadata (request id, reason).
    pub context: Option<Map<String, Json>>,
    /// Domain event name (`"consent.granted"`).
    pub event: Option<String>,
    /// Client IP.
    pub ip: Option<String>,
    /// User agent, truncated to [`AUDIT_USER_AGENT_MAX_LENGTH`].
    pub user_agent: Option<String>,
    /// `ip` and `user_agent` together; exclusive with both.
    pub request_context: Option<AuditRequestContext>,
    /// The author's id.
    pub actor_id: Option<Uuid>,
    /// Values of domain columns, by column name.
    pub columns: Map<String, Json>,
}

/// An audit entry that cannot be built: Python's `ValueError`, with the
/// same message. Through a repository it is a `500`, as the unhandled
/// `ValueError` is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditEntryError(pub String);

impl fmt::Display for AuditEntryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for AuditEntryError {}

impl From<AuditEntryError> for AppError {
    fn from(error: AuditEntryError) -> Self {
        tracing::error!(error = %error, "audit entry refused");
        Self::default()
    }
}

/// The origin values that carry one, in Python's order (`event`, `ip`,
/// `user_agent`, `actor_id`), checked against their column widths.
fn origin_columns(
    options: &AuditEntryOptions,
) -> Result<Vec<(&'static str, Json)>, AuditEntryError> {
    let (ip, user_agent): (Option<&String>, Option<&String>) = match &options.request_context {
        Some(context) => {
            if options.ip.is_some() || options.user_agent.is_some() {
                return Err(AuditEntryError(
                    "pass either request_context= or ip=/user_agent=, not both".to_owned(),
                ));
            }
            (context.ip.as_ref(), context.user_agent.as_ref())
        }
        None => (options.ip.as_ref(), options.user_agent.as_ref()),
    };
    if let Some(event) = &options.event {
        let length: usize = event.chars().count();
        if length > AUDIT_EVENT_MAX_LENGTH {
            return Err(AuditEntryError(format!(
                "audit event is {length} characters long; the column holds {AUDIT_EVENT_MAX_LENGTH}"
            )));
        }
    }
    if let Some(ip) = ip {
        let length: usize = ip.chars().count();
        if length > AUDIT_IP_MAX_LENGTH {
            return Err(AuditEntryError(format!(
                "audit ip is {length} characters long; the column holds {AUDIT_IP_MAX_LENGTH}"
            )));
        }
    }
    let mut origin: Vec<(&'static str, Json)> = Vec::new();
    if let Some(event) = &options.event {
        origin.push(("event", Json::from(event.as_str())));
    }
    if let Some(ip) = ip {
        origin.push(("ip", Json::from(ip.as_str())));
    }
    if let Some(user_agent) = user_agent {
        let truncated: String = user_agent
            .chars()
            .take(AUDIT_USER_AGENT_MAX_LENGTH)
            .collect();
        origin.push(("user_agent", Json::from(truncated)));
    }
    if let Some(actor_id) = options.actor_id {
        origin.push(("actor_id", Json::from(actor_id.hyphenated().to_string())));
    }
    Ok(origin)
}

/// The names of `E`'s columns, in declaration order.
fn column_names<E: EntityTrait>() -> Vec<&'static str> {
    E::Column::iter().map(|column| column.as_str()).collect()
}

/// Capture a row's column values as JSON: Python's `snapshot_model`.
///
/// A UUID is its hyphenated text, a timestamp its `isoformat()`
/// (`2026-01-01T00:00:00+00:00`), JSON stays JSON. The columns come in
/// the Python order for a plain model: the model's own, then `id`,
/// `is_active`, `created_at` and `updated_at`.
#[must_use]
pub fn snapshot_model<E: TempestModel>(instance: &E::Model) -> Map<String, Json> {
    let base: [&str; 4] = [
        E::id_column().as_str(),
        E::is_active_column().as_str(),
        E::created_at_column().as_str(),
        E::updated_at_column().as_str(),
    ];
    let (own, shared): (Vec<E::Column>, Vec<E::Column>) =
        E::Column::iter().partition(|column| !base.contains(&column.as_str()));
    own.into_iter()
        .chain(shared)
        .map(|column| {
            (
                column.as_str().to_owned(),
                python_json(&instance.get(column), DatetimeText::IsoFormat),
            )
        })
        .collect()
}

/// The columns of `E` whose values the audit never stores: Python's
/// `audit_redacted_columns`.
///
/// [`TempestModel::AUDIT_REDACT`], plus the secret columns
/// ([`TempestModel::SECRET_COLUMNS`]) and [`DEFAULT_AUDIT_REDACT`] where
/// the model has them. A name in `audit_redact` that the model does not
/// map is a compile error of `#[model]`, not a runtime `ValueError`.
#[must_use]
pub fn audit_redacted_columns<E: TempestModel>() -> BTreeSet<&'static str> {
    let columns: Vec<&'static str> = column_names::<E>();
    let mut redacted: BTreeSet<&'static str> = E::AUDIT_REDACT.iter().copied().collect();
    redacted.extend(
        DEFAULT_AUDIT_REDACT
            .iter()
            .chain(E::SECRET_COLUMNS)
            .copied()
            .filter(|name| columns.contains(name)),
    );
    redacted
}

/// `snapshot` with every redacted column's value replaced by
/// [`AUDIT_REDACTED`]: Python's `redact_snapshot`. A redacted `null`
/// stays `null`.
#[must_use]
pub fn redact_snapshot<E: TempestModel>(snapshot: &Map<String, Json>) -> Map<String, Json> {
    let redacted: BTreeSet<&'static str> = audit_redacted_columns::<E>();
    snapshot
        .iter()
        .map(|(key, value)| {
            let stored: Json = if redacted.contains(key.as_str()) && !value.is_null() {
                Json::from(AUDIT_REDACTED)
            } else {
                value.clone()
            };
            (key.clone(), stored)
        })
        .collect()
}

/// The changed fields between two snapshots: Python's `diff_snapshots`.
///
/// `{field: {"before": x, "after": y}}` for every field whose value
/// differs, over the union of both key sets (a field absent on one side
/// reads as `null`). The keys follow `before`, then the ones only `after`
/// has; Python iterates a `set`, whose order changes per process.
#[must_use]
pub fn diff_snapshots(before: &Map<String, Json>, after: &Map<String, Json>) -> Map<String, Json> {
    let mut changed: Map<String, Json> = Map::new();
    for key in before
        .keys()
        .chain(after.keys().filter(|key| !before.contains_key(*key)))
    {
        let old: &Json = before.get(key).unwrap_or(&Json::Null);
        let new: &Json = after.get(key).unwrap_or(&Json::Null);
        if old != new {
            let mut delta: Map<String, Json> = Map::new();
            delta.insert("before".to_owned(), old.clone());
            delta.insert("after".to_owned(), new.clone());
            changed.insert(key.clone(), Json::Object(delta));
        }
    }
    changed
}

/// The `id` of a row as text: Python's `str(instance.id)`.
fn row_id<E: TempestModel>(instance: &E::Model) -> String {
    match python_json(&instance.get(E::id_column()), DatetimeText::IsoFormat) {
        Json::String(text) => text,
        Json::Null => String::new(),
        other => other.to_string(),
    }
}

/// `{key: snapshot}` as the `changes` of a create or delete entry.
fn wrapped(key: &str, snapshot: Map<String, Json>) -> Json {
    let mut changes: Map<String, Json> = Map::new();
    changes.insert(key.to_owned(), Json::Object(snapshot));
    Json::Object(changes)
}

/// An append-only audit table, one row per mutation: the port of
/// `BaseAuditLogModel`.
///
/// Implemented by `#[model(..., audit_log)]`, which adds `entity`,
/// `entity_id`, `action`, `actor`, `changes` and `context`. The provided
/// functions are the Python class methods; they build the row (an
/// `ActiveModel`, not yet inserted) and the `id` is drawn on insert.
pub trait BaseAuditLogModel: TempestModel {
    /// Build an audit row: Python's `new_entry`.
    ///
    /// # Errors
    ///
    /// [`AuditEntryError`] when a value targets a column the audit table
    /// does not have, when `columns` names a reserved column, when
    /// `request_context` is combined with `ip` / `user_agent`, or when
    /// `event` / `ip` exceed their column width.
    fn new_entry(
        entity: &str,
        entity_id: &str,
        action: AuditActionEnum,
        changes: Json,
        options: AuditEntryOptions,
    ) -> Result<Self::ActiveModel, AuditEntryError> {
        let origin: Vec<(&'static str, Json)> = origin_columns(&options)?;
        let mut missing: Vec<&str> = origin
            .iter()
            .map(|(name, _)| *name)
            .filter(|name| column_named::<Self>(name).is_none())
            .collect();
        if !missing.is_empty() {
            missing.sort_unstable();
            return Err(AuditEntryError(format!(
                "{} has no column for: {}. Mix AuditRequestMixin in for event/ip/user_agent, or declare an actor_id column for actor_id.",
                Self::MODEL_NAME,
                missing.join(", ")
            )));
        }
        let mut reserved: Vec<&str> = options
            .columns
            .keys()
            .map(String::as_str)
            .filter(|key| AUDIT_RESERVED_COLUMNS.contains(key))
            .collect();
        if !reserved.is_empty() {
            reserved.sort_unstable();
            return Err(AuditEntryError(format!(
                "columns= cannot set {}: the audit entry fills those itself or through their own parameter.",
                reserved.join(", ")
            )));
        }
        let mut unknown: Vec<&str> = options
            .columns
            .keys()
            .map(String::as_str)
            .filter(|key| column_named::<Self>(key).is_none())
            .collect();
        if !unknown.is_empty() {
            unknown.sort_unstable();
            return Err(AuditEntryError(format!(
                "{} has no column for: {}. Declare it on the audit subclass to pass it in columns=.",
                Self::MODEL_NAME,
                unknown.join(", ")
            )));
        }
        let mut active: Self::ActiveModel = <Self::ActiveModel as ActiveModelTrait>::default();
        let assignments = origin
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value))
            .chain(options.columns);
        for (name, value) in assignments {
            let Some(column) = column_named::<Self>(&name) else {
                continue;
            };
            let column_type: ColumnType = column.def().get_column_type().clone();
            let bound: sea_orm::Value = if value.is_null() {
                sea_orm::Value::String(None)
            } else {
                bind(&column_type, &name, &value).map_err(|_| {
                    AuditEntryError(format!(
                        "{} column {name} cannot hold {value}",
                        Self::MODEL_NAME
                    ))
                })?
            };
            active.set(column, bound);
        }
        set_column::<Self, _>(&mut active, "entity", entity.to_owned());
        set_column::<Self, _>(&mut active, "entity_id", entity_id.to_owned());
        set_column::<Self, _>(&mut active, "action", action.as_str().to_owned());
        set_column::<Self, _>(&mut active, "changes", changes);
        set_column::<Self, _>(&mut active, "actor", options.actor);
        set_column::<Self, _>(
            &mut active,
            "context",
            sea_orm::Value::Json(
                options
                    .context
                    .map(|context| Box::new(Json::Object(context))),
            ),
        );
        Ok(active)
    }

    /// A `create` entry snapshotting the new row: `{"after": snapshot}`,
    /// redacted. Python's `for_create`.
    ///
    /// # Errors
    ///
    /// See [`new_entry`](Self::new_entry).
    fn for_create<E: TempestModel>(
        instance: &E::Model,
        options: AuditEntryOptions,
    ) -> Result<Self::ActiveModel, AuditEntryError> {
        let snapshot: Map<String, Json> = redact_snapshot::<E>(&snapshot_model::<E>(instance));
        Self::new_entry(
            E::MODEL_NAME,
            &row_id::<E>(instance),
            AuditActionEnum::Create,
            wrapped("after", snapshot),
            options,
        )
    }

    /// An `update` entry diffing `before` against the row now: Python's
    /// `for_update`.
    ///
    /// The diff is computed on the raw snapshots and redacted afterwards,
    /// so rotating a redacted secret still yields
    /// `{"before": "[redacted]", "after": "[redacted]"}`.
    ///
    /// # Errors
    ///
    /// See [`new_entry`](Self::new_entry).
    fn for_update<E: TempestModel>(
        instance: &E::Model,
        before: &Map<String, Json>,
        options: AuditEntryOptions,
    ) -> Result<Self::ActiveModel, AuditEntryError> {
        update_entry::<Self, E>(
            &row_id::<E>(instance),
            &snapshot_model::<E>(instance),
            before,
            options,
        )
    }

    /// A `delete` entry snapshotting the row being removed:
    /// `{"before": snapshot}`, redacted. Python's `for_delete`.
    ///
    /// # Errors
    ///
    /// See [`new_entry`](Self::new_entry).
    fn for_delete<E: TempestModel>(
        instance: &E::Model,
        options: AuditEntryOptions,
    ) -> Result<Self::ActiveModel, AuditEntryError> {
        let snapshot: Map<String, Json> = redact_snapshot::<E>(&snapshot_model::<E>(instance));
        Self::new_entry(
            E::MODEL_NAME,
            &row_id::<E>(instance),
            AuditActionEnum::Delete,
            wrapped("before", snapshot),
            options,
        )
    }

    /// An `event` entry, a domain event with no row mutation: Python's
    /// `for_event`.
    ///
    /// `entity_id` is `""` for an event about no single row; `changes`
    /// `None` is stored as `{}`. `options.event` is replaced by `event`.
    ///
    /// # Errors
    ///
    /// See [`new_entry`](Self::new_entry), including when the audit table
    /// lacks the `AuditRequestMixin` columns.
    fn for_event(
        event: &str,
        entity: &str,
        entity_id: &str,
        changes: Option<Map<String, Json>>,
        options: AuditEntryOptions,
    ) -> Result<Self::ActiveModel, AuditEntryError> {
        Self::new_entry(
            entity,
            entity_id,
            AuditActionEnum::Event,
            Json::Object(changes.unwrap_or_default()),
            AuditEntryOptions {
                event: Some(event.to_owned()),
                ..options
            },
        )
    }
}

/// The `update` entry of a row whose snapshot is `after`.
/// The `changes` of an `update` entry of `E`: [`diff_snapshots`] of the
/// two snapshots, with each side of a redacted column replaced by
/// [`AUDIT_REDACTED`] (a `null` side stays `null`). What
/// [`BaseAuditLogModel::for_update`] stores.
#[must_use]
pub fn audit_update_changes<E: TempestModel>(
    before: &Map<String, Json>,
    after: &Map<String, Json>,
) -> Map<String, Json> {
    let redacted: BTreeSet<&'static str> = audit_redacted_columns::<E>();
    diff_snapshots(before, after)
        .into_iter()
        .map(|(key, delta)| {
            if !redacted.contains(key.as_str()) {
                return (key, delta);
            }
            let hidden: Map<String, Json> = delta
                .as_object()
                .into_iter()
                .flatten()
                .map(|(side, value)| {
                    let stored: Json = if value.is_null() {
                        Json::Null
                    } else {
                        Json::from(AUDIT_REDACTED)
                    };
                    (side.clone(), stored)
                })
                .collect();
            (key, Json::Object(hidden))
        })
        .collect()
}

fn update_entry<A: BaseAuditLogModel, E: TempestModel>(
    entity_id: &str,
    after: &Map<String, Json>,
    before: &Map<String, Json>,
    options: AuditEntryOptions,
) -> Result<A::ActiveModel, AuditEntryError> {
    A::new_entry(
        E::MODEL_NAME,
        entity_id,
        AuditActionEnum::Update,
        Json::Object(audit_update_changes::<E>(before, after)),
        options,
    )
}

/// The snapshot of `active` as it will be written: the values it sets
/// over `before`. Python snapshots the mutated instance before the flush,
/// so a column the database fills on update (`updated_at`) stays out of
/// the diff unless the caller set it.
fn pending_snapshot<E: TempestModel>(
    active: &E::ActiveModel,
    before: &Map<String, Json>,
) -> Map<String, Json>
where
    E::ActiveModel: ActiveModelTrait<Entity = E>,
{
    let mut after: Map<String, Json> = before.clone();
    for column in E::Column::iter() {
        match active.get(column) {
            ActiveValue::Set(value) | ActiveValue::Unchanged(value) => {
                after.insert(
                    column.as_str().to_owned(),
                    python_json(&value, DatetimeText::IsoFormat),
                );
            }
            ActiveValue::NotSet => {}
        }
    }
    after
}

impl<E, C> BaseRepository<'_, E, C>
where
    E: TempestModel,
    E::Model: IntoActiveModel<E::ActiveModel> + Send + Sync,
    E::ActiveModel: ActiveModelTrait<Entity = E> + ActiveModelBehavior + Send,
    C: ConnectionTrait + TransactionTrait<Transaction = DatabaseTransaction>,
{
    /// Capture a row's column values for a later audit diff: Python's
    /// `BaseRepository.snapshot`. Take it **before** changing the row.
    #[must_use]
    pub fn snapshot(model: &E::Model) -> Map<String, Json> {
        snapshot_model::<E>(model)
    }

    /// Insert `model` and a `create` audit row in one transaction.
    ///
    /// The audit table is the type parameter, the `audit_model=` of the
    /// Python constructor; a repository cannot be asked for an audit trail
    /// without naming one.
    ///
    /// # Errors
    ///
    /// The create conflict error when a constraint is broken; a `500` when
    /// the entry is refused ([`AuditEntryError`]). Nothing is written then.
    pub async fn add_audited<A>(
        &self,
        model: E::ActiveModel,
        options: AuditEntryOptions,
    ) -> Result<E::Model, AppError>
    where
        A: BaseAuditLogModel,
        A::Model: IntoActiveModel<A::ActiveModel> + Send + Sync,
        A::ActiveModel: ActiveModelTrait<Entity = A> + ActiveModelBehavior + Send,
    {
        let model: E::ActiveModel = self.stamp_tenant(model);
        let transaction: DatabaseTransaction = self.connection().begin().await?;
        let stored: E::Model = model
            .insert(&transaction)
            .await
            .map_err(|error| Self::write_error(error, "add_audited", self.create_conflict()))?;
        let entry: A::ActiveModel = A::for_create::<E>(&stored, options)?;
        entry
            .insert(&transaction)
            .await
            .map_err(|error| Self::write_error(error, "add_audited", self.create_conflict()))?;
        transaction.commit().await?;
        Ok(stored)
    }

    /// Save the changes of `model` and an `update` audit row in one
    /// transaction.
    ///
    /// `before` is a [`snapshot`](Self::snapshot) taken before the row was
    /// changed; the entry stores the changed-field diff.
    ///
    /// # Errors
    ///
    /// The not-found error when the row is gone; the update conflict
    /// error when a constraint is broken; a `500` when the entry is
    /// refused, before anything is written.
    pub async fn update_audited<A>(
        &self,
        model: E::ActiveModel,
        before: &Map<String, Json>,
        options: AuditEntryOptions,
    ) -> Result<E::Model, AppError>
    where
        A: BaseAuditLogModel,
        A::Model: IntoActiveModel<A::ActiveModel> + Send + Sync,
        A::ActiveModel: ActiveModelTrait<Entity = A> + ActiveModelBehavior + Send,
    {
        self.check_instance_write(self.tenant_probe(&model)).await?;
        let after: Map<String, Json> = pending_snapshot::<E>(&model, before);
        let entity_id: String = match after.get(E::id_column().as_str()) {
            Some(Json::String(text)) => text.clone(),
            Some(Json::Null) | None => String::new(),
            Some(other) => other.to_string(),
        };
        let entry: A::ActiveModel = update_entry::<A, E>(&entity_id, &after, before, options)?;
        let transaction: DatabaseTransaction = self.connection().begin().await?;
        let stored: E::Model = match model.update(&transaction).await {
            Ok(row) => row,
            Err(DbErr::RecordNotUpdated) => return Err(self.not_found()),
            Err(error) => {
                return Err(Self::write_error(
                    error,
                    "update_audited",
                    self.update_conflict(),
                ));
            }
        };
        entry
            .insert(&transaction)
            .await
            .map_err(|error| Self::write_error(error, "update_audited", self.update_conflict()))?;
        transaction.commit().await?;
        Ok(stored)
    }

    /// Delete `model` and write a `delete` audit row in one transaction.
    ///
    /// The entry keeps the final state of what was removed.
    ///
    /// # Errors
    ///
    /// The not-found error when the row is gone; a `500` when the entry is
    /// refused or the database fails.
    pub async fn delete_audited<A>(
        &self,
        model: &E::Model,
        options: AuditEntryOptions,
    ) -> Result<(), AppError>
    where
        A: BaseAuditLogModel,
        A::Model: IntoActiveModel<A::ActiveModel> + Send + Sync,
        A::ActiveModel: ActiveModelTrait<Entity = A> + ActiveModelBehavior + Send,
    {
        self.check_model_tenant(model)?;
        let entry: A::ActiveModel = A::for_delete::<E>(model, options)?;
        let transaction: DatabaseTransaction = self.connection().begin().await?;
        let deleted: u64 = E::delete_many()
            .filter(self.scoped(
                sea_orm::Condition::all().add(E::id_column().eq(model.get(E::id_column()))),
            ))
            .exec(&transaction)
            .await?
            .rows_affected;
        if deleted == 0 {
            return Err(self.not_found());
        }
        entry.insert(&transaction).await?;
        transaction.commit().await?;
        Ok(())
    }

    /// Write an `event` audit row, a domain event with no mutation:
    /// Python's `record_event`.
    ///
    /// `entity` is this repository's model name; `entity_id` is
    /// `subject`'s id, or `""` when the event concerns no single row.
    ///
    /// # Errors
    ///
    /// A `500` when the entry is refused (no `AuditRequestMixin` columns
    /// for the event name, or another origin value with no column) or the
    /// database fails.
    pub async fn record_event<A>(
        &self,
        event: &str,
        subject: Option<&E::Model>,
        changes: Option<Map<String, Json>>,
        options: AuditEntryOptions,
    ) -> Result<A::Model, AppError>
    where
        A: BaseAuditLogModel,
        A::Model: IntoActiveModel<A::ActiveModel> + Send + Sync,
        A::ActiveModel: ActiveModelTrait<Entity = A> + ActiveModelBehavior + Send,
    {
        let entity_id: String = subject.map(row_id::<E>).unwrap_or_default();
        let entry: A::ActiveModel =
            A::for_event(event, E::MODEL_NAME, &entity_id, changes, options)?;
        Ok(entry.insert(self.connection()).await?)
    }
}
