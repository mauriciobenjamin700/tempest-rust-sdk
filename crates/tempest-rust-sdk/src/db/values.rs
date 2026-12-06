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

/// How [`python_json`] writes a timestamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DatetimeText {
    /// Python's `str()`: a space between date and time (`encode_cursor`).
    Str,
    /// Python's `isoformat()`: a `T` between date and time (the audit
    /// snapshot).
    IsoFormat,
}

/// A timestamp as Python writes it: six fraction digits only when there
/// is a fraction, and the offset when the value carries one.
fn python_datetime(
    naive: chrono::NaiveDateTime,
    offset: Option<&str>,
    style: DatetimeText,
) -> String {
    let pattern: &str = match style {
        DatetimeText::Str => "%Y-%m-%d %H:%M:%S",
        DatetimeText::IsoFormat => "%Y-%m-%dT%H:%M:%S",
    };
    let base: String = naive.format(pattern).to_string();
    let micros: u32 = naive.and_utc().timestamp_subsec_micros();
    let fraction: String = if micros == 0 {
        String::new()
    } else {
        format!(".{micros:06}")
    };
    format!("{base}{fraction}{}", offset.unwrap_or(""))
}

/// A time as Python's `str()` and `isoformat()` write it: six fraction
/// digits only when there is a fraction (`chrono` writes `.250`, Python
/// `.250000`).
fn python_time(time: NaiveTime) -> String {
    use chrono::Timelike;

    let micros: u32 = time.nanosecond() / 1_000;
    let base: String = time.format("%H:%M:%S").to_string();
    if micros == 0 {
        base
    } else {
        format!("{base}.{micros:06}")
    }
}

/// The JSON Python writes for a column value.
///
/// A UUID, a date and a timestamp are text (`str()` for the cursor's
/// `default=str`, `isoformat()` for the audit snapshot); numbers, text,
/// booleans and JSON stay JSON. A cursor written by either SDK reads on
/// the other.
pub(crate) fn python_json(value: &sea_orm::Value, style: DatetimeText) -> Json {
    use sea_orm::Value as V;
    match value {
        V::Bool(Some(flag)) => Json::from(*flag),
        V::TinyInt(Some(number)) => Json::from(*number),
        V::SmallInt(Some(number)) => Json::from(*number),
        V::Int(Some(number)) => Json::from(*number),
        V::BigInt(Some(number)) => Json::from(*number),
        V::TinyUnsigned(Some(number)) => Json::from(*number),
        V::SmallUnsigned(Some(number)) => Json::from(*number),
        V::Unsigned(Some(number)) => Json::from(*number),
        V::BigUnsigned(Some(number)) => Json::from(*number),
        V::Float(Some(number)) => Json::from(*number),
        V::Double(Some(number)) => Json::from(*number),
        V::String(Some(text)) => Json::from(text.as_str()),
        V::Char(Some(character)) => Json::from(character.to_string()),
        V::Uuid(Some(id)) => Json::from(id.hyphenated().to_string()),
        V::ChronoDate(Some(day)) => Json::from(day.format("%Y-%m-%d").to_string()),
        V::ChronoTime(Some(time)) => Json::from(python_time(*time)),
        V::ChronoDateTime(Some(naive)) => Json::from(python_datetime(*naive, None, style)),
        V::ChronoDateTimeUtc(Some(utc)) => {
            Json::from(python_datetime(utc.naive_utc(), Some("+00:00"), style))
        }
        V::Json(Some(json)) => json.as_ref().clone(),
        _ => Json::Null,
    }
}

/// Bind a cursor value read back from JSON: `null` stays `NULL`, which no
/// comparison matches, as in Python.
pub(crate) fn bind_cursor(
    column_type: &ColumnType,
    value: &Json,
) -> Result<sea_orm::Value, AppError> {
    if value.is_null() {
        return Ok(sea_orm::Value::String(None));
    }
    bind(column_type, "cursor", value)
}
