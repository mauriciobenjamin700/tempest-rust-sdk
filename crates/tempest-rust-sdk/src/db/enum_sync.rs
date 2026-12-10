//! Keep PostgreSQL enum types in step with the entities: the port of the
//! enum detection and replacement of `tempest_fastapi_sdk.db.enum_migrations`.
//!
//! `SeaORM`'s schema sync creates an enum type once and never touches it
//! again: a changed member list makes it try `CREATE TYPE` a second time,
//! which PostgreSQL refuses. [`EnumSync`] runs first. It reads the labels
//! from `pg_enum`, compares them with the entities, and for each type that
//! differs runs the replacement the Python `ReplaceEnumOp` runs:
//!
//! ```sql
//! ALTER TYPE order_status_enum RENAME TO order_status_enum__old;
//! CREATE TYPE order_status_enum AS ENUM ('open', 'in_progress', 'done');
//! ALTER TABLE "order" ALTER COLUMN status TYPE order_status_enum
//!     USING (status::text)::order_status_enum;
//! DROP TYPE order_status_enum__old;
//! ```
//!
//! Ordinary DDL, so the whole sync runs in one transaction, unlike
//! `ALTER TYPE ... ADD VALUE`, and it can remove and reorder members. A
//! type whose name changed while its columns kept it is renamed first
//! (`RenameEnumTypeOp`). SQLite keeps no enum in the schema `SeaORM`
//! creates, so there the sync does nothing. The Alembic half of the Python
//! module (rendering, `CHECK` operations, autogenerate hooks) has no
//! counterpart: the schema comes from the schema sync.

use std::collections::{BTreeMap, BTreeSet};

use sea_orm::sea_query::ColumnType;
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseBackend, DbErr, EntityTrait, IdenStatic, Iterable,
    QueryResult, SchemaBuilder, Statement, TransactionSession, TransactionTrait,
};

/// Suffix of the temporary name the outgoing PostgreSQL type takes while
/// the replacement is created under the real name.
pub const OLD_TYPE_SUFFIX: &str = "__old";

/// PostgreSQL's reserved words, which an identifier must be quoted to use.
/// Ported from SQLAlchemy's `sqlalchemy.dialects.postgresql.base.RESERVED_WORDS`.
const RESERVED_WORDS: [&str; 102] = [
    "all",
    "analyse",
    "analyze",
    "and",
    "any",
    "array",
    "as",
    "asc",
    "asymmetric",
    "authorization",
    "between",
    "binary",
    "both",
    "case",
    "cast",
    "check",
    "collate",
    "column",
    "constraint",
    "create",
    "cross",
    "current_catalog",
    "current_date",
    "current_role",
    "current_schema",
    "current_time",
    "current_timestamp",
    "current_user",
    "default",
    "deferrable",
    "desc",
    "distinct",
    "do",
    "else",
    "end",
    "except",
    "false",
    "fetch",
    "for",
    "foreign",
    "freeze",
    "from",
    "full",
    "grant",
    "group",
    "having",
    "ilike",
    "in",
    "initially",
    "inner",
    "intersect",
    "into",
    "is",
    "isnull",
    "join",
    "leading",
    "left",
    "like",
    "limit",
    "localtime",
    "localtimestamp",
    "natural",
    "new",
    "not",
    "notnull",
    "null",
    "of",
    "off",
    "offset",
    "old",
    "on",
    "only",
    "or",
    "order",
    "outer",
    "over",
    "overlaps",
    "placing",
    "primary",
    "references",
    "returning",
    "right",
    "select",
    "session_user",
    "similar",
    "some",
    "symmetric",
    "table",
    "then",
    "to",
    "trailing",
    "true",
    "union",
    "unique",
    "user",
    "using",
    "variadic",
    "verbose",
    "when",
    "where",
    "window",
    "with",
];

/// A column typed by an enum.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EnumColumnRef {
    /// The table holding the column.
    pub table: String,
    /// The column name.
    pub column: String,
}

impl EnumColumnRef {
    /// The column `column` of `table`.
    #[must_use]
    pub fn new(table: &str, column: &str) -> Self {
        Self {
            table: table.to_owned(),
            column: column.to_owned(),
        }
    }
}

/// The members of one enum type, and the columns typed by it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumTypeState {
    /// The database type name.
    pub name: String,
    /// The members, in order.
    pub values: Vec<String>,
    /// The columns typed by it.
    pub columns: Vec<EnumColumnRef>,
}

