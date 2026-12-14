//! Column metadata and the conversion between stored values and the
//! typed [`AdminValue`]s the panel works with.

use chrono::Utc;
use sea_orm::Value;
use sea_orm::sea_query::{ColumnType, StringLen};

use super::value::AdminValue;

/// What a column holds, as Python's `column.type.python_type` tells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColumnKind {
    /// `bool`.
    Bool,
    /// `int`.
    Int,
    /// `float`.
    Float,
    /// `str`, with the declared length (`None` for unbounded).
    Text(Option<u32>),
    /// `uuid.UUID`.
    Uuid,
    /// `datetime.datetime`.
    DateTime,
    /// `datetime.date`.
    Date,
    /// `datetime.time`.
    Time,
    /// A `JSON` column.
    Json,
    /// Anything else, edited as text.
    Other,
}

impl ColumnKind {
    pub(crate) fn of(column_type: &ColumnType) -> Self {
        match column_type {
            ColumnType::Boolean => Self::Bool,
            ColumnType::TinyInteger
            | ColumnType::SmallInteger
            | ColumnType::Integer
            | ColumnType::BigInteger
            | ColumnType::TinyUnsigned
            | ColumnType::SmallUnsigned
            | ColumnType::Unsigned
            | ColumnType::BigUnsigned => Self::Int,
            ColumnType::Float | ColumnType::Double | ColumnType::Decimal(_) => Self::Float,
            ColumnType::String(StringLen::N(length)) => Self::Text(Some(*length)),
            ColumnType::Char(length) => Self::Text(*length),
            ColumnType::String(_) | ColumnType::Text => Self::Text(None),
            ColumnType::Uuid => Self::Uuid,
            ColumnType::DateTime | ColumnType::Timestamp | ColumnType::TimestampWithTimeZone => {
                Self::DateTime
            }
            ColumnType::Date => Self::Date,
            ColumnType::Time => Self::Time,
            ColumnType::Json | ColumnType::JsonBinary => Self::Json,
            _ => Self::Other,
        }
    }
}

/// The table and column a foreign-key column references.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminForeignKey {
    /// The referenced table name, which is also the target admin's slug.
    pub table: String,
    /// The referenced column name.
    pub column: String,
}

/// One column as the panel sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminColumn {
    /// The attribute name.
    pub name: String,
    /// What it holds.
    pub kind: ColumnKind,
    /// Whether it accepts `NULL`.
    pub nullable: bool,
    /// Whether the model fills it when left out.
    pub has_default: bool,
    /// The first foreign key declared on this column, if any.
    pub foreign_key: Option<AdminForeignKey>,
    /// Whether the column is `unique`: a copy of a row leaves it blank.
    pub unique: bool,
}

impl AdminColumn {
    /// Python's `_is_optional`: nullable or defaulted.
    #[must_use]
    pub const fn is_optional(&self) -> bool {
        self.nullable || self.has_default
    }
}

/// Read a stored value as the Python attribute holds it.
pub(crate) fn admin_value(value: Value) -> AdminValue {
    match value {
        Value::Bool(Some(flag)) => AdminValue::Bool(flag),
        Value::TinyInt(Some(number)) => AdminValue::Int(number.into()),
        Value::SmallInt(Some(number)) => AdminValue::Int(number.into()),
        Value::Int(Some(number)) => AdminValue::Int(number.into()),
        Value::BigInt(Some(number)) => AdminValue::Int(number),
        Value::TinyUnsigned(Some(number)) => AdminValue::Int(number.into()),
        Value::SmallUnsigned(Some(number)) => AdminValue::Int(number.into()),
        Value::Unsigned(Some(number)) => AdminValue::Int(number.into()),
        Value::BigUnsigned(Some(number)) => {
            i64::try_from(number).map_or(AdminValue::Text(number.to_string()), AdminValue::Int)
        }
        Value::Float(Some(number)) => AdminValue::Float(number.into()),
        Value::Double(Some(number)) => AdminValue::Float(number),
        Value::String(Some(text)) => AdminValue::Text(text),
        Value::Char(Some(character)) => AdminValue::Text(character.to_string()),
        Value::Uuid(Some(id)) => AdminValue::Uuid(id),
        Value::Json(Some(document)) if !document.is_null() => AdminValue::Json(*document),
        Value::ChronoDate(Some(day)) => AdminValue::Date(day),
        Value::ChronoTime(Some(time)) => AdminValue::Time(time),
        Value::ChronoDateTime(Some(naive)) => AdminValue::DateTime(naive.and_utc()),
        Value::ChronoDateTimeUtc(Some(instant)) => AdminValue::DateTime(instant),
        Value::ChronoDateTimeWithTimeZone(Some(instant)) => {
            AdminValue::DateTime(instant.with_timezone(&Utc))
        }
        Value::ChronoDateTimeLocal(Some(instant)) => {
            AdminValue::DateTime(instant.with_timezone(&Utc))
        }
        _ => AdminValue::None,
    }
}

