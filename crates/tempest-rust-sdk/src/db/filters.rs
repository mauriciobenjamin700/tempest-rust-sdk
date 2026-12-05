//! Filter dictionaries: the conventions of the Python `filters=` argument.
//!
//! A filter is a JSON object, the shape
//! [`PaginationFilter::get_conditions`](crate::PaginationFilter::get_conditions)
//! returns. Each key is a column name, optionally followed by
//! `__<operator>`; each value is what the column is compared with.

use std::str::FromStr;

use sea_orm::sea_query::{Condition, Expr, ExprTrait, Func, LikeExpr};
use sea_orm::{ColumnTrait, ColumnType, EntityTrait, IdenStatic, Iterable};
use serde_json::{Map, Value};

use crate::db::model::TempestModel;
use crate::db::values::{bind, is_temporal, strict_date};
use crate::exceptions::{AppError, InvalidFilterValueException, UnknownFilterKeyException};
use crate::python;

/// A filter dictionary: column (and operator) to value, `AND`ed together.
pub type Filters = Map<String, Value>;

/// The comparison suffixes.
///
/// Ported from `tempest_fastapi_sdk`'s `COMPARISON_OPS`.
pub const COMPARISON_OPERATORS: [&str; 5] = ["gt", "gte", "lt", "lte", "ne"];

/// Every suffix a filter key may carry.
///
/// Ported from `tempest_fastapi_sdk`'s `FILTER_OPERATORS`.
pub const FILTER_OPERATORS: [&str; 17] = [
    "gt",
    "gte",
    "lt",
    "lte",
    "ne",
    "in",
    "notin",
    "not_in",
    "between",
    "iexact",
    "like",
    "ilike",
    "isnull",
    "contains",
    "icontains",
    "startswith",
    "endswith",
];

