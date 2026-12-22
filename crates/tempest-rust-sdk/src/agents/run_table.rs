//! Runs kept in a table: the database half of Python's `agents.storage`.

use std::fmt;
use std::marker::PhantomData;

use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, DatabaseConnection, DbErr, EntityTrait,
    IntoActiveModel, QueryFilter, QueryOrder, QuerySelect,
};
use serde_json::Value;

use super::schemas::AgentRun;
use super::storage::AgentRunSink;
use crate::core::{BoxError, BoxFuture};
use crate::db::TempestModel;
use crate::db::model::set_column;
use crate::db::repository::column_named;
use crate::exceptions::AppError;

/// What an agent table needs to be written and read: implied wherever an
/// agent marker trait is.
pub trait AgentTable:
    TempestModel<
        Model: IntoActiveModel<<Self as EntityTrait>::ActiveModel> + Send + Sync,
        ActiveModel: Send,
    >
{
}

impl<E> AgentTable for E
where
    E: TempestModel,
    E::Model: IntoActiveModel<E::ActiveModel> + Send + Sync,
    E::ActiveModel: Send,
{
}

/// One agent run, kept for audit: the port of `BaseAgentRunModel`.
///
/// Implemented by `#[model(..., agent_run)]`, which adds `agent`, `goal`,
/// `output`, `stop_reason`, `seconds`, `step_count`, `steps` and
/// `artifact_names`, and the two columns Python v1.0.0 does not have:
/// `run_id` and `owner`, without which nobody can tell whose run a row is.
/// Artifacts are kept by name only: a run table is not a blob store.
pub trait BaseAgentRunModel: AgentTable {}

/// An [`AgentRunSink`] that writes one row per run.
///
/// ```
/// use tempest_rust_sdk::agents::{BaseAgentRunModel, DbAgentRunSink};
/// use sea_orm::DatabaseConnection;
///
/// fn sink<E: BaseAgentRunModel>(db: DatabaseConnection) -> DbAgentRunSink<E> {
///     DbAgentRunSink::new(db)
/// }
/// ```
pub struct DbAgentRunSink<E: BaseAgentRunModel> {
    db: DatabaseConnection,
    model: PhantomData<E>,
}

impl<E: BaseAgentRunModel> Clone for DbAgentRunSink<E> {
    fn clone(&self) -> Self {
        Self::new(self.db.clone())
    }
}

impl<E: BaseAgentRunModel> fmt::Debug for DbAgentRunSink<E> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DbAgentRunSink")
            .field("model", &E::MODEL_NAME)
            .finish_non_exhaustive()
    }
}

/// `text` without the NUL PostgreSQL refuses, which would leave the run out
/// of the audit.
fn storable(text: &str) -> String {
    text.replace('\0', "\u{fffd}")
}

/// [`storable`] in every text of a document, keys included: `jsonb` refuses
/// the NUL too.
fn storable_json(value: Value) -> Value {
    match value {
        Value::String(text) => Value::String(storable(&text)),
        Value::Array(items) => items.into_iter().map(storable_json).collect(),
        Value::Object(entries) => entries
            .into_iter()
            .map(|(key, value)| (storable(&key), storable_json(value)))
            .collect(),
        other => other,
    }
}

impl<E: BaseAgentRunModel> DbAgentRunSink<E> {
    /// A sink over the table of `E`.
    #[must_use]
    pub const fn new(db: DatabaseConnection) -> Self {
        Self {
            db,
            model: PhantomData,
        }
    }

    /// The unsaved row of `run`: Python's `BaseAgentRunModel.from_run`. A NUL
    /// in a text becomes `U+FFFD`: PostgreSQL would refuse the row.
    ///
    /// # Errors
    ///
    /// When a step does not serialize.
    pub fn row_of(run: &AgentRun) -> Result<E::ActiveModel, serde_json::Error> {
        let artifact_names: Value = run
            .artifacts
            .iter()
            .map(|artifact| artifact.name.as_str())
            .collect();
        let mut row: E::ActiveModel = E::ActiveModel::default();
        set_column::<E, _>(&mut row, "agent", run.agent.as_str());
        set_column::<E, _>(&mut row, "goal", storable(&run.goal));
        set_column::<E, _>(&mut row, "output", storable(&run.output));
        set_column::<E, _>(&mut row, "stop_reason", run.stop_reason.value());
        set_column::<E, _>(&mut row, "seconds", run.seconds);
        set_column::<E, _>(
            &mut row,
            "step_count",
            i32::try_from(run.steps.len()).unwrap_or(i32::MAX),
        );
        set_column::<E, _>(
            &mut row,
            "steps",
            storable_json(serde_json::to_value(&run.steps)?),
        );
        set_column::<E, _>(&mut row, "artifact_names", storable_json(artifact_names));
        set_column::<E, _>(&mut row, "run_id", run.run_id.as_str());
        set_column::<E, _>(&mut row, "owner", run.owner.clone());
        Ok(row)
    }

    /// The rows of `owner`, newest first, at most `limit`. `None` is the
    /// runs without an owner, not everybody's.
    ///
    /// # Errors
    ///
    /// When the database fails.
    pub async fn recent_of(
        &self,
        owner: Option<&str>,
        limit: u64,
    ) -> Result<Vec<E::Model>, AppError> {
        let column: E::Column = column_named::<E>("owner")
            .ok_or_else(|| DbErr::Custom(format!("{} has no column owner", E::MODEL_NAME)))?;
        let mine = match owner {
            Some(owner) => column.eq(owner),
            None => column.is_null(),
        };
        Ok(E::find()
            .filter(Condition::all().add(mine))
            .order_by_desc(E::created_at_column())
            .limit(limit)
            .all(&self.db)
            .await?)
    }
}

impl<E: BaseAgentRunModel> AgentRunSink for DbAgentRunSink<E> {
    fn record<'a>(&'a self, run: &'a AgentRun) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async move {
            Self::row_of(run)?.insert(&self.db).await?;
            Ok(())
        })
    }
}
