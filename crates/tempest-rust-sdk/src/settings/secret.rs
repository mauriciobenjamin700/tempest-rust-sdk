//! `SecretStr`: a string that never prints.

use std::fmt;

use serde::{Serialize, Serializer};
use serde_json::Value;

use super::SettingsField;
use crate::schemas::Loc;
use crate::schemas::input::{FromInput, InputErrors};

/// What a non-empty secret prints as, Pydantic's mask.
const MASK: &str = "**********";

/// A secret string: Pydantic's `SecretStr`.
///
/// `Debug`, `Display` and serialization (`model_dump`) print `**********`,
/// or nothing when the secret is empty, so a settings object can be logged
/// whole. Read the value with
/// [`get_secret_value`](Self::get_secret_value) where it is used.
///
/// Parsed like a settings string: surrounding whitespace is stripped.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct SecretStr(String);

impl SecretStr {
    /// Wrap a secret.
    #[must_use]
    pub fn new(secret: impl Into<String>) -> Self {
        Self(secret.into())
    }

    /// The secret itself.
    #[must_use]
    pub fn get_secret_value(&self) -> &str {
        &self.0
    }

    /// The mask: `**********`, or `""` for an empty secret.
    const fn masked(&self) -> &'static str {
        if self.0.is_empty() { "" } else { MASK }
    }
}

impl fmt::Debug for SecretStr {
    /// `SecretStr('**********')`, as Python's `repr`.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "SecretStr('{}')", self.masked())
    }
}

impl fmt::Display for SecretStr {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.masked())
    }
}

impl Serialize for SecretStr {
    /// The mask, as `model_dump(mode="json")` writes it.
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.masked())
    }
}

impl From<&str> for SecretStr {
    fn from(secret: &str) -> Self {
        Self::new(secret)
    }
}

impl From<String> for SecretStr {
    fn from(secret: String) -> Self {
        Self(secret)
    }
}

impl FromInput for SecretStr {
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        String::from_input(input, loc, errors).map(Self)
    }
}

impl SettingsField for SecretStr {}
