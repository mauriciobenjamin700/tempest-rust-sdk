//! [`F`] and [`Values`]: Python's `F` of `tempest_fastapi_sdk.db.expressions`
//! and the `values` dict of the repository's set-based writes.

use std::ops::{Add, Div, Mul, Sub};

use sea_orm::sea_query::{Alias, BinOper, ColumnType, Expr, ExprTrait, SimpleExpr};
use sea_orm::{ColumnTrait, EntityTrait};
use serde_json::{Map, Value as Json};

use crate::db::repository::column_named;
use crate::db::values::bind;
use crate::exceptions::AppError;

/// The arithmetic of an [`F`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Operator {
    Add,
    Sub,
    Mul,
    Div,
}

/// A column referenced by name, or arithmetic over columns and literals,
/// computed by the database.
///
/// `F::new("stock") - 1` writes `stock = stock - 1` in one statement, with
/// no read-modify-write race. In [`BaseRepository::bulk_upsert`]'s
/// [`UpsertConflict::Set`], [`F::excluded`] names the value the
/// conflicting row tried to insert. A literal takes the type of the
/// column it is written to, as SQLAlchemy binds it.
///
/// [`BaseRepository::bulk_upsert`]: crate::db::BaseRepository::bulk_upsert
/// [`UpsertConflict::Set`]: crate::db::UpsertConflict::Set
///
/// ```
/// use serde_json::json;
/// use tempest_rust_sdk::db::{F, Values};
///
/// let values = Values::new()
///     .set("stock", F::new("stock") - 1)
///     .set("name", json!("Café"));
/// assert_eq!(values.len(), 2);
/// ```
#[derive(Debug, Clone, PartialEq)]
pub enum F {
    /// The column of the model with this name.
    Column(String),
    /// The column of the row an upsert tried to insert (`excluded.name`).
    Excluded(String),
    /// A JSON value, bound with the type of the target column.
    Literal(Json),
    /// Arithmetic over two expressions.
    #[doc(hidden)]
    Binary(Box<F>, BinaryOperator, Box<F>),
}

/// The operator of [`F::Binary`].
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BinaryOperator(Operator);

impl F {
    /// The column named `name`.
    #[must_use]
    pub fn new(name: &str) -> Self {
        Self::Column(name.to_owned())
    }

    /// The column named `name` of the row an upsert tried to insert.
    #[must_use]
    pub fn excluded(name: &str) -> Self {
        Self::Excluded(name.to_owned())
    }

    /// Combine with `other`.
    fn combine(self, operator: Operator, other: Self) -> Self {
        Self::Binary(Box::new(self), BinaryOperator(operator), Box::new(other))
    }

    /// The SQL of this expression written to the column `target` of `E`.
    ///
    /// # Errors
    ///
    /// A `500` for a column `E` does not have, as SQLAlchemy's
    /// `AttributeError`; a literal the column type cannot hold is a `500`
    /// too, as the database error Python gets.
    pub(crate) fn resolve<E: EntityTrait>(
        &self,
        target: &str,
        column_type: &ColumnType,
    ) -> Result<SimpleExpr, AppError> {
        match self {
            Self::Column(name) => Ok(Expr::col(column_of::<E>(name)?)),
            Self::Excluded(name) => {
                column_of::<E>(name)?;
                Ok(Expr::col((
                    Alias::new("excluded"),
                    Alias::new(name.as_str()),
                )))
            }
            Self::Literal(value) => bind(column_type, target, value)
                .map(SimpleExpr::from)
                .map_err(|_| {
                    tracing::error!(column = target, "value does not fit the column");
                    AppError::default()
                }),
            Self::Binary(left, BinaryOperator(operator), right) => {
                let left: SimpleExpr = left.resolve::<E>(target, column_type)?;
                let right: SimpleExpr = right.resolve::<E>(target, column_type)?;
                let operator: BinOper = match operator {
                    Operator::Add => BinOper::Add,
                    Operator::Sub => BinOper::Sub,
                    Operator::Mul => BinOper::Mul,
                    Operator::Div => BinOper::Div,
                };
                Ok(left.binary(operator, right))
            }
        }
    }
}

