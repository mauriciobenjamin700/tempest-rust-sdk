//! Data-subject graph derived from the schema: Python's `privacy/graph.py`.
//!
//! A service that stores personal data must be able to *export* everything
//! it holds about a data subject and *erase* it (LGPD art. 18, GDPR art.
//! 15/17). Erasure is cheapest when the database does it: every table that
//! holds the subject's rows declares a foreign key with `ON DELETE CASCADE`
//! toward the subject's root row, so deleting that one row removes the
//! rest. [`SubjectGraph`] reads that design back from the schema.

use std::collections::{BTreeMap, BTreeSet};

use sea_orm::Value;
use sea_orm::sea_query::{Alias, ColumnType, Condition, Expr, ExprTrait, Query, SelectStatement};

use super::metadata::{ForeignKeyMetadata, TableMetadata};
use crate::python::repr_str;

/// Substrings that mark a column as secret by name (case-insensitive).
///
/// A column whose name contains any of them (`password_hash`,
/// `totp_secret`, `api_key_hash`) is left out of
/// [`SubjectGraph::export`]. Mark a column explicitly with
/// [`TableMetadata::with_secret`] or list it in
/// [`SubjectGraphOptions::secret_columns`] when the name says nothing.
pub const DEFAULT_SECRET_MARKERS: [&str; 3] = ["hash", "secret", "password"];

/// The optional arguments of [`SubjectGraph::new`]: Python's keyword
/// arguments with their defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubjectGraphOptions {
    /// Foreign keys that may point into the closure with `ON DELETE SET
    /// NULL` because the row is kept after erasure (an invoice the tax law
    /// requires). Keys are `"table.column"` (`"table.col_a,col_b"` for a
    /// composite key), values the reason. Every entry must name an existing
    /// nullable `SET NULL` key into the closure, or
    /// [`SubjectGraph::violations`] reports it.
    pub retained: BTreeMap<String, String>,
    /// Columns to leave out of the export per table, beyond the ones caught
    /// by [`secret_markers`](Self::secret_markers) and
    /// [`ColumnMetadata::secret`](super::ColumnMetadata::secret).
    pub secret_columns: BTreeMap<String, BTreeSet<String>>,
    /// Case-insensitive substrings of a column name that mark it as secret.
    /// Default [`DEFAULT_SECRET_MARKERS`].
    pub secret_markers: Vec<String>,
    /// Leave binary columns (`Blob`, `Binary`, `VarBinary`, Python's
    /// `LargeBinary`) out of the export. `false` keeps them, base64.
    /// Default `true`.
    pub exclude_binary: bool,
    /// Columns that identify the subject **by value** rather than by
    /// foreign key (an invite sent *to* the subject keeps their e-mail in
    /// `invites.to_email`). Keys are `"table.column"` of a closure table,
    /// values the key of the [`SubjectValues`] the queries receive.
    pub value_matches: BTreeMap<String, String>,
}

impl Default for SubjectGraphOptions {
    fn default() -> Self {
        Self {
            retained: BTreeMap::new(),
            secret_columns: BTreeMap::new(),
            secret_markers: DEFAULT_SECRET_MARKERS.map(str::to_owned).to_vec(),
            exclude_binary: true,
            value_matches: BTreeMap::new(),
        }
    }
}

/// The subject's identifying values, by the keys
/// [`SubjectGraphOptions::value_matches`] names: Python's `values=`.
///
/// A key left out, or a `NULL` value, adds no match.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SubjectValues(BTreeMap<String, Value>);

impl SubjectValues {
    /// No values: only the foreign keys match.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Add one value.
    #[must_use]
    pub fn with(mut self, key: &str, value: impl Into<Value>) -> Self {
        self.0.insert(key.to_owned(), value.into());
        self
    }

    /// The value under `key`, unless it is absent or `NULL`.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.0.get(key).filter(|value| **value != value.as_null())
    }
}

/// Why a [`SubjectGraph`] could not be built or asked about a table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubjectGraphError {
    /// A table missing from the schema or outside the closure: Python's
    /// `KeyError`.
    UnknownTable(String),
    /// A root without exactly one primary-key column, or a table declared
    /// twice: Python's `ValueError`.
    Invalid(String),
}

