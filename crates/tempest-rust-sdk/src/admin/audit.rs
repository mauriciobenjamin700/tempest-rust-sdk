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
    ColumnTrait, DatabaseConnection, DbErr, EntityTrait, Iterable, QueryFilter, QueryOrder,
    QuerySelect,
};
use serde_json::{Map, Value as Json};
use uuid::Uuid;

use crate::core::BoxFuture;
use crate::db::{BaseAuditLogModel, snapshot_model};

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

/// An audit table the admin reads, behind a type-erased handle.
trait AuditTable: Send + Sync {
    fn model_name(&self) -> &'static str;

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
    A::Model: Send + Sync,
{
    fn model_name(&self) -> &'static str {
        A::MODEL_NAME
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
        A::Model: Send + Sync,
    {
        Self(Arc::new(Table::<A>(PhantomData)))
    }

    /// The audit table's `MODEL_NAME`.
    #[must_use]
    pub fn model_name(&self) -> &'static str {
        self.0.model_name()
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
