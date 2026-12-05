//! Text search requests.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::exceptions::{AppError, Details, ValidationException};
use crate::python;
use crate::schemas::base::strip_whitespace;
use crate::schemas::validation::{
    Validate, ValidateError, ValidationErrorItem, max_length, min_length, validation_result,
};

/// Longest `q` accepted, in characters.
pub const DEFAULT_MAX_SEARCH_TERM: usize = 256;

/// Per-endpoint settings of a search request.
pub trait SearchConfig {
    /// Columns `fields` may name. `None` accepts any column.
    const SEARCHABLE_COLUMNS: Option<&'static [&'static str]> = None;
}

/// The Python default: any column.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DefaultSearchConfig;

impl SearchConfig for DefaultSearchConfig {}

/// A text search: the term and the columns to look in.
///
/// `q` is stripped before its length is checked, so `"   "` is too short.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaseSearchSchema {
    /// Text to look for.
    #[serde(deserialize_with = "strip_whitespace::string")]
    pub q: String,
    /// Columns to search. Empty uses the endpoint's default.
    #[serde(default, deserialize_with = "strip_whitespace::vec")]
    pub fields: Vec<String>,
}

impl BaseSearchSchema {
    /// Validate against an endpoint's [`SearchConfig`].
    ///
    /// # Errors
    ///
    /// [`ValidateError::Fields`] when `q` is empty or longer than
    /// [`DEFAULT_MAX_SEARCH_TERM`], [`ValidateError::App`] with a
    /// [`ValidationException`] when `fields` names a column outside
    /// [`SearchConfig::SEARCHABLE_COLUMNS`].
    pub fn validate_with<C: SearchConfig>(&self) -> Result<(), ValidateError> {
        let mut errors: Vec<ValidationErrorItem> = Vec::new();
        errors.extend(
            min_length("q", &self.q, 1)
                .or_else(|| max_length("q", &self.q, DEFAULT_MAX_SEARCH_TERM)),
        );
        if let Some(allowed) = C::SEARCHABLE_COLUMNS
            && let Some(name) = self
                .fields
                .iter()
                .find(|name| !allowed.contains(&name.as_str()))
        {
            let mut sorted: Vec<&str> = allowed.to_vec();
            sorted.sort_unstable();
            let mut details: Details = Details::new();
            details.insert("field".to_owned(), Value::from(name.as_str()));
            details.insert("allowed".to_owned(), Value::from(sorted));
            return Err(ValidateError::from(AppError::from(ValidationException {
                message: Some(format!(
                    "{} is not a searchable column",
                    python::repr_str(name)
                )),
                details,
                ..Default::default()
            })));
        }
        validation_result(errors)
    }
}

impl Validate for BaseSearchSchema {
    fn validate(&self) -> Result<(), ValidateError> {
        self.validate_with::<DefaultSearchConfig>()
    }
}
