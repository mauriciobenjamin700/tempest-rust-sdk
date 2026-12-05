//! Portable text search: the port of `like_search_condition`.

use std::str::FromStr;

use sea_orm::sea_query::{Condition, Expr, ExprTrait, Func, LikeExpr};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::db::filters::escape_like;
use crate::db::model::TempestModel;
use crate::exceptions::{AppError, Details, ValidationException};
use crate::python;

/// Columns no search may name, whatever the model declares.
///
/// Ported from `tempest_fastapi_sdk`'s `_ALWAYS_SECRET_COLUMNS`.
pub const ALWAYS_SECRET_COLUMNS: [&str; 1] = ["hashed_password"];

/// Whether every token must match, or any one is enough.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TokenMatchEnum {
    /// Every token must match some column.
    #[default]
    All,
    /// One matching token is enough.
    Any,
}

/// Split a search term on whitespace, as Python's `str.split()`.
#[must_use]
pub fn tokenize(term: &str) -> Vec<&str> {
    term.split(python::is_python_whitespace)
        .filter(|token| !token.is_empty())
        .collect()
}

/// Resolve a column name a search may use.
///
/// # Errors
///
/// [`ValidationException`] when the name is not a column of `E`, is
/// secret (`hashed_password`, [`TempestModel::SECRET_COLUMNS`]) or is
/// outside `searchable`. `details.allowed` lists `searchable` minus the
/// secret columns, sorted.
pub fn resolve_search_column<E: TempestModel>(
    name: &str,
    searchable: Option<&[String]>,
) -> Result<E::Column, AppError> {
    let secret = |candidate: &str| {
        ALWAYS_SECRET_COLUMNS.contains(&candidate) || E::SECRET_COLUMNS.contains(&candidate)
    };
    let column: Option<E::Column> = if name.chars().any(char::is_uppercase) {
        None
    } else {
        E::Column::from_str(name).ok()
    };
    if let Some(column) = column
        && !secret(name)
        && searchable.is_none_or(|allowed| allowed.iter().any(|item| item == name))
    {
        return Ok(column);
    }
    let mut details: Details = Details::new();
    details.insert("field".to_owned(), Value::from(name));
    if let Some(allowed) = searchable {
        let mut visible: Vec<&str> = allowed
            .iter()
            .map(String::as_str)
            .filter(|item| !secret(item))
            .collect();
        visible.sort_unstable();
        visible.dedup();
        details.insert("allowed".to_owned(), Value::from(visible));
    }
    Err(ValidationException {
        message: Some(format!(
            "{} has no searchable column {}",
            python::repr_str(E::MODEL_NAME),
            python::repr_str(name)
        )),
        details,
        ..Default::default()
    }
    .into())
}

/// The condition of a text search over `fields`.
///
/// Each whitespace-separated token must appear, case-insensitively and
/// literally, in at least one of the columns; [`TokenMatchEnum::Any`]
/// asks for one token instead of all. A term with no token is `None`: no
/// filter, so a blank search box lists everything.
///
/// # Errors
///
/// [`ValidationException`] when `fields` is empty or names a column
/// [`resolve_search_column`] refuses.
pub fn like_search_condition<E: TempestModel>(
    term: &str,
    fields: &[&str],
    token_match: TokenMatchEnum,
    searchable: Option<&[String]>,
) -> Result<Option<Condition>, AppError> {
    if fields.is_empty() {
        let mut details: Details = Details::new();
        details.insert("model".to_owned(), Value::from(E::MODEL_NAME));
        return Err(ValidationException {
            message: Some("A text search needs at least one column to search".to_owned()),
            details,
            ..Default::default()
        }
        .into());
    }
    let columns: Vec<E::Column> = fields
        .iter()
        .map(|field| resolve_search_column::<E>(field, searchable))
        .collect::<Result<_, _>>()?;
    let tokens: Vec<&str> = tokenize(term);
    if tokens.is_empty() {
        return Ok(None);
    }
    let mut combined: Condition = match token_match {
        TokenMatchEnum::All => Condition::all(),
        TokenMatchEnum::Any => Condition::any(),
    };
    for token in tokens {
        let pattern: String = format!("%{}%", escape_like(token)).to_lowercase();
        let mut any_column: Condition = Condition::any();
        for column in &columns {
            let lowered: Expr = Func::lower(Expr::col((E::default(), *column))).into();
            any_column = any_column.add(lowered.like(LikeExpr::new(pattern.clone()).escape('\\')));
        }
        combined = combined.add(any_column);
    }
    Ok(Some(combined))
}
