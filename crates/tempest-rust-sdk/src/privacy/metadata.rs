//! The schema a [`SubjectGraph`](super::SubjectGraph) reads: the part of
//! SQLAlchemy's `MetaData` the Python graph walks.
//!
//! `SeaORM` keeps no registry of every entity, so the schema is a list of
//! [`TableMetadata`], one per table, built from the entity with
//! [`TableMetadata::of`]. A foreign key the entity does not declare (the
//! SDK tables leave theirs to the migration) is added with
//! [`TableMetadata::with_foreign_key`].

use sea_orm::sea_query::{ColumnType, ForeignKeyAction};
use sea_orm::{ColumnTrait, EntityTrait, IdenStatic, Iterable, PrimaryKeyToColumn, RelationTrait};

/// The `ON DELETE` action of a foreign key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OnDeleteAction {
    /// `CASCADE`: the row goes with its parent.
    Cascade,
    /// `SET NULL`: the row stays, without the parent's id.
    SetNull,
    /// `SET DEFAULT`.
    SetDefault,
    /// `RESTRICT`: the parent's delete fails.
    Restrict,
    /// `NO ACTION`, also what a key that declares none gets.
    NoAction,
}

impl OnDeleteAction {
    /// The SQL spelling, upper-cased: Python's `_ondelete`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cascade => "CASCADE",
            Self::SetNull => "SET NULL",
            Self::SetDefault => "SET DEFAULT",
            Self::Restrict => "RESTRICT",
            Self::NoAction => "NO ACTION",
        }
    }
}

impl From<ForeignKeyAction> for OnDeleteAction {
    fn from(action: ForeignKeyAction) -> Self {
        match action {
            ForeignKeyAction::Cascade => Self::Cascade,
            ForeignKeyAction::SetNull => Self::SetNull,
            ForeignKeyAction::SetDefault => Self::SetDefault,
            ForeignKeyAction::Restrict => Self::Restrict,
            _ => Self::NoAction,
        }
    }
}

/// One column, as the graph needs it.
#[derive(Debug, Clone, PartialEq)]
pub struct ColumnMetadata {
    /// The column name.
    pub name: String,
    /// The SQL type; it chooses how a value is read and written to JSON.
    pub column_type: ColumnType,
    /// Whether the column accepts `NULL`.
    pub nullable: bool,
    /// Whether the column is part of the primary key.
    pub primary_key: bool,
    /// Left out of the export whatever its name: Python's
    /// `mapped_column(..., info={"secret": True})`.
    pub secret: bool,
}

/// One foreign key of a table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignKeyMetadata {
    /// The local columns, in key order.
    pub columns: Vec<String>,
    /// The table the key points at.
    pub referred_table: String,
    /// The columns of [`referred_table`](Self::referred_table) the key
    /// points at, in key order.
    pub referred_columns: Vec<String>,
    /// The `ON DELETE` action; `None` is `NO ACTION`.
    pub on_delete: Option<OnDeleteAction>,
}

impl ForeignKeyMetadata {
    /// A single-column key: `column` references `referred_table.referred_column`.
    #[must_use]
    pub fn new(
        column: &str,
        referred_table: &str,
        referred_column: &str,
        on_delete: Option<OnDeleteAction>,
    ) -> Self {
        Self {
            columns: vec![column.to_owned()],
            referred_table: referred_table.to_owned(),
            referred_columns: vec![referred_column.to_owned()],
            on_delete,
        }
    }

    /// The normalized `ON DELETE` action: `"CASCADE"`, `"SET NULL"`,
    /// `"RESTRICT"`, `"SET DEFAULT"`, or `"NO ACTION"` when the key
    /// declares none. Python's `_ondelete`.
    #[must_use]
    pub fn on_delete_action(&self) -> &'static str {
        self.on_delete.unwrap_or(OnDeleteAction::NoAction).as_str()
    }
}

/// One table: its columns in declaration order and its foreign keys.
#[derive(Debug, Clone, PartialEq)]
pub struct TableMetadata {
    /// The table name.
    pub name: String,
    /// The columns, in declaration order.
    pub columns: Vec<ColumnMetadata>,
    /// The foreign keys.
    pub foreign_keys: Vec<ForeignKeyMetadata>,
}

impl TableMetadata {
    /// Read a table from its entity: the columns of `E::Column` (type,
    /// nullability, primary key) and every relation that emits a foreign
    /// key in `SeaORM`'s DDL (a `belongs_to` without `skip_fk`), with its
    /// `on_delete`.
    #[must_use]
    pub fn of<E: EntityTrait>() -> Self {
        let primary_key: Vec<String> = E::PrimaryKey::iter()
            .map(|key| key.into_column().as_str().to_owned())
            .collect();
        let columns: Vec<ColumnMetadata> = E::Column::iter()
            .map(|column| {
                let definition = column.def();
                let name: String = column.as_str().to_owned();
                ColumnMetadata {
                    primary_key: primary_key.contains(&name),
                    name,
                    column_type: definition.get_column_type().clone(),
                    nullable: definition.is_null(),
                    secret: false,
                }
            })
            .collect();
        let foreign_keys: Vec<ForeignKeyMetadata> = E::Relation::iter()
            .map(|relation| relation.def())
            .filter(|relation| !relation.is_owner && !relation.skip_fk)
            .map(|relation| ForeignKeyMetadata {
                columns: relation.from_col.iter().map(ToString::to_string).collect(),
                referred_table: relation.to_tbl.sea_orm_table().to_string(),
                referred_columns: relation.to_col.iter().map(ToString::to_string).collect(),
                on_delete: relation.on_delete.map(OnDeleteAction::from),
            })
            .collect();
        Self {
            name: E::default().table_name().to_owned(),
            columns,
            foreign_keys,
        }
    }

    /// Add a foreign key the entity does not declare, such as one created
    /// by the migration.
    #[must_use]
    pub fn with_foreign_key(mut self, foreign_key: ForeignKeyMetadata) -> Self {
        self.foreign_keys.push(foreign_key);
        self
    }

    /// Mark a column as secret, as Python's `info={"secret": True}`. A name
    /// the table does not have changes nothing.
    #[must_use]
    pub fn with_secret(mut self, column: &str) -> Self {
        for candidate in &mut self.columns {
            if candidate.name == column {
                candidate.secret = true;
            }
        }
        self
    }

    /// The column named `name`.
    #[must_use]
    pub fn column(&self, name: &str) -> Option<&ColumnMetadata> {
        self.columns.iter().find(|column| column.name == name)
    }

    /// The primary-key columns, in declaration order.
    pub fn primary_key(&self) -> impl Iterator<Item = &ColumnMetadata> {
        self.columns.iter().filter(|column| column.primary_key)
    }
}
