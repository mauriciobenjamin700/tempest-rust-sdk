//! The per-row change timeline of the detail page: the admin side of
//! `AdminModel(audit_model=...)`.
//!
//! The admin reads the audit table, matched on `entity` (the model name)
//! and `entity_id` (the row id), newest first; the service writes it,
//! through its own audited repository, as in Python.

use std::fmt;
use std::marker::PhantomData;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use sea_orm::{
    ActiveModelBehavior, ActiveModelTrait, ColumnTrait, DatabaseConnection, DatabaseTransaction,
    DbErr, EntityTrait, IntoActiveModel, Iterable, QueryFilter, QueryOrder, QuerySelect,
};
use serde_json::{Map, Value as Json};
use uuid::Uuid;

use crate::core::{BoxFuture, UuidFactory};
use crate::db::{AuditActionEnum, AuditEntryOptions, BaseAuditLogModel, snapshot_model};
use crate::exceptions::AppError;

/// Rows of the timeline the detail page reads: Python's
/// `_AUDIT_HISTORY_LIMIT`.
pub const ADMIN_AUDIT_HISTORY_LIMIT: u64 = 50;

/// One audit entry, as the admin reads it.
#[derive(Clone, Debug, PartialEq)]
pub struct AdminAuditEntry {
    /// The entry's `id`, as text.
    pub id: String,
    /// `create`, `update`, `delete` or `event`.
    pub action: String,
    /// The `event` column of an `audit_request` table, when filled.
    pub event: Option<String>,
    /// When the entry was written.
    pub created_at: Option<DateTime<Utc>>,
    /// Who made the change.
    pub actor: Option<String>,
    /// The stored diff.
    pub changes: Json,
    /// The stored context.
    pub context: Json,
}

impl AdminAuditEntry {
    /// Python's `_audit_event_name`: the `event` column, else
    /// `context["event"]`, else `None`.
    #[must_use]
    pub fn event_name(&self) -> Option<&str> {
        self.event
            .as_deref()
            .filter(|event| !event.is_empty())
            .or_else(|| self.context.get("event").and_then(Json::as_str))
    }
}

/// One entry the admin writes: Python's `audit_model.for_update(...)`
/// from a bulk edit, or the impersonation `event`.
#[derive(Clone, Debug, PartialEq)]
pub struct AdminAuditRecord {
    /// The entry's `id`.
    pub id: Uuid,
    /// Its `created_at` and `updated_at`.
    pub at: DateTime<Utc>,
    /// The changed model's name.
    pub entity: String,
    /// The changed row's id, as text.
    pub entity_id: String,
    /// What happened.
    pub action: AuditActionEnum,
    /// The diff (`{}` for an event).
    pub changes: Json,
    /// Who did it.
    pub actor: Option<String>,
    /// Extra metadata (the event name, the operator).
    pub context: Option<Map<String, Json>>,
}

/// What a bulk edit needs to audit the rows it changes: the table, the
/// author and how entry ids and timestamps are minted.
#[derive(Clone)]
pub struct AdminAuditWrite {
    /// The admin's `audit_model`.
    pub log: AdminAuditLog,
    /// The operator's principal id.
    pub actor: Option<String>,
    /// Mints each entry's `id`.
    pub uuid_factory: UuidFactory,
    /// Each entry's `created_at`.
    pub at: DateTime<Utc>,
}

impl fmt::Debug for AdminAuditWrite {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AdminAuditWrite")
            .field("log", &self.log)
            .field("actor", &self.actor)
            .finish_non_exhaustive()
    }
}

/// An audit table the admin reads, behind a type-erased handle.
trait AuditTable: Send + Sync {
    fn model_name(&self) -> &'static str;

    fn record<'a>(
        &'a self,
        transaction: &'a DatabaseTransaction,
        record: AdminAuditRecord,
    ) -> BoxFuture<'a, Result<(), AppError>>;

    fn history<'a>(
        &'a self,
        db: &'a DatabaseConnection,
        entity: &'a str,
        entity_id: &'a str,
        limit: u64,
    ) -> BoxFuture<'a, Result<Vec<AdminAuditEntry>, DbErr>>;

    fn entry<'a>(
        &'a self,
        db: &'a DatabaseConnection,
        id: Uuid,
        entity: &'a str,
        entity_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<AdminAuditEntry>, DbErr>>;
}

struct Table<A>(PhantomData<fn() -> A>);

fn column<A: EntityTrait>(name: &str) -> Option<A::Column> {
    A::Column::iter().find(|column| sea_orm::IdenStatic::as_str(column) == name)
}

fn text(snapshot: &Map<String, Json>, name: &str) -> Option<String> {
    snapshot.get(name).and_then(Json::as_str).map(str::to_owned)
}

fn read<A: BaseAuditLogModel>(model: &A::Model) -> AdminAuditEntry {
    let snapshot: Map<String, Json> = snapshot_model::<A>(model);
    AdminAuditEntry {
        id: text(&snapshot, "id").unwrap_or_default(),
        action: text(&snapshot, "action").unwrap_or_default(),
        event: text(&snapshot, "event"),
        created_at: text(&snapshot, "created_at").and_then(|stamp| {
            DateTime::parse_from_rfc3339(&stamp)
                .ok()
                .map(|instant| instant.with_timezone(&Utc))
        }),
        actor: text(&snapshot, "actor"),
        changes: snapshot.get("changes").cloned().unwrap_or(Json::Null),
        context: snapshot.get("context").cloned().unwrap_or(Json::Null),
    }
}

