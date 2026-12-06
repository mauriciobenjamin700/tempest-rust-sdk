//! The columns every model shares: the port of `BaseModel` and its mixins.

use chrono::{DateTime, Timelike, Utc};
use sea_orm::{ActiveModelTrait, ActiveValue, EntityTrait, Value};
use uuid::Uuid;

/// The type of a model's `id` column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrimaryKeyKind {
    /// A UUID generated on insert, as `UUIDPrimaryKeyMixin`.
    Uuid,
    /// An auto-incremented integer, as `IntegerPrimaryKeyMixin`.
    Integer,
}

/// An entity with the columns of the Python `BaseModel`.
///
/// Implemented by `#[tempest_rust_sdk::model]`; the repository reads the
/// shared columns through it.
pub trait TempestModel: EntityTrait {
    /// The Python class name, carried by messages such as
    /// `"ProductModel not found"`.
    const MODEL_NAME: &'static str;
    /// The type of the `id` column.
    const PRIMARY_KEY: PrimaryKeyKind;
    /// Columns a text search may never name, on top of
    /// `hashed_password`: the port of `__secret_columns__`.
    const SECRET_COLUMNS: &'static [&'static str] = &[];
    /// Columns an audit entry records as changed but never by value: the
    /// port of `__audit_redact__`, set by `#[model(audit_redact = [...])]`.
    const AUDIT_REDACT: &'static [&'static str] = &[];
    /// The column names in the order Python's mapper lists them
    /// (`inspect(model).mapper.column_attrs`): the model's own columns,
    /// then `BaseUserModel`'s, `BaseModel`'s and `MFAMixin`'s. The admin
    /// lists and edits columns in this order. Empty means the `SeaORM`
    /// declaration order.
    const COLUMN_ORDER: &'static [&'static str] = &[];

    /// The `id` column.
    fn id_column() -> Self::Column;
    /// The `is_active` column.
    fn is_active_column() -> Self::Column;
    /// The `created_at` column.
    fn created_at_column() -> Self::Column;
    /// The `updated_at` column.
    fn updated_at_column() -> Self::Column;
    /// The `deleted_at` column, when the model is declared `soft_delete`.
    fn deleted_at_column() -> Option<Self::Column>;
}

/// The current UTC time at microsecond precision, the precision Python's
/// `datetime` and Pydantic's serialization keep.
#[must_use]
pub fn utc_now() -> DateTime<Utc> {
    let now: DateTime<Utc> = Utc::now();
    now.with_nanosecond(now.nanosecond() / 1_000 * 1_000)
        .unwrap_or(now)
}

/// Fill the column defaults the Python mixins fill.
///
/// On insert, every one of `id` (UUID models), `is_active` (`true`),
/// `created_at` and `updated_at` left unset gets its default; the two
/// timestamps share one instant. On update, `updated_at` becomes now
/// unless the caller set it, as SQLAlchemy's `onupdate`. The generated
/// `ActiveModelBehavior::before_save` calls this; with
/// `#[model(custom_behavior)]`, call it from your own `before_save`.
#[must_use]
pub fn stamp<E, A>(mut active: A, insert: bool) -> A
where
    E: TempestModel,
    A: ActiveModelTrait<Entity = E>,
{
    let now: DateTime<Utc> = utc_now();
    let set_if_unset = |active: &mut A, column: E::Column, value: Value| {
        if active.get(column).is_not_set() {
            active.set(column, value);
        }
    };
    if insert {
        if E::PRIMARY_KEY == PrimaryKeyKind::Uuid {
            set_if_unset(&mut active, E::id_column(), Uuid::new_v4().into());
        }
        set_if_unset(&mut active, E::is_active_column(), true.into());
        set_if_unset(&mut active, E::created_at_column(), now.into());
        set_if_unset(&mut active, E::updated_at_column(), now.into());
    } else if !matches!(active.get(E::updated_at_column()), ActiveValue::Set(_)) {
        active.set(E::updated_at_column(), now.into());
    }
    active
}

/// The value of the column of `E` named `name`, or `None` when `E` has no
/// such column, the value is `NULL` or it is of another type.
pub(crate) fn read_column<E: EntityTrait, T: sea_orm::sea_query::ValueType>(
    model: &E::Model,
    name: &str,
) -> Option<T> {
    use sea_orm::ModelTrait;

    let column: E::Column = crate::db::repository::column_named::<E>(name)?;
    T::try_from(model.get(column)).ok()
}

/// Set the column of `E` named `name`. A name `E` does not have is left
/// alone: the SDK tables are declared by `#[model]`, which adds every
/// column these helpers name.
pub(crate) fn set_column<E: EntityTrait, A: ActiveModelTrait<Entity = E>>(
    active: &mut A,
    name: &str,
    value: impl Into<Value>,
) {
    if let Some(column) = crate::db::repository::column_named::<E>(name) {
        active.set(column, value.into());
    }
}
