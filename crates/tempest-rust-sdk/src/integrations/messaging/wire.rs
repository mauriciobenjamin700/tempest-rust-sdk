//! What the zap-api bodies share: string enums, Pydantic's string
//! constraints and lax field parsing.

use std::sync::LazyLock;

use fancy_regex::Regex;
use serde::{Deserialize, Deserializer, de};
use serde_json::{Map, Value};

use crate::schemas::input::{FromInput, InputErrors, max_length, min_length, parse_input};
use crate::schemas::{Loc, ValidateError};

/// Declare a closed string vocabulary: Python's `BaseStrEnum`. Every member
/// compares equal to its wire value.
macro_rules! wire_enum {
    ($(#[$meta:meta])* $name:ident { $($(#[$variant_meta:meta])* $variant:ident => $value:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $name {
            $($(#[$variant_meta])* $variant),+
        }

        impl $name {
            /// Every member, in declaration order.
            pub const MEMBERS: &'static [Self] = &[$(Self::$variant),+];

            /// The value on the wire.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $value),+
                }
            }

            /// The member whose value is exactly `value`, or `None`.
            #[must_use]
            pub fn from_value(value: &str) -> Option<Self> {
                Self::MEMBERS
                    .iter()
                    .copied()
                    .find(|member| member.as_str() == value)
            }
        }

        impl ::std::fmt::Display for $name {
            fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                formatter.write_str(self.as_str())
            }
        }

        impl PartialEq<str> for $name {
            fn eq(&self, other: &str) -> bool {
                self.as_str() == other
            }
        }

        impl PartialEq<&str> for $name {
            fn eq(&self, other: &&str) -> bool {
                self.as_str() == *other
            }
        }

        impl ::serde::Serialize for $name {
            fn serialize<S: ::serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(self.as_str())
            }
        }

        impl<'de> ::serde::Deserialize<'de> for $name {
            fn deserialize<D: ::serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let value: String = ::serde::Deserialize::deserialize(deserializer)?;
                Self::from_value(&value).ok_or_else(|| {
                    ::serde::de::Error::custom(format!(
                        concat!("{} is not a ", stringify!($name)),
                        crate::python::repr_str(&value)
                    ))
                })
            }
        }
    };
}

pub(super) use wire_enum;

/// Deserialize a field with Pydantic's lax rules, strings stripped. The field
/// stays required: an absent one is an error even when it is an `Option`.
pub(super) fn lax<'de, T: FromInput, D: Deserializer<'de>>(deserializer: D) -> Result<T, D::Error> {
    let value: Value = Value::deserialize(deserializer)?;
    parse_input(&value, &[]).map_err(|error| de::Error::custom(describe(&error)))
}

/// Deserialize a required field that may be `null`.
pub(super) fn nullable<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    Option::<T>::deserialize(deserializer)
}

/// The messages of `error`, each after its location: never the input, which
/// may be somebody's message.
pub(super) fn describe(error: &ValidateError) -> String {
    match error {
        ValidateError::App(error) => error.to_string(),
        ValidateError::Fields(items) => items
            .iter()
            .map(|item| {
                let path: Vec<String> = item
                    .loc
                    .iter()
                    .map(|segment| match segment {
                        Loc::Key(key) => key.clone(),
                        Loc::Index(index) => index.to_string(),
                    })
                    .collect();
                if path.is_empty() {
                    item.msg.clone()
                } else {
                    format!("{}: {}", path.join("."), item.msg)
                }
            })
            .collect::<Vec<String>>()
            .join("; "),
    }
}

/// The constraints of a Pydantic string or list `Field`.
#[derive(Clone, Copy)]
pub(super) struct Rule {
    min_length: Option<usize>,
    max_length: Option<usize>,
    pattern: Option<&'static LazyLock<Regex>>,
}

impl Rule {
    /// No constraint.
    pub(super) const ANY: Self = Self {
        min_length: None,
        max_length: None,
        pattern: None,
    };

    /// `min_length` and `max_length`.
    pub(super) const fn length(min_length: usize, max_length: usize) -> Self {
        Self {
            min_length: Some(min_length),
            max_length: Some(max_length),
            pattern: None,
        }
    }

    /// `max_length` alone.
    pub(super) const fn at_most(max_length: usize) -> Self {
        Self {
            min_length: None,
            max_length: Some(max_length),
            pattern: None,
        }
    }

    /// `min_length` alone.
    pub(super) const fn at_least(min_length: usize) -> Self {
        Self {
            min_length: Some(min_length),
            max_length: None,
            pattern: None,
        }
    }

    /// These constraints and `pattern`.
    pub(super) const fn matching(mut self, pattern: &'static LazyLock<Regex>) -> Self {
        self.pattern = Some(pattern);
        self
    }

    /// Record the first constraint `text` breaks, in pydantic-core's order.
    fn check_text(&self, text: &String, loc: &[Loc], input: &Value, errors: &mut InputErrors) {
        let sized: bool = self
            .min_length
            .is_none_or(|bound| min_length(text, bound, loc, input, errors))
            && self
                .max_length
                .is_none_or(|bound| max_length(text, bound, loc, input, errors));
        if !sized {
            return;
        }
        if let Some(pattern) = self.pattern
            && !pattern.is_match(text).unwrap_or(false)
        {
            errors.push(
                loc,
                "string_pattern_mismatch",
                format!("String should match pattern '{}'", pattern.as_str()),
                input,
                Some(Map::from_iter([(
                    "pattern".to_owned(),
                    Value::from(pattern.as_str()),
                )])),
            );
        }
    }
}

/// A request body being checked: the wire object, strings stripped and `None`
/// left out, plus what is wrong with it.
#[derive(Default)]
pub(super) struct WireBody {
    object: Map<String, Value>,
    errors: InputErrors,
}

impl WireBody {
    /// Add `value` under `name`, checked against `rule`.
    pub(super) fn put(&mut self, name: &str, value: &impl WireField, rule: &Rule) {
        if let Some(value) = value.wire(name, rule, &mut self.errors) {
            self.object.insert(name.to_owned(), value);
        }
    }

    /// The object, or every error found.
    pub(super) fn finish(self) -> Result<Value, ValidateError> {
        self.errors.finish(Some(Value::Object(self.object)))
    }
}

/// A field of a request body.
pub(super) trait WireField {
    /// The JSON sent, or `None` for a field left off the wire.
    fn wire(&self, name: &str, rule: &Rule, errors: &mut InputErrors) -> Option<Value>;
}

impl WireField for String {
    fn wire(&self, name: &str, rule: &Rule, errors: &mut InputErrors) -> Option<Value> {
        let text: String = self.trim().to_owned();
        rule.check_text(
            &text,
            &[Loc::from(name)],
            &Value::from(self.as_str()),
            errors,
        );
        Some(Value::String(text))
    }
}

impl WireField for Option<String> {
    fn wire(&self, name: &str, rule: &Rule, errors: &mut InputErrors) -> Option<Value> {
        self.as_ref()
            .and_then(|value| value.wire(name, rule, errors))
    }
}

impl WireField for Vec<String> {
    fn wire(&self, name: &str, rule: &Rule, errors: &mut InputErrors) -> Option<Value> {
        let loc: [Loc; 1] = [Loc::from(name)];
        let input: Value = Value::from(self.as_slice());
        let _ = rule
            .min_length
            .is_none_or(|bound| min_length(self, bound, &loc, &input, errors))
            && rule
                .max_length
                .is_none_or(|bound| max_length(self, bound, &loc, &input, errors));
        Some(self.iter().map(|item| item.trim().to_owned()).collect())
    }
}