fn of_row<A: BaseAuditLogModel>(entity: &str, entity_id: &str) -> sea_orm::Condition {
    let mut condition = sea_orm::Condition::all();
    if let Some(found) = column::<A>("entity") {
        condition = condition.add(found.eq(entity));
    }
    if let Some(found) = column::<A>("entity_id") {
        condition = condition.add(found.eq(entity_id));
    }
    condition
}

impl<A> AuditTable for Table<A>
where
    A: BaseAuditLogModel,
    A::Model: IntoActiveModel<A::ActiveModel> + Send + Sync,
    A::ActiveModel: ActiveModelTrait<Entity = A> + ActiveModelBehavior + Send,
{
    fn model_name(&self) -> &'static str {
        A::MODEL_NAME
    }

    fn record<'a>(
        &'a self,
        transaction: &'a DatabaseTransaction,
        record: AdminAuditRecord,
    ) -> BoxFuture<'a, Result<(), AppError>> {
        Box::pin(async move {
            let mut active: A::ActiveModel = A::new_entry(
                &record.entity,
                &record.entity_id,
                record.action,
                record.changes,
                AuditEntryOptions {
                    actor: record.actor,
                    context: record.context,
                    ..AuditEntryOptions::default()
                },
            )?;
            active.set(A::id_column(), record.id.into());
            active.set(A::created_at_column(), record.at.into());
            active.set(A::updated_at_column(), record.at.into());
            active.insert(transaction).await?;
            Ok(())
        })
    }

    fn history<'a>(
        &'a self,
        db: &'a DatabaseConnection,
        entity: &'a str,
        entity_id: &'a str,
        limit: u64,
    ) -> BoxFuture<'a, Result<Vec<AdminAuditEntry>, DbErr>> {
        Box::pin(async move {
            let rows: Vec<A::Model> = A::find()
                .filter(of_row::<A>(entity, entity_id))
                .order_by_desc(A::created_at_column())
                .limit(limit)
                .all(db)
                .await?;
            Ok(rows.iter().map(read::<A>).collect())
        })
    }

    fn entry<'a>(
        &'a self,
        db: &'a DatabaseConnection,
        id: Uuid,
        entity: &'a str,
        entity_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<AdminAuditEntry>, DbErr>> {
        Box::pin(async move {
            let found: Option<A::Model> = A::find()
                .filter(of_row::<A>(entity, entity_id))
                .filter(A::id_column().eq(id))
                .one(db)
                .await?;
            Ok(found.as_ref().map(read::<A>))
        })
    }
}

/// The audit table an admin's detail page reads its timeline from:
/// Python's `AdminModel(audit_model=...)`.
///
/// ```
/// mod audit_log {
///     use sea_orm::entity::prelude::*;
///
///     #[tempest_rust_sdk::db::model(name = "AuditLogModel", audit_log)]
///     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
///     #[sea_orm(table_name = "audit_log")]
///     pub struct Model {}
///
///     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
///     pub enum Relation {}
/// }
///
/// use tempest_rust_sdk::admin::AdminAuditLog;
///
/// fn main() {
///     let audit = AdminAuditLog::new::<audit_log::Entity>();
///     assert_eq!(audit.model_name(), "AuditLogModel");
/// }
/// ```
#[derive(Clone)]
pub struct AdminAuditLog(Arc<dyn AuditTable>);

impl fmt::Debug for AdminAuditLog {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_tuple("AdminAuditLog")
            .field(&self.0.model_name())
            .finish()
    }
}

impl AdminAuditLog {
    /// The handle over the audit table `A` (`#[model(..., audit_log)]`).
    #[must_use]
    pub fn new<A>() -> Self
    where
        A: BaseAuditLogModel,
        A::Model: IntoActiveModel<A::ActiveModel> + Send + Sync,
        A::ActiveModel: ActiveModelTrait<Entity = A> + ActiveModelBehavior + Send,
    {
        Self(Arc::new(Table::<A>(PhantomData)))
    }

    /// The audit table's `MODEL_NAME`.
    #[must_use]
    pub fn model_name(&self) -> &'static str {
        self.0.model_name()
    }

    /// Write `record` inside `transaction`.
    ///
    /// # Errors
    ///
    /// The refusal of the entry (a column the table lacks) or the
    /// database error of the insert.
    pub async fn record(
        &self,
        transaction: &DatabaseTransaction,
        record: AdminAuditRecord,
    ) -> Result<(), AppError> {
        self.0.record(transaction, record).await
    }

    /// The newest `limit` entries of one row, newest first.
    ///
    /// # Errors
    ///
    /// The database error of the query.
    pub async fn history(
        &self,
        db: &DatabaseConnection,
        entity: &str,
        entity_id: &str,
        limit: u64,
    ) -> Result<Vec<AdminAuditEntry>, DbErr> {
        self.0.history(db, entity, entity_id, limit).await
    }

    /// The entry `id` of one row, `None` when it is not that row's.
    ///
    /// # Errors
    ///
    /// The database error of the query.
    pub async fn entry(
        &self,
        db: &DatabaseConnection,
        id: Uuid,
        entity: &str,
        entity_id: &str,
    ) -> Result<Option<AdminAuditEntry>, DbErr> {
        self.0.entry(db, id, entity, entity_id).await
    }
}