/// The `SeaORM` values `value` may bind as, most likely first: the field
/// type decides which one [`ActiveModelTrait::try_set`] takes.
///
/// `None` in a JSON column is the JSON `null`, not SQL `NULL`, as
/// SQLAlchemy's `JSON` stores it by default (`none_as_null=False`); a
/// stored JSON `null` reads back as `None`.
pub(crate) fn candidates(value: &AdminValue, kind: ColumnKind) -> Vec<Value> {
    match value {
        AdminValue::None => match kind {
            ColumnKind::Bool => vec![Value::Bool(None)],
            ColumnKind::Int => vec![
                Value::Int(None),
                Value::BigInt(None),
                Value::SmallInt(None),
                Value::TinyInt(None),
                Value::Unsigned(None),
                Value::BigUnsigned(None),
            ],
            ColumnKind::Float => vec![Value::Double(None), Value::Float(None)],
            ColumnKind::Uuid => vec![Value::Uuid(None)],
            ColumnKind::DateTime => vec![
                Value::ChronoDateTimeUtc(None),
                Value::ChronoDateTimeWithTimeZone(None),
                Value::ChronoDateTime(None),
            ],
            ColumnKind::Date => vec![Value::ChronoDate(None)],
            ColumnKind::Time => vec![Value::ChronoTime(None)],
            ColumnKind::Json => vec![
                Value::Json(Some(Box::new(serde_json::Value::Null))),
                Value::Json(None),
            ],
            ColumnKind::Text(_) | ColumnKind::Other => vec![Value::String(None)],
        },
        AdminValue::Bool(flag) => vec![Value::Bool(Some(*flag))],
        AdminValue::Int(number) => {
            let mut values: Vec<Value> = vec![Value::BigInt(Some(*number))];
            if let Ok(small) = i32::try_from(*number) {
                values.push(Value::Int(Some(small)));
            }
            if let Ok(small) = i16::try_from(*number) {
                values.push(Value::SmallInt(Some(small)));
            }
            if let Ok(unsigned) = u32::try_from(*number) {
                values.push(Value::Unsigned(Some(unsigned)));
            }
            if let Ok(unsigned) = u64::try_from(*number) {
                values.push(Value::BigUnsigned(Some(unsigned)));
            }
            #[expect(
                clippy::cast_precision_loss,
                reason = "Python stores an int in a float column as is"
            )]
            values.push(Value::Double(Some(*number as f64)));
            values
        }
        AdminValue::Float(number) => {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "a REAL column narrows as SQLAlchemy does"
            )]
            let narrow: f32 = *number as f32;
            vec![Value::Double(Some(*number)), Value::Float(Some(narrow))]
        }
        AdminValue::Text(text) => vec![Value::String(Some(text.clone()))],
        AdminValue::Uuid(id) => vec![Value::Uuid(Some(*id)), Value::String(Some(id.to_string()))],
        AdminValue::DateTime(instant) => vec![
            Value::ChronoDateTimeUtc(Some(*instant)),
            Value::ChronoDateTimeWithTimeZone(Some(instant.fixed_offset())),
            Value::ChronoDateTime(Some(instant.naive_utc())),
        ],
        AdminValue::Date(day) => vec![Value::ChronoDate(Some(*day))],
        AdminValue::Time(time) => vec![Value::ChronoTime(Some(*time))],
        AdminValue::Json(document) => vec![Value::Json(Some(Box::new(document.clone())))],
    }
}