/// One change [`EnumSync`] makes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnumChange {
    /// `ALTER TYPE old RENAME TO new`: Python's `RenameEnumTypeOp`.
    Rename {
        /// The name in the database.
        old_name: String,
        /// The name the entities declare.
        new_name: String,
        /// The columns typed by it.
        columns: Vec<EnumColumnRef>,
    },
    /// The type swap: Python's `ReplaceEnumOp`.
    Replace {
        /// The type name.
        name: String,
        /// The members the entities declare.
        new_values: Vec<String>,
        /// The members in the database.
        old_values: Vec<String>,
        /// The columns typed by it.
        columns: Vec<EnumColumnRef>,
    },
}

/// `identifier` as PostgreSQL needs it: bare when it is a lowercase legal
/// name and not a reserved word, double-quoted otherwise. SQLAlchemy's
/// `IdentifierPreparer.quote`.
#[must_use]
pub fn quote_identifier(identifier: &str) -> String {
    let legal: bool = !identifier.is_empty()
        && identifier
            .chars()
            .all(|char| char.is_ascii_alphanumeric() || char == '_' || char == '$');
    let lower: String = identifier.to_lowercase();
    let needs_quotes: bool = RESERVED_WORDS.contains(&lower.as_str())
        || identifier.starts_with(|char: char| char.is_ascii_digit() || char == '$')
        || !legal
        || lower != identifier;
    if needs_quotes {
        format!("\"{}\"", identifier.replace('"', "\"\""))
    } else {
        identifier.to_owned()
    }
}

/// `value` as a SQL string literal.
fn sql_string(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// The first `'...'` literal of `text`, unescaped.
fn first_literal(text: &str) -> Option<(usize, usize, String)> {
    let start: usize = text.find('\'')?;
    let bytes: &[u8] = text.as_bytes();
    let mut index: usize = start + 1;
    let mut value: String = String::new();
    while index < bytes.len() {
        if bytes[index] == b'\'' {
            if bytes.get(index + 1) == Some(&b'\'') {
                value.push('\'');
                index += 2;
                continue;
            }
            return Some((start, index + 1, value));
        }
        let char: char = text[index..].chars().next()?;
        value.push(char);
        index += char.len_utf8();
    }
    None
}

/// The source of the cast to the new type, through `value_map`.
fn cast_expression(column: &str, value_map: &[(String, String)]) -> String {
    if value_map.is_empty() {
        return format!("{column}::text");
    }
    let cases: Vec<String> = value_map
        .iter()
        .map(|(old, new)| format!("WHEN {} THEN {}", sql_string(old), sql_string(new)))
        .collect();
    format!(
        "CASE {column}::text {} ELSE {column}::text END",
        cases.join(" ")
    )
}

/// A column default with its literal mapped and the old type's cast
/// dropped: `'open'::order_status_enum` becomes `'open'`. A default with no
/// literal is kept as it is.
fn remapped_default(default: &str, value_map: &[(String, String)]) -> String {
    match first_literal(default) {
        Some((_, _, value)) => {
            let mapped: &str = value_map
                .iter()
                .find(|(old, _)| *old == value)
                .map_or(value.as_str(), |(_, new)| new.as_str());
            sql_string(mapped)
        }
        None => default.to_owned(),
    }
}

/// The DDL that swaps a PostgreSQL enum type, in order:
/// Python's `postgresql_replace_statements`.
///
/// Each column's default (`defaults`, `None` when it has none) is dropped
/// before the cast and restored after: a default cast to the outgoing type
/// blocks the column's type change. `value_map` renames members on the way
/// (`old → new`).
#[must_use]
pub fn postgresql_replace_statements(
    name: &str,
    new_values: &[String],
    columns: &[EnumColumnRef],
    value_map: &[(String, String)],
    defaults: &BTreeMap<EnumColumnRef, Option<String>>,
) -> Vec<String> {
    let quoted: String = quote_identifier(name);
    let old_name: String = quote_identifier(&format!("{name}{OLD_TYPE_SUFFIX}"));
    let labels: Vec<String> = new_values.iter().map(|value| sql_string(value)).collect();
    let mut statements: Vec<String> = vec![
        format!("ALTER TYPE {quoted} RENAME TO {old_name}"),
        format!("CREATE TYPE {quoted} AS ENUM ({})", labels.join(", ")),
    ];
    for reference in columns {
        let table: String = quote_identifier(&reference.table);
        let column: String = quote_identifier(&reference.column);
        let default: Option<&String> = defaults.get(reference).and_then(Option::as_ref);
        if default.is_some() {
            statements.push(format!(
                "ALTER TABLE {table} ALTER COLUMN {column} DROP DEFAULT"
            ));
        }
        statements.push(format!(
            "ALTER TABLE {table} ALTER COLUMN {column} TYPE {quoted} USING ({})::{quoted}",
            cast_expression(&column, value_map)
        ));
        if let Some(default) = default {
            statements.push(format!(
                "ALTER TABLE {table} ALTER COLUMN {column} SET DEFAULT {}",
                remapped_default(default, value_map)
            ));
        }
    }
    statements.push(format!("DROP TYPE {old_name}"));
    statements
}

/// Something entities are registered on: `SeaORM`'s [`SchemaBuilder`] and
/// [`EnumSync`], so one `register` function of a service feeds both.
pub trait RegisterEntity: Sized {
    /// Register `entity`.
    #[must_use]
    fn register<E: EntityTrait>(self, entity: E) -> Self;
}

impl RegisterEntity for SchemaBuilder {
    fn register<E: EntityTrait>(self, entity: E) -> Self {
        Self::register(self, entity)
    }
}

/// The enum types the entities declare, synced before the schema sync.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnumSync {
    declared: Vec<EnumTypeState>,
}

