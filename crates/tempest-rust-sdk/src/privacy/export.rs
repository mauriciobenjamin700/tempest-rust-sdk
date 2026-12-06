//! The queries of a [`SubjectGraph`]: export, count and erase.

use std::collections::BTreeSet;

use indexmap::IndexMap;
use sea_orm::sea_query::{Alias, Asterisk, ColumnType, Condition, Expr, Func, Query};
use sea_orm::{ConnectionTrait, DbErr, QueryResult, TryGetable, Value};
use serde_json::{Map, Value as Json};

use super::graph::{SubjectGraph, SubjectValues, column_of, is_binary};
use super::metadata::{ColumnMetadata, TableMetadata};
use crate::db::values::{DatetimeText, python_json};
use crate::encoding::encode_base64_standard;

/// What [`SubjectGraph::export`] returns: every closure table, in
/// [`tables`](SubjectGraph::tables) order, mapped to the subject's rows.
pub type SubjectExport = IndexMap<String, Vec<Map<String, Json>>>;

/// What [`SubjectGraph::count`] and [`SubjectGraph::erase`] return: every
/// closure table mapped to the subject's row count.
pub type SubjectCounts = IndexMap<String, u64>;

/// Name the count column comes back under.
const COUNT_ALIAS: &str = "subject_count";

impl SubjectGraph {
    /// The closure tables, in [`tables`](Self::tables) order.
    fn ordered(&self) -> impl DoubleEndedIterator<Item = &TableMetadata> {
        self.order.iter().map(|index| &self.metadata[*index])
    }

    /// The subject's condition on a closure table.
    fn where_subject(
        &self,
        table: &TableMetadata,
        subject_id: &Value,
        values: &SubjectValues,
    ) -> Condition {
        self.subject_condition(table, subject_id, &BTreeSet::new(), values)
    }

    /// Read every row of the closure that belongs to one subject.
    ///
    /// Each row is a JSON object of the [`exported_columns`](Self::exported_columns),
    /// converted as Python's `_jsonable`: timestamps, dates and times as ISO
    /// 8601, UUIDs and decimals as text, bytes as base64. A table with no
    /// rows maps to an empty list; an unknown subject yields empty lists
    /// throughout. Run it on the connection or transaction the caller owns.
    ///
    /// # Errors
    ///
    /// The database's error.
    pub async fn export<C: ConnectionTrait>(
        &self,
        connection: &C,
        subject_id: impl Into<Value>,
        values: &SubjectValues,
    ) -> Result<SubjectExport, DbErr> {
        let subject_id: Value = subject_id.into();
        let mut payload: SubjectExport = IndexMap::new();
        for table in self.ordered() {
            let columns: Vec<&ColumnMetadata> = table
                .columns
                .iter()
                .filter(|column| !self.is_secret(table, &column.name))
                .collect();
            let mut statement = Query::select();
            for column in &columns {
                statement.expr(column_of(&table.name, &column.name));
            }
            statement
                .from(Alias::new(&table.name))
                .cond_where(self.where_subject(table, &subject_id, values));
            let mut rows: Vec<Map<String, Json>> = Vec::new();
            for row in connection.query_all(&statement).await? {
                let mut object: Map<String, Json> = Map::new();
                for column in &columns {
                    object.insert(column.name.clone(), read_json(&row, column)?);
                }
                rows.push(object);
            }
            payload.insert(table.name.clone(), rows);
        }
        Ok(payload)
    }

    /// Count one subject's rows per closure table.
    ///
    /// Run it after deleting the root row to prove the erasure reached
    /// every table: every count must be `0`. Pass the same `values` as the
    /// export: without them, a row the subject owns only by value is not
    /// counted, and the proof says `0` with it still stored.
    ///
    /// # Errors
    ///
    /// The database's error.
    pub async fn count<C: ConnectionTrait>(
        &self,
        connection: &C,
        subject_id: impl Into<Value>,
        values: &SubjectValues,
    ) -> Result<SubjectCounts, DbErr> {
        let subject_id: Value = subject_id.into();
        let mut counts: SubjectCounts = IndexMap::new();
        for table in self.ordered() {
            let mut statement = Query::select();
            statement
                .expr_as(Func::count(Expr::col(Asterisk)), Alias::new(COUNT_ALIAS))
                .from(Alias::new(&table.name))
                .cond_where(self.where_subject(table, &subject_id, values));
            let found: i64 = match connection.query_one(&statement).await? {
                Some(row) => row.try_get::<i64>("", COUNT_ALIAS)?,
                None => 0,
            };
            counts.insert(table.name.clone(), u64::try_from(found).unwrap_or(0));
        }
        Ok(counts)
    }

