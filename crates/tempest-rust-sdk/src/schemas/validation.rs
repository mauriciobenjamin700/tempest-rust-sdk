//! Schema validation with Pydantic-shaped errors.

use std::fmt::Display;

use serde::Serialize;
use serde_json::{Map, Value};

use crate::exceptions::AppError;

/// One segment of an error location: a key or a list index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum Loc {
    /// A field or map key.
    Key(String),
    /// A list index.
    Index(usize),
}

impl From<&str> for Loc {
    fn from(key: &str) -> Self {
        Self::Key(key.to_owned())
    }
}

impl From<usize> for Loc {
    fn from(index: usize) -> Self {
        Self::Index(index)
    }
}

/// One validation error, in the shape Pydantic reports it.
///
/// `type` is the stable identifier a client branches on
/// (`greater_than_equal`, `string_too_short`, …), and `ctx` holds the bound
/// that failed. Serializes with the keys in Pydantic's order.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ValidationErrorItem {
    /// The Pydantic error type.
    #[serde(rename = "type")]
    pub error_type: String,
    /// Where the error is, from the schema root.
    pub loc: Vec<Loc>,
    /// The Pydantic message.
    pub msg: String,
    /// The value that failed.
    pub input: Value,
    /// The constraint that failed, when there is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ctx: Option<Map<String, Value>>,
}

/// Why a schema is invalid.
#[derive(Debug, Clone, PartialEq)]
pub enum ValidateError {
    /// Field constraints failed. Answered as a 422 listing every item.
    Fields(Vec<ValidationErrorItem>),
    /// A validator raised an application exception. As in Pydantic, it
    /// stops validation and the field errors collected so far are dropped.
    App(Box<AppError>),
}

impl From<AppError> for ValidateError {
    fn from(error: AppError) -> Self {
        Self::App(Box::new(error))
    }
}

/// A schema that checks its own constraints after deserialization.
pub trait Validate {
    /// Check every constraint, collecting field errors in field order.
    ///
    /// # Errors
    ///
    /// [`ValidateError::Fields`] when constraints fail, or
    /// [`ValidateError::App`] when a validator raises an exception.
    fn validate(&self) -> Result<(), ValidateError>;
}

/// Turn collected field errors into the validation result.
///
/// # Errors
///
/// [`ValidateError::Fields`] when `errors` is not empty.
pub fn validation_result(errors: Vec<ValidationErrorItem>) -> Result<(), ValidateError> {
    if errors.is_empty() {
        Ok(())
    } else {
        Err(ValidateError::Fields(errors))
    }
}

/// Build one error item with a single-key `ctx`.
fn item(
    loc: &str,
    error_type: &str,
    msg: String,
    input: Value,
    ctx_key: &str,
    ctx_value: Value,
) -> ValidationErrorItem {
    let mut ctx: Map<String, Value> = Map::new();
    ctx.insert(ctx_key.to_owned(), ctx_value);
    ValidationErrorItem {
        error_type: error_type.to_owned(),
        loc: vec![Loc::from(loc)],
        msg,
        input,
        ctx: Some(ctx),
    }
}

/// Pydantic's `ge`: `value` must be at least `bound`.
#[must_use]
pub fn ge<T>(loc: &str, value: T, bound: T) -> Option<ValidationErrorItem>
where
    T: PartialOrd + Display + Into<Value>,
{
    (value < bound).then(|| {
        item(
            loc,
            "greater_than_equal",
            format!("Input should be greater than or equal to {bound}"),
            value.into(),
            "ge",
            bound.into(),
        )
    })
}

/// Pydantic's `le`: `value` must be at most `bound`.
#[must_use]
pub fn le<T>(loc: &str, value: T, bound: T) -> Option<ValidationErrorItem>
where
    T: PartialOrd + Display + Into<Value>,
{
    (value > bound).then(|| {
        item(
            loc,
            "less_than_equal",
            format!("Input should be less than or equal to {bound}"),
            value.into(),
            "le",
            bound.into(),
        )
    })
}

/// The Pydantic plural of "character".
fn characters(count: usize) -> &'static str {
    if count == 1 {
        "character"
    } else {
        "characters"
    }
}

/// Pydantic's `min_length` on a string, counted in characters.
#[must_use]
pub fn min_length(loc: &str, value: &str, bound: usize) -> Option<ValidationErrorItem> {
    (value.chars().count() < bound).then(|| {
        item(
            loc,
            "string_too_short",
            format!("String should have at least {bound} {}", characters(bound)),
            value.into(),
            "min_length",
            bound.into(),
        )
    })
}

/// Pydantic's `max_length` on a string, counted in characters.
#[must_use]
pub fn max_length(loc: &str, value: &str, bound: usize) -> Option<ValidationErrorItem> {
    (value.chars().count() > bound).then(|| {
        item(
            loc,
            "string_too_long",
            format!("String should have at most {bound} {}", characters(bound)),
            value.into(),
            "max_length",
            bound.into(),
        )
    })
}
