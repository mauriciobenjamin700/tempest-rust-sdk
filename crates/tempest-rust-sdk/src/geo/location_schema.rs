//! A Brazilian city and state checked at the API edge: `BRLocationSchema`
//! of `tempest_fastapi_sdk.geo.location`.

use serde::Serialize;
use serde_json::{Map, Value};

use super::location::{BR_CITY_MAX_LENGTH, resolve_br_municipality};
use super::municipalities::Municipality;
use crate::locations::UfEnum;
use crate::schemas::constraints::{max_length, min_length};
use crate::schemas::input::{FromInput, InputErrors, Schema, not_an_object, value_error};
use crate::schemas::{Loc, ValidateError};

/// The fields as they arrive, before the city is stripped, measured and
/// resolved.
#[derive(crate::Schema)]
struct RawBrLocation {
    city: String,
    state: UfEnum,
    #[expect(
        dead_code,
        reason = "parsed so a non-integer code fails as in Pydantic, then overwritten"
    )]
    city_ibge_code: Option<u32>,
}

/// Pydantic's `str_strip_whitespace` then `min_length=1` and
/// `max_length=BR_CITY_MAX_LENGTH` on a string `city`: the length of the
/// stripped text, reported with the text as sent. Whether it passed.
fn city_fits(object: &Map<String, Value>, loc: &[Loc], errors: &mut InputErrors) -> bool {
    let Some(Value::String(sent)) = object.get("city") else {
        return true;
    };
    let city: &str = sent.trim();
    let problem =
        min_length("city", city, 1).or_else(|| max_length("city", city, BR_CITY_MAX_LENGTH));
    match problem {
        Some(mut item) => {
            item.input = Value::from(sent.clone());
            errors.absorb(loc, ValidateError::Fields(vec![item]));
            false
        }
        None => true,
    }
}

/// A Brazilian city and state, checked at the API edge:
/// `BRLocationSchema`.
///
/// The city must exist in the state; an unknown one fails validation with
/// a `value_error` at the schema root, so a route answers `422` before the
/// handler runs. On success `city` holds the official spelling and
/// `city_ibge_code` is filled; any code sent is overwritten.
///
/// ```
/// use serde_json::json;
/// use tempest_rust_sdk::Schema;
/// use tempest_rust_sdk::geo::BrLocationSchema;
/// use tempest_rust_sdk::locations::UfEnum;
///
/// let place = BrLocationSchema::model_validate(&json!({"city": " sao paulo ", "state": "SP"})).unwrap();
/// assert_eq!(place.city, "São Paulo");
/// assert_eq!(place.state, UfEnum::SP);
/// assert_eq!(place.city_ibge_code, Some(3550308));
/// assert!(BrLocationSchema::model_validate(&json!({"city": "Atlantis", "state": "SP"})).is_err());
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BrLocationSchema {
    /// The city; replaced by its official IBGE name.
    pub city: String,
    /// The state.
    pub state: UfEnum,
    /// Filled by validation.
    pub city_ibge_code: Option<u32>,
}

impl BrLocationSchema {
    /// Resolve `raw`, recording Python's `ValueError` at `loc` with
    /// `input` when the state has no such city.
    fn resolved(
        raw: &RawBrLocation,
        loc: &[Loc],
        input: &Value,
        errors: &mut InputErrors,
    ) -> Option<Self> {
        match resolve_br_municipality(raw.city.trim(), raw.state.value(), None) {
            Ok(municipality) => {
                let municipality: &Municipality = municipality;
                Some(Self {
                    city: municipality.name.clone(),
                    state: raw.state,
                    city_ibge_code: Some(municipality.ibge_code),
                })
            }
            Err(error) => {
                value_error(loc, input, &error.to_string(), errors);
                None
            }
        }
    }
}

impl Schema for BrLocationSchema {
    const FIELDS: &'static [(&'static str, bool)] = RawBrLocation::FIELDS;

    fn from_object(
        object: &Map<String, Value>,
        loc: &[Loc],
        errors: &mut InputErrors,
        missing_input: &Value,
    ) -> Option<Self> {
        let fits: bool = city_fits(object, loc, errors);
        let raw: RawBrLocation = RawBrLocation::from_object(object, loc, errors, missing_input)?;
        if !fits {
            return None;
        }
        Self::resolved(&raw, loc, &Value::Object(object.clone()), errors)
    }
}

impl FromInput for BrLocationSchema {
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        match input {
            Value::Object(object) => Self::from_object(object, loc, errors, input),
            other => {
                not_an_object(loc, other, errors);
                None
            }
        }
    }
}