impl std::fmt::Display for SubjectGraphError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownTable(message) | Self::Invalid(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for SubjectGraphError {}

/// Cascade closure of a data subject, read from the schema.
///
/// [`tables`](Self::tables) is the cascade closure from the root (the
/// tables a root delete reaches); [`export`](Self::export) selects every
/// row of it that belongs to one subject, secrets left out;
/// [`violations`](Self::violations) lists the foreign keys that would break
/// erasure; [`erase`](Self::erase) deletes and returns the proof. A table
/// added later with a cascading foreign key toward the root joins the
/// closure, and therefore the export, without configuration.
#[derive(Debug, Clone)]
pub struct SubjectGraph {
    pub(super) metadata: Vec<TableMetadata>,
    pub(super) root: usize,
    pub(super) options: SubjectGraphOptions,
    pub(super) order: Vec<usize>,
    members: BTreeSet<String>,
}

impl SubjectGraph {
    /// Derive the closure of `root` from `metadata`, every table of the
    /// service.
    ///
    /// # Errors
    ///
    /// [`SubjectGraphError::UnknownTable`] when `root` is not in
    /// `metadata`; [`SubjectGraphError::Invalid`] when the root does not
    /// have exactly one primary-key column, or a table name repeats.
    pub fn new(
        metadata: impl IntoIterator<Item = TableMetadata>,
        root: &str,
        options: SubjectGraphOptions,
    ) -> Result<Self, SubjectGraphError> {
        let metadata: Vec<TableMetadata> = metadata.into_iter().collect();
        let mut names: BTreeSet<&str> = BTreeSet::new();
        for table in &metadata {
            if !names.insert(&table.name) {
                return Err(SubjectGraphError::Invalid(format!(
                    "table {} is declared twice",
                    repr_str(&table.name)
                )));
            }
        }
        let root: usize = metadata
            .iter()
            .position(|table| table.name == root)
            .ok_or_else(|| {
                SubjectGraphError::UnknownTable(format!(
                    "table {} is not in the metadata",
                    repr_str(root)
                ))
            })?;
        let primary_key: usize = metadata[root].primary_key().count();
        if primary_key != 1 {
            return Err(SubjectGraphError::Invalid(format!(
                "root table {} must have exactly one primary-key column, found {primary_key}",
                repr_str(&metadata[root].name)
            )));
        }
        let options: SubjectGraphOptions = SubjectGraphOptions {
            secret_markers: options
                .secret_markers
                .iter()
                .map(|marker| marker.to_lowercase())
                .collect(),
            ..options
        };
        let order: Vec<usize> = closure(&metadata, root);
        let members: BTreeSet<String> = order
            .iter()
            .map(|index| metadata[*index].name.clone())
            .collect();
        Ok(Self {
            metadata,
            root,
            options,
            order,
            members,
        })
    }

    /// The schema the graph was derived from.
    #[must_use]
    pub fn metadata(&self) -> &[TableMetadata] {
        &self.metadata
    }

    /// The table whose primary key identifies the subject.
    #[must_use]
    pub fn root(&self) -> &TableMetadata {
        &self.metadata[self.root]
    }

    /// The options, with the secret markers lower-cased.
    #[must_use]
    pub fn options(&self) -> &SubjectGraphOptions {
        &self.options
    }

    /// The tables a delete of the root row reaches: root first, then
    /// breadth-first from it (ties broken by table name).
    #[must_use]
    pub fn tables(&self) -> Vec<String> {
        self.order
            .iter()
            .map(|index| self.metadata[*index].name.clone())
            .collect()
    }

    /// Every foreign key that would break erasure of a subject, one line
    /// per problem, sorted. Empty when the schema supports erasure.
    ///
    /// A foreign key whose target is in the closure must cascade, or be a
    /// nullable `SET NULL` key listed in `retained`. Anything else makes
    /// the root delete fail or leaves the subject's id behind. Stale
    /// `retained` and `value_matches` entries are reported too, and so is
    /// a `value_matches` entry on the root, which the root's primary key
    /// alone identifies.
    #[must_use]
    pub fn violations(&self) -> Vec<String> {
        let mut problems: Vec<String> = Vec::new();
        let mut matched: BTreeSet<String> = BTreeSet::new();
        for table in &self.metadata {
            for foreign_key in &table.foreign_keys {
                if !self.members.contains(&foreign_key.referred_table) {
                    continue;
                }
                let action: &str = foreign_key.on_delete_action();
                let label: String = fk_label(table, foreign_key);
                let arrow: String = format!("{label} -> {}", foreign_key.referred_table);
                if action == "CASCADE" {
                    continue;
                }
                let listed: bool = self.options.retained.contains_key(&label);
                if listed {
                    matched.insert(label.clone());
                }
                if action == "SET NULL" && listed {
                    let nullable: bool = foreign_key
                        .columns
                        .iter()
                        .all(|name| table.column(name).is_some_and(|column| column.nullable));
                    if !nullable {
                        problems.push(format!("{arrow}: ON DELETE SET NULL on a NOT NULL column"));
                    }
                } else if listed {
                    problems.push(format!(
                        "{arrow}: listed in retained but ON DELETE is {action}, expected SET NULL"
                    ));
                } else {
                    problems.push(format!(
                        "{arrow}: ON DELETE {action} (expected CASCADE, or SET NULL listed in retained)"
                    ));
                }
            }
        }
        for label in self.options.retained.keys() {
            if !matched.contains(label) {
                problems.push(format!(
                    "{label}: listed in retained but no foreign key from it points into the subject closure"
                ));
            }
        }
        for label in self.options.value_matches.keys() {
            let (table_name, column_name) = split_label(label);
            if !self.members.contains(table_name) {
                problems.push(format!(
                    "{label}: listed in value_matches but {} is not in the subject closure",
                    repr_str(table_name)
                ));
            } else if self.table(table_name).column(column_name).is_none() {
                problems.push(format!(
                    "{label}: listed in value_matches but {} has no column {}",
                    repr_str(table_name),
                    repr_str(column_name)
                ));
            } else if table_name == self.root().name {
                problems.push(format!(
                    "{label}: listed in value_matches but {} is the root, matched by its primary key only",
                    repr_str(table_name)
                ));
            }
        }
        problems.sort();
        problems
    }

    /// Whether a column of `table` is left out of the export: listed in
    /// `secret_columns`, marked [`secret`](super::ColumnMetadata::secret),
    /// binary under `exclude_binary`, or named with a secret marker. A
    /// column the table does not have is judged by its name.
    #[must_use]
    pub fn is_secret(&self, table: &TableMetadata, column_name: &str) -> bool {
        if self
            .options
            .secret_columns
            .get(&table.name)
            .is_some_and(|columns| columns.contains(column_name))
        {
            return true;
        }
        if let Some(column) = table.column(column_name) {
            if column.secret {
                return true;
            }
            if self.options.exclude_binary && is_binary(&column.column_type) {
                return true;
            }
        }
        let lowered: String = column_name.to_lowercase();
        self.options
            .secret_markers
            .iter()
            .any(|marker| lowered.contains(marker.as_str()))
    }

    /// The columns of a closure table the export includes, in declaration
    /// order.
    ///
    /// # Errors
    ///
    /// [`SubjectGraphError::UnknownTable`] when the table is not part of
    /// the closure.
    pub fn exported_columns(&self, table: &str) -> Result<Vec<String>, SubjectGraphError> {
        let resolved: &TableMetadata = self.member(table)?;
        Ok(resolved
            .columns
            .iter()
            .filter(|column| !self.is_secret(resolved, &column.name))
            .map(|column| column.name.clone())
            .collect())
    }

    /// Resolve a closure table by name.
    pub(super) fn member(&self, table: &str) -> Result<&TableMetadata, SubjectGraphError> {
        if !self.members.contains(table) {
            return Err(SubjectGraphError::UnknownTable(format!(
                "table {} is not in the subject closure",
                repr_str(table)
            )));
        }
        Ok(self.table(table))
    }

    /// A table of the schema known to exist.
    fn table(&self, name: &str) -> &TableMetadata {
        self.metadata
            .iter()
            .find(|table| table.name == name)
            .unwrap_or(&self.metadata[self.root])
    }

    /// The `WHERE` clause selecting one subject's rows of a closure table.
    ///
    /// The root matches on its primary key. Any other table matches when
    /// one of its cascading foreign keys points at a row of a closure table
    /// that itself belongs to the subject, as a nested `IN (SELECT ...)`.
    /// A row reachable only through a cycle back to its own table (a reply
    /// to a reply, by another subject) is not considered the subject's. A
    /// table listed in `value_matches` also matches when its column equals
    /// the given value, and so do the rows that cascade from it.
    ///
    /// # Errors
    ///
    /// [`SubjectGraphError::UnknownTable`] when the table is not part of
    /// the closure.
    pub fn condition(
        &self,
        table: &str,
        subject_id: impl Into<Value>,
        values: &SubjectValues,
    ) -> Result<Condition, SubjectGraphError> {
        let resolved: &TableMetadata = self.member(table)?;
        Ok(self.subject_condition(resolved, &subject_id.into(), &BTreeSet::new(), values))
    }

    /// The by-value matches `value_matches` declares for a table: one
    /// `column = value` per entry of this table whose value was given.
    pub(super) fn value_clauses(&self, table: &TableMetadata, values: &SubjectValues) -> Vec<Expr> {
        self.options
            .value_matches
            .iter()
            .filter_map(|(label, key)| {
                let (table_name, column_name) = split_label(label);
                let value: &Value = values.get(key)?;
                (table_name == table.name && table.column(column_name).is_some())
                    .then(|| column_of(&table.name, column_name).eq(value.clone()))
            })
            .collect()
    }

    /// Recursive worker of [`condition`](Self::condition); `visiting` holds
    /// the tables on the current path.
    pub(super) fn subject_condition(
        &self,
        table: &TableMetadata,
        subject_id: &Value,
        visiting: &BTreeSet<String>,
        values: &SubjectValues,
    ) -> Condition {
        if table.name == self.root().name {
            return Condition::all().add(self.root_match(subject_id));
        }
        let mut path: BTreeSet<String> = visiting.clone();
        path.insert(table.name.clone());
        let mut clauses: Condition = Condition::any();
        for clause in self.value_clauses(table, values) {
            clauses = clauses.add(clause);
        }
        let mut foreign_keys: Vec<&ForeignKeyMetadata> = table.foreign_keys.iter().collect();
        foreign_keys.sort_by_key(|foreign_key| fk_label(table, foreign_key));
        for foreign_key in foreign_keys {
            let parent_name: &str = &foreign_key.referred_table;
            if foreign_key.on_delete_action() != "CASCADE"
                || !self.members.contains(parent_name)
                || path.contains(parent_name)
            {
                continue;
            }
            let parent: &TableMetadata = self.table(parent_name);
            let mut parent_rows: SelectStatement = Query::select();
            for column in &foreign_key.referred_columns {
                parent_rows.expr(column_of(parent_name, column));
            }
            parent_rows
                .from(Alias::new(parent_name))
                .cond_where(self.subject_condition(parent, subject_id, &path, values));
            let local: Expr = match foreign_key.columns.as_slice() {
                [column] => column_of(&table.name, column),
                columns => Expr::tuple(columns.iter().map(|column| column_of(&table.name, column))),
            };
            clauses = clauses.add(local.in_subquery(parent_rows));
        }
        clauses
    }

    /// `root.pk = subject_id`.
    pub(super) fn root_match(&self, subject_id: &Value) -> Expr {
        let root: &TableMetadata = self.root();
        let primary_key: &str = root
            .primary_key()
            .next()
            .map_or("id", |column| column.name.as_str());
        column_of(&root.name, primary_key).eq(subject_id.clone())
    }
}

/// Walk cascading foreign keys outward from the root: the root first, then
/// each table in the order it was reached (breadth-first, ties broken by
/// name).
fn closure(metadata: &[TableMetadata], root: usize) -> Vec<usize> {
    let mut sorted: Vec<usize> = (0..metadata.len()).collect();
    sorted.sort_by(|left, right| metadata[*left].name.cmp(&metadata[*right].name));
    let mut order: Vec<usize> = vec![root];
    let mut seen: BTreeSet<&str> = BTreeSet::from([metadata[root].name.as_str()]);
    loop {
        let reached: Vec<usize> = sorted
            .iter()
            .copied()
            .filter(|index| {
                let table: &TableMetadata = &metadata[*index];
                !seen.contains(table.name.as_str())
                    && table.foreign_keys.iter().any(|foreign_key| {
                        seen.contains(foreign_key.referred_table.as_str())
                            && foreign_key.on_delete_action() == "CASCADE"
                    })
            })
            .collect();
        if reached.is_empty() {
            return order;
        }
        for index in reached {
            seen.insert(metadata[index].name.as_str());
            order.push(index);
        }
    }
}

/// `table.col[,col]`, naming the local side of a foreign key.
fn fk_label(table: &TableMetadata, foreign_key: &ForeignKeyMetadata) -> String {
    format!("{}.{}", table.name, foreign_key.columns.join(","))
}

/// `"table.column"` split at the first dot, as Python's `partition`.
fn split_label(label: &str) -> (&str, &str) {
    label.split_once('.').unwrap_or((label, ""))
}

/// A table-qualified column.
pub(super) fn column_of(table: &str, column: &str) -> Expr {
    Expr::col((Alias::new(table), Alias::new(column)))
}

/// Whether a column holds raw bytes: SQLAlchemy's `LargeBinary` family.
pub(super) fn is_binary(column_type: &ColumnType) -> bool {
    matches!(
        column_type,
        ColumnType::Blob | ColumnType::Binary(_) | ColumnType::VarBinary(_)
    )
}