impl RegisterEntity for EnumSync {
    fn register<E: EntityTrait>(mut self, entity: E) -> Self {
        let table: String = entity.table_name().to_owned();
        for column in E::Column::iter() {
            if let ColumnType::Enum { name, variants } = column.def().get_column_type() {
                let values: Vec<String> = variants.iter().map(ToString::to_string).collect();
                self = self.declare(
                    &name.to_string(),
                    &values,
                    EnumColumnRef::new(&table, column.as_str()),
                );
            }
        }
        self
    }
}

impl EnumSync {
    /// Nothing declared.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Declare that `column` is typed by the enum `name` with `values`,
    /// without an entity. The last declaration of a type sets its values.
    #[must_use]
    pub fn declare(mut self, name: &str, values: &[String], column: EnumColumnRef) -> Self {
        if let Some(state) = self.declared.iter_mut().find(|state| state.name == name) {
            values.clone_into(&mut state.values);
            if !state.columns.contains(&column) {
                state.columns.push(column);
            }
        } else {
            self.declared.push(EnumTypeState {
                name: name.to_owned(),
                values: values.to_vec(),
                columns: vec![column],
            });
        }
        self
    }

    /// The declared types, in registration order.
    #[must_use]
    pub fn declared(&self) -> &[EnumTypeState] {
        &self.declared
    }

    /// The changes the database needs, without applying them. Empty off
    /// PostgreSQL. Python's `sync_enum_types` detection.
    ///
    /// # Errors
    ///
    /// The driver's error when the catalog cannot be read.
    pub async fn plan<C: ConnectionTrait>(&self, db: &C) -> Result<Vec<EnumChange>, DbErr> {
        if db.get_database_backend() != DatabaseBackend::Postgres {
            return Ok(Vec::new());
        }
        let existing: BTreeMap<String, Vec<String>> = existing_enum_types(db).await?;
        let declared_names: BTreeSet<&str> = self
            .declared
            .iter()
            .map(|state| state.name.as_str())
            .collect();
        let mut changes: Vec<EnumChange> = Vec::new();
        for wanted in &self.declared {
            let mut current: Option<&Vec<String>> = existing.get(&wanted.name);
            if current.is_none()
                && let Some(old_name) = renamed_from(db, wanted, &existing).await?
                && !declared_names.contains(old_name.as_str())
            {
                current = existing.get(&old_name);
                changes.push(EnumChange::Rename {
                    old_name,
                    new_name: wanted.name.clone(),
                    columns: wanted.columns.clone(),
                });
            }
            match current {
                Some(values) if *values != wanted.values => changes.push(EnumChange::Replace {
                    name: wanted.name.clone(),
                    new_values: wanted.values.clone(),
                    old_values: values.clone(),
                    columns: wanted.columns.clone(),
                }),
                _ => {}
            }
        }
        Ok(changes)
    }

    /// Plan and apply every change in one transaction, and return them.
    /// Run it before `SeaORM`'s schema sync.
    ///
    /// # Errors
    ///
    /// The driver's error; nothing is applied then. A member removed while
    /// a row still holds it fails the cast.
    pub async fn sync<C: ConnectionTrait + TransactionTrait>(
        &self,
        db: &C,
    ) -> Result<Vec<EnumChange>, DbErr> {
        let changes: Vec<EnumChange> = self.plan(db).await?;
        if changes.is_empty() {
            return Ok(changes);
        }
        let transaction = db.begin().await?;
        for change in &changes {
            apply_enum_change(&transaction, change, &[]).await?;
        }
        transaction.commit().await?;
        Ok(changes)
    }
}