/// The column of `E` named `name`, or the `500` of an unknown attribute.
pub(crate) fn column_of<E: EntityTrait>(name: &str) -> Result<E::Column, AppError> {
    column_named::<E>(name).ok_or_else(|| {
        tracing::error!(column = name, "the model has no such column");
        AppError::default()
    })
}

/// The column type of `column`.
pub(crate) fn column_type<E: EntityTrait>(column: E::Column) -> ColumnType {
    column.def().get_column_type().clone()
}

impl From<Json> for F {
    fn from(value: Json) -> Self {
        Self::Literal(value)
    }
}

macro_rules! literal {
    ($($type:ty),*) => {$(
        impl From<$type> for F {
            fn from(value: $type) -> Self {
                Self::Literal(Json::from(value))
            }
        }

        impl Add<F> for $type {
            type Output = F;

            fn add(self, other: F) -> F {
                F::from(self).combine(Operator::Add, other)
            }
        }

        impl Sub<F> for $type {
            type Output = F;

            fn sub(self, other: F) -> F {
                F::from(self).combine(Operator::Sub, other)
            }
        }

        impl Mul<F> for $type {
            type Output = F;

            fn mul(self, other: F) -> F {
                F::from(self).combine(Operator::Mul, other)
            }
        }

        impl Div<F> for $type {
            type Output = F;

            fn div(self, other: F) -> F {
                F::from(self).combine(Operator::Div, other)
            }
        }
    )*};
}

literal!(i32, i64, u32, u64, f64);

impl From<&str> for F {
    fn from(value: &str) -> Self {
        Self::Literal(Json::from(value))
    }
}

impl From<bool> for F {
    fn from(value: bool) -> Self {
        Self::Literal(Json::from(value))
    }
}

impl<T: Into<F>> Add<T> for F {
    type Output = Self;

    fn add(self, other: T) -> Self {
        self.combine(Operator::Add, other.into())
    }
}

impl<T: Into<F>> Sub<T> for F {
    type Output = Self;

    fn sub(self, other: T) -> Self {
        self.combine(Operator::Sub, other.into())
    }
}

impl<T: Into<F>> Mul<T> for F {
    type Output = Self;

    fn mul(self, other: T) -> Self {
        self.combine(Operator::Mul, other.into())
    }
}

impl<T: Into<F>> Div<T> for F {
    type Output = Self;

    fn div(self, other: T) -> Self {
        self.combine(Operator::Div, other.into())
    }
}

/// The `values` of a set-based write: column name to [`F`], in order.
///
/// A JSON object converts into it, each value a literal.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Values(Vec<(String, F)>);

impl Values {
    /// No value.
    #[must_use]
    pub const fn new() -> Self {
        Self(Vec::new())
    }

    /// Write `value` to `column`, replacing an earlier value for it.
    #[must_use]
    pub fn set(mut self, column: &str, value: impl Into<F>) -> Self {
        let value: F = value.into();
        match self.0.iter_mut().find(|(name, _)| name == column) {
            Some(slot) => slot.1 = value,
            None => self.0.push((column.to_owned(), value)),
        }
        self
    }

    /// How many columns are written.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether no column is written.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether `column` is written.
    #[must_use]
    pub fn contains(&self, column: &str) -> bool {
        self.0.iter().any(|(name, _)| name == column)
    }

    /// The pairs, in order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &F)> {
        self.0.iter().map(|(name, value)| (name.as_str(), value))
    }
}

impl From<Map<String, Json>> for Values {
    fn from(map: Map<String, Json>) -> Self {
        Self(
            map.into_iter()
                .map(|(name, value)| (name, F::Literal(value)))
                .collect(),
        )
    }
}