    /// Delete one subject's rows and return the proof.
    ///
    /// Deletes the rows each `value_matches` entry selects (the database
    /// cascades from them), then the root row (the database cascades the
    /// rest of the closure), and returns [`count`](Self::count), which
    /// should be `0` everywhere. It does not commit: run it in a
    /// transaction and roll back when the proof is not clean. The `ON
    /// DELETE` rules must be enforced by the connection (on SQLite, with
    /// foreign keys on, which the SDK's connections turn on).
    ///
    /// A `value_matches` entry on the root is skipped: the root row is the
    /// subject's by its primary key only, and deleting root rows by value
    /// would erase another subject ([`violations`](Self::violations)
    /// reports the entry).
    ///
    /// # Errors
    ///
    /// The database's error.
    pub async fn erase<C: ConnectionTrait>(
        &self,
        connection: &C,
        subject_id: impl Into<Value>,
        values: &SubjectValues,
    ) -> Result<SubjectCounts, DbErr> {
        let subject_id: Value = subject_id.into();
        for table in self.ordered().rev() {
            if table.name == self.root().name {
                continue;
            }
            let clauses: Vec<Expr> = self.value_clauses(table, values);
            if clauses.is_empty() {
                continue;
            }
            let mut condition: Condition = Condition::any();
            for clause in clauses {
                condition = condition.add(clause);
            }
            let statement = Query::delete()
                .from_table(Alias::new(&table.name))
                .cond_where(condition)
                .to_owned();
            connection.execute(&statement).await?;
        }
        let statement = Query::delete()
            .from_table(Alias::new(&self.root().name))
            .cond_where(self.root_match(&subject_id))
            .to_owned();
        connection.execute(&statement).await?;
        self.count(connection, subject_id, values).await
    }
}

/// Read one nullable column of a row.
fn get<T: TryGetable>(row: &QueryResult, column: &str) -> Result<Option<T>, DbErr> {
    row.try_get::<Option<T>>("", column)
}

/// Python's `str(Decimal)` of a value SQLAlchemy's `Numeric` returns: the
/// float with `scale` decimals (`10` when the column declares none, the
/// `decimal_return_scale` default).
fn decimal_text(number: f64, column_type: &ColumnType) -> String {
    let scale: usize = match column_type {
        ColumnType::Decimal(Some((_, scale))) | ColumnType::Money(Some((_, scale))) => {
            *scale as usize
        }
        _ => 10,
    };
    format!("{number:.scale$}")
}

/// One column value as Python's `_jsonable` writes it.
fn read_json(row: &QueryResult, column: &ColumnMetadata) -> Result<Json, DbErr> {
    let name: &str = &column.name;
    let value: Value = match &column.column_type {
        ColumnType::Boolean => get::<bool>(row, name)?.into(),
        ColumnType::TinyInteger
        | ColumnType::SmallInteger
        | ColumnType::Integer
        | ColumnType::BigInteger
        | ColumnType::TinyUnsigned
        | ColumnType::SmallUnsigned
        | ColumnType::Unsigned
        | ColumnType::BigUnsigned
        | ColumnType::Year => get::<i64>(row, name)?.into(),
        ColumnType::Float | ColumnType::Double => get::<f64>(row, name)?.into(),
        decimal @ (ColumnType::Decimal(_) | ColumnType::Money(_)) => {
            return Ok(get::<f64>(row, name)?.map_or(Json::Null, |number| {
                Json::from(decimal_text(number, decimal))
            }));
        }
        ColumnType::Uuid => get::<uuid::Uuid>(row, name)?.into(),
        ColumnType::Date => get::<chrono::NaiveDate>(row, name)?.into(),
        ColumnType::Time => get::<chrono::NaiveTime>(row, name)?.into(),
        ColumnType::DateTime | ColumnType::Timestamp => {
            get::<chrono::NaiveDateTime>(row, name)?.into()
        }
        ColumnType::TimestampWithTimeZone => {
            get::<chrono::DateTime<chrono::Utc>>(row, name)?.into()
        }
        ColumnType::Json | ColumnType::JsonBinary => {
            return Ok(get::<Json>(row, name)?.unwrap_or(Json::Null));
        }
        binary if is_binary(binary) => {
            return Ok(get::<Vec<u8>>(row, name)?.map_or(Json::Null, |bytes| {
                Json::from(encode_base64_standard(&bytes))
            }));
        }
        _ => get::<String>(row, name)?.into(),
    };
    Ok(python_json(&value, DatetimeText::IsoFormat))
}