/// Escape the `LIKE` wildcards of `value` so it matches literally.
///
/// Backslash first, then `%` and `_`, each prefixed with `\`.
#[must_use]
pub fn escape_like(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

/// Split a filter key into its column and operator.
///
/// `"user_id"` is `(Column::UserId, None)`; `"user_id__gte"` is
/// `(Column::UserId, Some("gte"))`. Only the field name in `snake_case`
/// is accepted, as Python only accepts the attribute name.
///
/// # Errors
///
/// [`UnknownFilterKeyException`] naming the whole key when the column is
/// not one of `E`'s or the suffix is not in [`FILTER_OPERATORS`].
pub fn resolve_filter_key<E: EntityTrait>(
    field: &str,
) -> Result<(E::Column, Option<&str>), UnknownFilterKeyException> {
    let unknown = || UnknownFilterKeyException {
        filter_key: field.to_owned(),
    };
    let (base, operator) = match field.rsplit_once("__") {
        Some((base, operator)) => {
            if !FILTER_OPERATORS.contains(&operator) {
                return Err(unknown());
            }
            (base, Some(operator))
        }
        None => (field, None),
    };
    if base.chars().any(char::is_uppercase) {
        return Err(unknown());
    }
    let column: E::Column = E::Column::from_str(base).map_err(|_| unknown())?;
    Ok((column, operator))
}

/// The column as an expression qualified by its table.
fn column_expr<E: EntityTrait>(column: E::Column) -> Expr {
    Expr::col((E::default(), column))
}

/// `lower(column) LIKE lower(pattern)`, with `\` as escape when asked.
///
/// The portable reading of SQLAlchemy's `ilike`, which compiles to this
/// on SQLite. On PostgreSQL SQLAlchemy writes `ILIKE`; the rows matched
/// are the same.
fn ilike<E: EntityTrait>(column: E::Column, pattern: &str, escaped: bool) -> Expr {
    let lowered: Expr = Func::lower(column_expr::<E>(column)).into();
    let like: LikeExpr = LikeExpr::new(pattern.to_lowercase());
    lowered.like(if escaped { like.escape('\\') } else { like })
}

/// The members of an `in` family value: the array's items, or the value
/// itself wrapped in a one-item list.
fn members(value: &Value) -> Vec<&Value> {
    match value {
        Value::Array(items) => items.iter().collect(),
        scalar => vec![scalar],
    }
}

/// Bind every member with the column's type.
fn bind_all(
    column_type: &ColumnType,
    field: &str,
    items: &[&Value],
) -> Result<Vec<sea_orm::Value>, AppError> {
    items
        .iter()
        .map(|item| bind(column_type, field, item))
        .collect()
}

/// The clause of a `<column>__<operator>` key with a non-null value.
fn suffix_condition<E: EntityTrait>(
    column: E::Column,
    operator: &str,
    value: &Value,
    field: &str,
) -> Result<Expr, AppError> {
    let column_type: ColumnType = column.def().get_column_type().clone();
    let target: Expr = column_expr::<E>(column);
    let condition: Expr = match operator {
        "gt" => target.gt(bind(&column_type, field, value)?),
        "gte" => target.gte(bind(&column_type, field, value)?),
        "lt" => target.lt(bind(&column_type, field, value)?),
        "lte" => target.lte(bind(&column_type, field, value)?),
        "ne" => target.ne(bind(&column_type, field, value)?),
        "in" => target.is_in(bind_all(&column_type, field, &members(value))?),
        "notin" | "not_in" => target.is_not_in(bind_all(&column_type, field, &members(value))?),
        "between" => match value {
            Value::Array(pair) if pair.len() == 2 => target.between(
                bind(&column_type, field, &pair[0])?,
                bind(&column_type, field, &pair[1])?,
            ),
            _ => return Err(InvalidFilterValueException::new(field, value).into()),
        },
        "iexact" => Expr::from(Func::lower(target)).eq(Func::lower(Expr::val(bind(
            &column_type,
            field,
            value,
        )?))),
        "like" => target.like(python::str_value(value)),
        "ilike" => ilike::<E>(column, &python::str_value(value), false),
        "contains" | "icontains" => ilike::<E>(
            column,
            &format!("%{}%", escape_like(&python::str_value(value))),
            true,
        ),
        "startswith" => ilike::<E>(
            column,
            &format!("{}%", escape_like(&python::str_value(value))),
            true,
        ),
        "endswith" => ilike::<E>(
            column,
            &format!("%{}", escape_like(&python::str_value(value))),
            true,
        ),
        _ => {
            return Err(UnknownFilterKeyException {
                filter_key: field.to_owned(),
            }
            .into());
        }
    };
    Ok(condition)
}

/// `date(column)`, the whole-day reading of a timestamp.
fn date_of<E: EntityTrait>(column: E::Column) -> Expr {
    Func::cust("date").arg(column_expr::<E>(column)).into()
}

/// Build one `WHERE` condition from a key and its value.
///
/// The conventions of Python's `build_filter_condition`:
///
/// - `<column>__<op>`: `gt` / `gte` / `lt` / `lte` / `ne`; `in` / `notin` /
///   `not_in` (a scalar is wrapped in a one-item list); `between` (an
///   ordered `[lo, hi]` array); `iexact`; `like` / `ilike` (raw pattern);
///   `isnull` (`IS NULL` when truthy, `IS NOT NULL` when falsy);
///   `contains` / `icontains` / `startswith` / `endswith`
///   (case-insensitive, the value escaped).
/// - `null` on a bare column is `IS NULL`; on `__ne`, `IS NOT NULL`.
/// - the key `name` with a string is a case-insensitive substring match.
/// - a boolean is `IS`.
/// - a `YYYY-MM-DD` string on a date or timestamp column matches the
///   whole day, `date(column) = value`.
/// - an array is `IN`; anything else is equality.
///
/// `null` on an operator that cannot express it (`__gt`, `__in`, …)
/// drops the condition and logs a warning naming the key, as Python's
/// `DroppedFilterWarning`: `Ok(None)`.
///
/// # Errors
///
/// [`UnknownFilterKeyException`] for an unknown column or operator;
/// [`InvalidFilterValueException`] for a value its operator or column
/// cannot take.
pub fn build_filter_condition<E: EntityTrait>(
    field: &str,
    value: &Value,
) -> Result<Option<Expr>, AppError> {
    let (column, operator) = resolve_filter_key::<E>(field)?;
    let target: Expr = column_expr::<E>(column);
    let Some(operator) = operator else {
        let column_type: ColumnType = column.def().get_column_type().clone();
        let condition: Expr = match value {
            Value::Null => target.is_null(),
            Value::String(text) if field == "name" => {
                ilike::<E>(column, &format!("%{}%", escape_like(text)), true)
            }
            Value::Bool(flag) => target.is(*flag),
            Value::String(_) if is_temporal(&column_type) && strict_date(value).is_some() => {
                date_of::<E>(column).eq(strict_date(value))
            }
            Value::Array(items) => {
                let refs: Vec<&Value> = items.iter().collect();
                target.is_in(bind_all(&column_type, field, &refs)?)
            }
            scalar => target.eq(bind(&column_type, field, scalar)?),
        };
        return Ok(Some(condition));
    };
    if operator == "isnull" {
        return Ok(Some(if python::is_truthy(value) {
            target.is_null()
        } else {
            target.is_not_null()
        }));
    }
    if value.is_null() {
        if operator == "ne" {
            return Ok(Some(target.is_not_null()));
        }
        let base: &str = field.rsplit_once("__").map_or(field, |(base, _)| base);
        tracing::warn!(
            filter = field,
            "filter {} was given None, which has no meaning for the {} operator, so the \
             condition is dropped and the query returns MORE rows than intended. Use \
             {{'{base}__isnull': True}} to match NULL, or leave the key out.",
            python::repr_str(field),
            python::repr_str(operator),
        );
        return Ok(None);
    }
    suffix_condition::<E>(column, operator, value, field).map(Some)
}

/// The column the `start_in` / `end_in` range applies to: `date` when the
/// model has one, else `created_at`.
fn range_column<E: TempestModel>() -> E::Column {
    E::Column::iter()
        .find(|column| column.as_str() == "date")
        .unwrap_or_else(E::created_at_column)
}

/// The `AND` of every condition in `filters`, as the repository applies
/// them.
///
/// On top of [`build_filter_condition`], the keys `start_in` and `end_in`
/// with a `YYYY-MM-DD` value bound the whole-day range of the `date`
/// column, or of `created_at` when there is none; a `null` there means
/// "no bound on this side".
///
/// # Errors
///
/// The errors of [`build_filter_condition`], for the first key that fails.
pub fn filters_condition<E: TempestModel>(filters: &Filters) -> Result<Condition, AppError> {
    let mut condition: Condition = Condition::all();
    for (field, value) in filters {
        if matches!(field.as_str(), "start_in" | "end_in") {
            if value.is_null() {
                continue;
            }
            if let Some(day) = strict_date(value) {
                let bound: Expr = date_of::<E>(range_column::<E>());
                condition = condition.add(if field == "start_in" {
                    bound.gte(day)
                } else {
                    bound.lte(day)
                });
                continue;
            }
        }
        if let Some(clause) = build_filter_condition::<E>(field, value)? {
            condition = condition.add(clause);
        }
    }
    Ok(condition)
}

#[cfg(test)]
mod tests {
    use super::escape_like;

    #[test]
    fn escape_like_escapes_the_backslash_first() {
        assert_eq!(escape_like(r"50%_off\"), r"50\%\_off\\");
    }
}
