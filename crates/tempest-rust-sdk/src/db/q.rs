//! `Q`: filter conditions composed with `&`, `|` and `!`.

use std::ops::{BitAnd, BitOr, Not};

use sea_orm::EntityTrait;
use sea_orm::sea_query::Condition;
use serde_json::Value;

use crate::db::filters::{Filters, build_filter_condition};
use crate::exceptions::AppError;

/// How a [`Q`] node joins its parts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Connector {
    /// Every part must hold.
    And,
    /// One part is enough.
    Or,
}

/// A composable tree of filter conditions.
///
/// A leaf is the `AND` of its conditions, which follow the filter
/// conventions of [`build_filter_condition`]. Combine nodes with `&` and
/// `|`, negate with `!`:
///
/// ```
/// use serde_json::json;
/// use tempest_rust_sdk::db::Q;
///
/// let open_or_pending = Q::new(json!({"status": "open"})) | Q::new(json!({"status": "pending"}));
/// let active_not_guest = Q::new(json!({"is_active": true})) & !Q::new(json!({"role": "guest"}));
/// # let _ = (open_or_pending, active_not_guest);
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct Q {
    /// The leaf conditions, `AND`ed together.
    pub conditions: Filters,
    /// The child nodes, joined by [`Q::connector`].
    pub children: Vec<Q>,
    /// How the conditions and children are joined.
    pub connector: Connector,
    /// Whether the node is negated.
    pub negated: bool,
}

impl Default for Q {
    fn default() -> Self {
        Self {
            conditions: Filters::new(),
            children: Vec::new(),
            connector: Connector::And,
            negated: false,
        }
    }
}

impl Q {
    /// A leaf from a JSON object of conditions.
    ///
    /// Anything but an object yields an empty leaf, which resolves to no
    /// condition.
    #[must_use]
    pub fn new(conditions: Value) -> Self {
        match conditions {
            Value::Object(conditions) => Self::from(conditions),
            _ => Self::default(),
        }
    }

    /// A node joining `self` and `other`.
    fn combine(self, other: Self, connector: Connector) -> Self {
        Self {
            children: vec![self, other],
            connector,
            ..Self::default()
        }
    }

    /// Resolve the tree to a condition on `E`.
    ///
    /// Every leaf condition goes through [`build_filter_condition`]. A
    /// node whose parts all resolve to nothing is `None`.
    ///
    /// # Errors
    ///
    /// The errors of [`build_filter_condition`]: an unknown column or
    /// operator, or a value its operator cannot take.
    pub fn resolve<E: EntityTrait>(&self) -> Result<Option<Condition>, AppError> {
        let mut clauses: Condition = match self.connector {
            Connector::And => Condition::all(),
            Connector::Or => Condition::any(),
        };
        let mut empty: bool = true;
        for (field, value) in &self.conditions {
            if let Some(condition) = build_filter_condition::<E>(field, value)? {
                clauses = clauses.add(condition);
                empty = false;
            }
        }
        for child in &self.children {
            if let Some(condition) = child.resolve::<E>()? {
                clauses = clauses.add(condition);
                empty = false;
            }
        }
        if empty {
            return Ok(None);
        }
        Ok(Some(if self.negated { clauses.not() } else { clauses }))
    }
}

impl From<Filters> for Q {
    fn from(conditions: Filters) -> Self {
        Self {
            conditions,
            ..Self::default()
        }
    }
}

impl BitAnd for Q {
    type Output = Self;

    fn bitand(self, other: Self) -> Self {
        self.combine(other, Connector::And)
    }
}

impl BitOr for Q {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        self.combine(other, Connector::Or)
    }
}

impl Not for Q {
    type Output = Self;

    fn not(mut self) -> Self {
        self.negated = !self.negated;
        self
    }
}

/// What a repository read accepts as `where`: a [`Q`] tree, resolved
/// against the repository's entity, or a `SeaORM` condition already bound
/// to its columns.
#[derive(Debug, Clone)]
pub enum Where {
    /// A filter tree.
    Q(Q),
    /// A condition built with `SeaORM`'s typed columns.
    Condition(Condition),
}

impl Where {
    /// Resolve to a condition on `E`.
    ///
    /// # Errors
    ///
    /// The errors of [`Q::resolve`].
    pub fn resolve<E: EntityTrait>(&self) -> Result<Option<Condition>, AppError> {
        match self {
            Self::Q(tree) => tree.resolve::<E>(),
            Self::Condition(condition) => Ok(Some(condition.clone())),
        }
    }
}

impl From<Q> for Where {
    fn from(tree: Q) -> Self {
        Self::Q(tree)
    }
}

impl From<Condition> for Where {
    fn from(condition: Condition) -> Self {
        Self::Condition(condition)
    }
}
