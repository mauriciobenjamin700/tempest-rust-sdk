//! Portable text search: the port of `like_search_condition`.

use std::str::FromStr;

use sea_orm::DatabaseBackend;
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

/// A PostgreSQL text-search configuration: the stemming language.
///
/// Every value is a bare lowercase name, so it is inlined into the SQL
/// safely, as Python's `_regconfig` checks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TextSearchLanguageEnum {
    /// `"simple"`.
    Simple,
    /// `"danish"`.
    Danish,
    /// `"dutch"`.
    Dutch,
    /// `"english"`.
    English,
    /// `"finnish"`.
    Finnish,
    /// `"french"`.
    French,
    /// `"german"`.
    German,
    /// `"hungarian"`.
    Hungarian,
    /// `"italian"`.
    Italian,
    /// `"norwegian"`.
    Norwegian,
    #[default]
    /// `"portuguese"`.
    Portuguese,
    /// `"romanian"`.
    Romanian,
    /// `"russian"`.
    Russian,
    /// `"spanish"`.
    Spanish,
    /// `"swedish"`.
    Swedish,
    /// `"turkish"`.
    Turkish,
}

impl TextSearchLanguageEnum {
    /// The configuration name.
    #[must_use]
    pub const fn value(self) -> &'static str {
        match self {
            Self::Simple => "simple",
            Self::Danish => "danish",
            Self::Dutch => "dutch",
            Self::English => "english",
            Self::Finnish => "finnish",
            Self::French => "french",
            Self::German => "german",
            Self::Hungarian => "hungarian",
            Self::Italian => "italian",
            Self::Norwegian => "norwegian",
            Self::Portuguese => "portuguese",
            Self::Romanian => "romanian",
            Self::Russian => "russian",
            Self::Spanish => "spanish",
            Self::Swedish => "swedish",
            Self::Turkish => "turkish",
        }
    }
}

/// The weight of a column in the `ts_rank` score; `A` ranks highest.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TextSearchWeightEnum {
    /// `"A"`.
    A,
    /// `"B"`.
    B,
    /// `"C"`.
    C,
    #[default]
    /// `"D"`.
    D,
}

impl TextSearchWeightEnum {
    /// The weight letter.
    #[must_use]
    pub const fn value(self) -> &'static str {
        match self {
            Self::A => "A",
            Self::B => "B",
            Self::C => "C",
            Self::D => "D",
        }
    }
}

/// How a full-text search stems and weighs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FullTextOptions {
    /// Stemming configuration.
    pub language: TextSearchLanguageEnum,
    /// Weight per column name; a column left out weighs `D`. Empty
    /// concatenates the columns into one document.
    pub weights: Vec<(String, TextSearchWeightEnum)>,
}

/// Whether `backend` has full-text search: PostgreSQL only.
#[must_use]
pub fn supports_full_text(backend: DatabaseBackend) -> bool {
    backend == DatabaseBackend::Postgres
}

/// The `tsvector` of `fields` as SQL text over `$1..$n` placeholders and
/// its column operands: Python's `_tsvector`. Weighted, it is a `||` chain;
/// `weighted` says so, for the caller to parenthesize it before `@@`, as
/// SQLAlchemy does.
fn tsvector<E: TempestModel>(
    fields: &[&str],
    options: &FullTextOptions,
    searchable: Option<&[String]>,
) -> Result<(String, Vec<Expr>), AppError> {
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
    let language: &str = options.language.value();
    let mut documents: Vec<Expr> = Vec::new();
    for field in fields {
        let column: E::Column = resolve_search_column::<E>(field, searchable)?;
        documents.push(Func::coalesce([Expr::col((E::default(), column)), Expr::val("")]).into());
    }
    if options.weights.is_empty() {
        let placeholders: Vec<String> = (1..=documents.len()).map(|at| format!("${at}")).collect();
        let sql: String = format!(
            "to_tsvector('{language}', concat_ws(' ', {}))",
            placeholders.join(", ")
        );
        return Ok((sql, documents));
    }
    let parts: Vec<String> = fields
        .iter()
        .enumerate()
        .map(|(at, field)| {
            let weight: TextSearchWeightEnum = options
                .weights
                .iter()
                .find(|(name, _)| name == field)
                .map_or(TextSearchWeightEnum::D, |(_, weight)| *weight);
            format!(
                "setweight(to_tsvector('{language}', ${}), '{}')",
                at + 1,
                weight.value()
            )
        })
        .collect();
    Ok((parts.join(" || "), documents))
}

/// The full-text condition: `tsvector @@ websearch_to_tsquery(term)` on
/// PostgreSQL, [`like_search_condition`] elsewhere. `None` for a blank
/// term. Python's `full_text_condition`.
///
/// # Errors
///
/// The [`like_search_condition`] errors.
pub fn full_text_condition<E: TempestModel>(
    term: &str,
    fields: &[&str],
    options: &FullTextOptions,
    backend: DatabaseBackend,
    token_match: TokenMatchEnum,
    searchable: Option<&[String]>,
) -> Result<Option<Condition>, AppError> {
    if !supports_full_text(backend) {
        return like_search_condition::<E>(term, fields, token_match, searchable);
    }
    if tokenize(term).is_empty() {
        return Ok(None);
    }
    let (vector, mut operands) = tsvector::<E>(fields, options, searchable)?;
    let vector: String = if options.weights.is_empty() {
        vector
    } else {
        format!("({vector})")
    };
    let language: &str = options.language.value();
    let term_at: usize = operands.len() + 1;
    operands.push(Expr::val(term));
    let matched: Expr = Expr::cust_with_exprs(
        format!("{vector} @@ websearch_to_tsquery('{language}', ${term_at})"),
        operands,
    );
    Ok(Some(Condition::all().add(matched)))
}

/// The relevance score, `ts_rank(tsvector, query)`, on PostgreSQL; `None`
/// elsewhere or for a blank term. Python's `full_text_rank`.
///
/// # Errors
///
/// The [`like_search_condition`] errors.
pub fn full_text_rank<E: TempestModel>(
    term: &str,
    fields: &[&str],
    options: &FullTextOptions,
    backend: DatabaseBackend,
    searchable: Option<&[String]>,
) -> Result<Option<Expr>, AppError> {
    if !supports_full_text(backend) || tokenize(term).is_empty() {
        return Ok(None);
    }
    let (vector, mut operands) = tsvector::<E>(fields, options, searchable)?;
    let language: &str = options.language.value();
    let term_at: usize = operands.len() + 1;
    operands.push(Expr::val(term));
    Ok(Some(Expr::cust_with_exprs(
        format!("ts_rank({vector}, websearch_to_tsquery('{language}', ${term_at}))"),
        operands,
    )))
}
