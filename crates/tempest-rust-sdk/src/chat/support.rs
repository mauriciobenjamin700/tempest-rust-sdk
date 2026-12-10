//! The helpers the chat service shares: Python's exceptions, filter
//! values and row writes.

use chrono::{DateTime, Utc};
use sea_orm::{ActiveModelTrait, IntoActiveModel};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::chat::constants::ParticipantRoleEnum;
use crate::chat::models::{MessageRow, ParticipantRow};
use crate::chat::schemas::ParticipantResponseSchema;
use crate::db::TempestModel;
use crate::db::model::set_column;
use crate::exceptions::{AppError, ForbiddenException, NotFoundException, ValidationException};
use crate::schemas::format_utc;

/// A `422` with Python's message, field and details.
pub(crate) fn invalid(message: &str, field: Option<&str>, details: Map<String, Value>) -> AppError {
    ValidationException {
        message: Some(message.to_owned()),
        field: field.map(str::to_owned),
        details,
        ..ValidationException::default()
    }
    .into()
}

/// A `403` with Python's message and details.
pub(crate) fn forbidden(message: &str, details: Map<String, Value>) -> AppError {
    ForbiddenException {
        message: Some(message.to_owned()),
        details,
        ..ForbiddenException::default()
    }
    .into()
}

/// A `404` with Python's message, field and details.
pub(crate) fn missing(message: &str, field: Option<&str>, details: Map<String, Value>) -> AppError {
    NotFoundException {
        message: Some(message.to_owned()),
        field: field.map(str::to_owned),
        details,
        ..NotFoundException::default()
    }
    .into()
}

/// A details or filters object from `pairs`.
pub(crate) fn object<const N: usize>(pairs: [(&str, Value); N]) -> Map<String, Value> {
    pairs
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}

/// An id as a filter or details value.
pub(crate) fn id(value: Uuid) -> Value {
    json!(value.to_string())
}

/// Ids as an `IN` filter value.
pub(crate) fn ids(values: &[Uuid]) -> Value {
    Value::Array(values.iter().map(|value| id(*value)).collect())
}

/// A timestamp as a filter value.
pub(crate) fn time(value: DateTime<Utc>) -> Value {
    json!(format_utc(&value))
}

/// `values` sorted by their text form, as Python's `sorted(..., key=str)`.
pub(crate) fn sorted_by_text(values: impl IntoIterator<Item = Uuid>) -> Vec<Uuid> {
    let mut values: Vec<Uuid> = values.into_iter().collect();
    values.sort_by_key(ToString::to_string);
    values.dedup();
    values
}

/// A new row of `E` with `columns` set.
pub(crate) fn fresh<E: TempestModel>(columns: Vec<(&str, sea_orm::Value)>) -> E::ActiveModel {
    let mut active: E::ActiveModel = E::ActiveModel::default();
    for (name, value) in columns {
        set_column::<E, _>(&mut active, name, value);
    }
    active
}

/// `model` with `columns` changed, ready for `update`.
pub(crate) fn changed<E>(model: &E::Model, columns: Vec<(&str, sea_orm::Value)>) -> E::ActiveModel
where
    E: TempestModel,
    E::Model: IntoActiveModel<E::ActiveModel>,
{
    let mut active: E::ActiveModel = model.clone().into_active_model();
    for (name, value) in columns {
        set_column::<E, _>(&mut active, name, value);
    }
    active
}

/// The role stored on `row`, or a `500` for a value the enum lacks.
pub(crate) fn role_of(row: &ParticipantRow) -> Result<ParticipantRoleEnum, AppError> {
    ParticipantRoleEnum::from_value(&row.role).ok_or_else(|| stored("role", &row.role))
}

/// The `500` of a stored enum value the enum lacks, as Pydantic's
/// validation error is in Python.
pub(crate) fn stored(column: &str, value: &str) -> AppError {
    tracing::error!(column, value, "chat row holds an unknown enum value");
    AppError::default()
}

/// Whether the membership `membership` may read `message`: an active
/// membership whose history window starts at or before it.
pub(crate) fn can_see(membership: Option<&ParticipantRow>, message: &MessageRow) -> bool {
    let Some(membership) = membership else {
        return false;
    };
    membership.left_at.is_none()
        && membership
            .history_from
            .is_none_or(|history_from| message.created_at >= history_from)
}

/// A membership as the API returns it.
pub(crate) fn participant_response(
    row: &ParticipantRow,
) -> Result<ParticipantResponseSchema, AppError> {
    Ok(ParticipantResponseSchema {
        user_id: row.user_id,
        role: role_of(row)?,
        joined_at: row.joined_at,
        left_at: row.left_at,
        is_pinned: row.is_pinned,
        is_archived: row.is_archived,
        muted_until: row.muted_until,
        last_read_at: row.last_read_at,
    })
}

/// `update` `model` with `columns`, or keep it when nothing changed: a
/// clean Python object commits no `UPDATE`.
pub(crate) async fn save<E, C>(
    repository: &crate::db::repository::BaseRepository<'_, E, C>,
    model: &E::Model,
    columns: Vec<(&str, sea_orm::Value)>,
) -> Result<E::Model, AppError>
where
    E: crate::chat::models::ChatTable,
    C: sea_orm::ConnectionTrait
        + sea_orm::TransactionTrait<Transaction = sea_orm::DatabaseTransaction>,
{
    if columns.is_empty() {
        return Ok(model.clone());
    }
    repository.update(changed::<E>(model, columns)).await
}
