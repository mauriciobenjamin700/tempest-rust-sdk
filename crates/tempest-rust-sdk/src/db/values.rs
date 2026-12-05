//! JSON filter values bound with the type of their column.

use chrono::{NaiveDate, NaiveTime};
use sea_orm::sea_query::ColumnType;
use serde_json::Value as Json;

use crate::exceptions::{AppError, InvalidFilterValueException};
use crate::schemas::parse_utc;

/// Parse `YYYY-MM-DD` and nothing else: the text form of a Python `date`.
pub(crate) fn strict_date(value: &Json) -> Option<NaiveDate> {
    let text: &str = value.as_str()?;
    if text.len() != 10 {
        return None;
    }
    NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()
}

/// Whether the column holds a date or a timestamp.
pub(crate) fn is_temporal(column_type: &ColumnType) -> bool {
    matches!(
        column_type,
        ColumnType::Date
            | ColumnType::DateTime
            | ColumnType::Timestamp
            | ColumnType::TimestampWithTimeZone
    )
}

/// Bind `value` with the type of a column of `column_type`.
///
/// A value that cannot be read as the column type is refused as
/// [`InvalidFilterValueException`]: Python leaves the comparison to the
/// database, which answers no rows on SQLite and a 500 on PostgreSQL.
pub(crate) fn bind(
    column_type: &ColumnType,
    field: &str,
    value: &Json,
) -> Result<sea_orm::Value, AppError> {
    let refuse = || AppError::from(InvalidFilterValueException::new(field, value));
    let bound: Option<sea_orm::Value> = match (column_type, value) {
        (ColumnType::Json | ColumnType::JsonBinary, other) => Some(other.clone().into()),
        (
            ColumnType::TinyInteger
            | ColumnType::SmallInteger
            | ColumnType::Integer
            | ColumnType::BigInteger
            | ColumnType::TinyUnsigned
            | ColumnType::SmallUnsigned
            | ColumnType::Unsigned
            | ColumnType::BigUnsigned
            | ColumnType::Year,
            Json::Number(number),
        ) => number
            .as_i64()
            .map(sea_orm::Value::from)
            .or_else(|| number.as_f64().map(sea_orm::Value::from)),
        (
            ColumnType::Float | ColumnType::Double | ColumnType::Decimal(_) | ColumnType::Money(_),
            Json::Number(number),
        ) => number.as_f64().map(sea_orm::Value::from),
        (ColumnType::Boolean, Json::Bool(flag)) => Some((*flag).into()),
        (ColumnType::Uuid, Json::String(text)) => {
            uuid::Uuid::parse_str(text).ok().map(sea_orm::Value::from)
        }
        (ColumnType::TimestampWithTimeZone, Json::String(text)) => {
            parse_utc(text).map(sea_orm::Value::from)
        }
        (ColumnType::DateTime | ColumnType::Timestamp, Json::String(text)) => {
            parse_utc(text).map(|parsed| sea_orm::Value::from(parsed.naive_utc()))
        }
        (ColumnType::Date, Json::String(_)) => strict_date(value).map(sea_orm::Value::from),
        (ColumnType::Time, Json::String(text)) => NaiveTime::parse_from_str(text, "%H:%M:%S%.f")
            .ok()
            .map(sea_orm::Value::from),
        (
            ColumnType::Char(_)
            | ColumnType::String(_)
            | ColumnType::Text
            | ColumnType::Enum { .. }
            | ColumnType::Custom(_),
            Json::String(text),
        ) => Some(text.clone().into()),
        (ColumnType::Char(_) | ColumnType::String(_) | ColumnType::Text, Json::Number(_)) => {
            Some(value.to_string().into())
        }
        _ => None,
    };
    bound.ok_or_else(refuse)
}
