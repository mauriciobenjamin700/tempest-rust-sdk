//! `BaseSchema`: the behavior every schema shares.

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

use crate::python;

/// Options of [`BaseSchema::to_dict`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ToDictOptions {
    /// Top-level keys to drop.
    pub exclude: Vec<String>,
    /// Entries merged over the result, after `exclude`.
    pub include: Map<String, Value>,
}

/// Drop every `null` entry of every object, recursively.
fn drop_nulls(value: &mut Value) {
    match value {
        Value::Object(object) => {
            object.retain(|_, entry| !entry.is_null());
            object.values_mut().for_each(drop_nulls);
        }
        Value::Array(items) => items.iter_mut().for_each(drop_nulls),
        _ => {}
    }
}

/// The behavior every schema shares, for any `Serialize` type.
///
/// Port of the Python `BaseSchema` methods. The Pydantic configuration of
/// that class maps to serde as follows:
///
/// | Pydantic | Here |
/// | --- | --- |
/// | `extra="ignore"` | serde's default: unknown keys are ignored. |
/// | `str_strip_whitespace` | the [`strip_whitespace`] deserializers. |
/// | `from_attributes` | `impl From<Model> for Schema`. |
/// | `use_enum_values` | `#[serde(rename_all = ...)]` on the enum. |
pub trait BaseSchema: Serialize {
    /// The schema as a JSON object, without `null` entries.
    ///
    /// Unlike Python's `exclude_unset`, a field that holds its default
    /// value is kept: Rust cannot tell a default from a value the client
    /// sent. A field meant as an optional filter is an `Option`.
    ///
    /// ```
    /// use serde::Serialize;
    /// use tempest_rust_sdk::{BaseSchema, ToDictOptions};
    ///
    /// #[derive(Serialize)]
    /// struct ProductFilter {
    ///     name: Option<String>,
    ///     page: u32,
    /// }
    ///
    /// let filter = ProductFilter { name: None, page: 1 };
    /// let options = ToDictOptions { exclude: vec!["page".to_owned()], ..Default::default() };
    /// assert!(filter.to_dict(&options).is_empty());
    /// ```
    fn to_dict(&self, options: &ToDictOptions) -> Map<String, Value> {
        let mut value: Value = serde_json::to_value(self).unwrap_or(Value::Null);
        drop_nulls(&mut value);
        let Value::Object(mut object) = value else {
            return options.include.clone();
        };
        object.retain(|key, _| !options.exclude.contains(key));
        object.extend(options.include.clone());
        object
    }

    /// The schema as compact JSON.
    ///
    /// # Errors
    ///
    /// Fails when a field's `Serialize` implementation fails, or a map has
    /// non-string keys.
    fn to_json(&self) -> serde_json::Result<String> {
        serde_json::to_string(self)
    }
}

impl<T: Serialize + ?Sized> BaseSchema for T {}

/// Deserializers that strip whitespace, as Pydantic's
/// `str_strip_whitespace` does.
///
/// Whitespace is what Python's `str.strip()` removes. Use them with
/// `deserialize_with`:
///
/// ```
/// use serde::Deserialize;
/// use tempest_rust_sdk::schemas::strip_whitespace;
///
/// #[derive(Deserialize)]
/// struct UserCreateSchema {
///     #[serde(deserialize_with = "strip_whitespace::string")]
///     name: String,
///     #[serde(default, deserialize_with = "strip_whitespace::option")]
///     nickname: Option<String>,
/// }
///
/// let user: UserCreateSchema =
///     serde_json::from_str(r#"{"name": "  Ada  ", "nickname": " Countess "}"#).unwrap();
/// assert_eq!(user.name, "Ada");
/// assert_eq!(user.nickname.as_deref(), Some("Countess"));
/// ```
pub mod strip_whitespace {
    use super::{Deserialize, Deserializer, python};

    /// Strip a `String`.
    ///
    /// # Errors
    ///
    /// Fails when the input is not a string.
    pub fn string<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
        let raw: String = String::deserialize(deserializer)?;
        Ok(python::strip(&raw).to_owned())
    }

    /// Strip an `Option<String>`, keeping `None` and an empty result.
    ///
    /// # Errors
    ///
    /// Fails when the input is neither a string nor `null`.
    pub fn option<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
        let raw: Option<String> = Option::deserialize(deserializer)?;
        Ok(raw.map(|value| python::strip(&value).to_owned()))
    }

    /// Strip an `Option<String>` and turn an empty result into `None`.
    ///
    /// # Errors
    ///
    /// Fails when the input is neither a string nor `null`.
    pub fn option_empty_as_none<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<String>, D::Error> {
        Ok(option(deserializer)?.filter(|value| !value.is_empty()))
    }

    /// Strip every item of a `Vec<String>`.
    ///
    /// # Errors
    ///
    /// Fails when the input is not a list of strings.
    pub fn vec<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
        let raw: Vec<String> = Vec::deserialize(deserializer)?;
        Ok(raw
            .iter()
            .map(|value| python::strip(value).to_owned())
            .collect())
    }
}
