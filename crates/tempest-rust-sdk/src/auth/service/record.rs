//! Reading the columns `BaseUserModel` guarantees off any user row.

use chrono::{DateTime, Utc};
use sea_orm::sea_query::ValueType;
use sea_orm::{EntityTrait, Iterable, ModelTrait};
use uuid::Uuid;

use crate::db::BaseUserModel;

/// The value of `column`, or `None` when it is `NULL` or of another type.
fn read<U: BaseUserModel, T: ValueType>(model: &U::Model, column: U::Column) -> Option<T> {
    T::try_from(model.get(column)).ok()
}

/// The column of `U` named `name`, when there is one.
pub(super) fn column_named<U: EntityTrait>(name: &str) -> Option<U::Column> {
    U::Column::iter().find(|column| sea_orm::IdenStatic::as_str(column) == name)
}

/// The id of a user row.
#[must_use]
pub fn user_id<U: BaseUserModel>(model: &U::Model) -> Uuid {
    read::<U, Uuid>(model, U::id_column()).unwrap_or_default()
}

/// The e-mail of a user row.
#[must_use]
pub fn user_email<U: BaseUserModel>(model: &U::Model) -> String {
    read::<U, String>(model, U::email_column()).unwrap_or_default()
}

/// Whether a user row is active.
#[must_use]
pub fn user_is_active<U: BaseUserModel>(model: &U::Model) -> bool {
    read::<U, bool>(model, U::is_active_column()).unwrap_or(false)
}

/// Whether a user row reaches the admin site.
#[must_use]
pub fn user_is_admin<U: BaseUserModel>(model: &U::Model) -> bool {
    read::<U, bool>(model, U::is_admin_column()).unwrap_or(false)
}

/// The text of an optional column (`name`, `locale`), when `U` has it and
/// it is set: Python's `getattr(user, name, None)`.
#[must_use]
pub fn user_text_column<U: BaseUserModel>(model: &U::Model, name: &str) -> Option<String> {
    column_named::<U>(name).and_then(|column| read::<U, String>(model, column))
}

/// The hash stored for the user's password.
pub(super) fn user_hashed_password<U: BaseUserModel>(model: &U::Model) -> String {
    read::<U, String>(model, U::hashed_password_column()).unwrap_or_default()
}

/// A timestamp column of a user row.
pub(super) fn user_datetime<U: BaseUserModel>(
    model: &U::Model,
    column: U::Column,
) -> Option<DateTime<Utc>> {
    read::<U, DateTime<Utc>>(model, column)
}