/// Apply one change on PostgreSQL; `value_map` renames members of a
/// [`EnumChange::Replace`] (`old → new`). Python's `ReplaceEnumOp` and
/// `RenameEnumTypeOp` implementations.
///
/// # Errors
///
/// The driver's error.
pub async fn apply_enum_change<C: ConnectionTrait>(
    db: &C,
    change: &EnumChange,
    value_map: &[(String, String)],
) -> Result<(), DbErr> {
    match change {
        EnumChange::Rename {
            old_name, new_name, ..
        } => {
            db.execute_unprepared(&format!(
                "ALTER TYPE {} RENAME TO {}",
                quote_identifier(old_name),
                quote_identifier(new_name)
            ))
            .await?;
        }
        EnumChange::Replace {
            name,
            new_values,
            columns,
            ..
        } => {
            let mut defaults: BTreeMap<EnumColumnRef, Option<String>> = BTreeMap::new();
            for reference in columns {
                let row: Option<QueryResult> = column_info(db, reference).await?;
                let default: Option<String> =
                    row.and_then(|row| row.try_get_by_index::<Option<String>>(1).ok().flatten());
                defaults.insert(reference.clone(), default);
            }
            for statement in
                postgresql_replace_statements(name, new_values, columns, value_map, &defaults)
            {
                db.execute_unprepared(&statement).await?;
            }
        }
    }
    Ok(())
}

/// Every enum type's labels, in order.
async fn existing_enum_types<C: ConnectionTrait>(
    db: &C,
) -> Result<BTreeMap<String, Vec<String>>, DbErr> {
    let rows: Vec<QueryResult> = db
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT t.typname AS name, e.enumlabel AS label FROM pg_type t JOIN pg_enum e ON \
             e.enumtypid = t.oid ORDER BY t.typname, e.enumsortorder",
        ))
        .await?;
    let mut labels: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for row in rows {
        let name: String = row.try_get("", "name")?;
        let label: String = row.try_get("", "label")?;
        labels.entry(name).or_default().push(label);
    }
    Ok(labels)
}

/// The `udt_name` and `column_default` of a column.
async fn column_info<C: ConnectionTrait>(
    db: &C,
    reference: &EnumColumnRef,
) -> Result<Option<QueryResult>, DbErr> {
    db.query_one_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "SELECT udt_name, column_default FROM information_schema.columns WHERE table_name = $1 \
         AND column_name = $2",
        [
            reference.table.clone().into(),
            reference.column.clone().into(),
        ],
    ))
    .await
}

/// The type a declared enum's columns still use under another name, when
/// they all use the same existing one.
async fn renamed_from<C: ConnectionTrait>(
    db: &C,
    wanted: &EnumTypeState,
    existing: &BTreeMap<String, Vec<String>>,
) -> Result<Option<String>, DbErr> {
    let mut used: BTreeSet<String> = BTreeSet::new();
    for reference in &wanted.columns {
        if let Some(row) = column_info(db, reference).await? {
            used.insert(row.try_get_by_index::<String>(0)?);
        }
    }
    Ok(match (used.len(), used.into_iter().next()) {
        (1, Some(old_name)) if existing.contains_key(&old_name) && old_name != wanted.name => {
            Some(old_name)
        }
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::{quote_identifier, remapped_default};

    #[test]
    fn identifiers_are_quoted_like_sqlalchemy() {
        assert_eq!(quote_identifier("order_status_enum"), "order_status_enum");
        assert_eq!(quote_identifier("order"), "\"order\"");
        assert_eq!(quote_identifier("Status"), "\"Status\"");
        assert_eq!(quote_identifier("1st"), "\"1st\"");
        assert_eq!(quote_identifier("a-b"), "\"a-b\"");
        assert_eq!(quote_identifier("say\"hi"), "\"say\"\"hi\"");
    }

    #[test]
    fn defaults_keep_only_the_literal() {
        let map: Vec<(String, String)> = vec![("open".to_owned(), "new".to_owned())];
        assert_eq!(remapped_default("'open'::order_status_enum", &map), "'new'");
        assert_eq!(remapped_default("'it''s'::t", &[]), "'it''s'");
        assert_eq!(remapped_default("now()", &map), "now()");
    }
}
