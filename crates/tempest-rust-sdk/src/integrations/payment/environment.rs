//! Which `OpenPix` host a client talks to. Apart from the `openpix` module
//! because the settings mixin reads it without that feature.

use std::fmt;

use serde::{Serialize, Serializer};
use serde_json::Value;

use crate::schemas::Loc;
use crate::schemas::input::{FromInput, InputErrors, literal};

/// An `OpenPix` API environment: `OPENPIX_ENVIRONMENT`, the Python
/// `Literal["production", "sandbox"]`.
///
/// The hosts are one word apart, on a URL that carries live money.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum OpenPixEnvironmentEnum {
    /// Live money: `https://api.woovi.com`.
    Production,
    /// The test environment: `https://api.woovi-sandbox.com`.
    #[default]
    Sandbox,
}

impl OpenPixEnvironmentEnum {
    /// Every member, in declaration order.
    pub const MEMBERS: &'static [Self] = &[Self::Production, Self::Sandbox];

    const CHOICES: [(&'static str, Self); 2] =
        [("production", Self::Production), ("sandbox", Self::Sandbox)];

    /// The member's value.
    #[must_use]
    pub const fn value(self) -> &'static str {
        match self {
            Self::Production => "production",
            Self::Sandbox => "sandbox",
        }
    }

    /// The member whose value is exactly `value`.
    #[must_use]
    pub fn from_value(value: &str) -> Option<Self> {
        Self::MEMBERS
            .iter()
            .copied()
            .find(|member| member.value() == value)
    }

    /// The API base URL of this environment, with no trailing slash.
    #[must_use]
    pub const fn base_url(self) -> &'static str {
        match self {
            Self::Production => "https://api.woovi.com",
            Self::Sandbox => "https://api.woovi-sandbox.com",
        }
    }
}

impl fmt::Display for OpenPixEnvironmentEnum {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.value())
    }
}

impl Serialize for OpenPixEnvironmentEnum {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.value())
    }
}

impl FromInput for OpenPixEnvironmentEnum {
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        literal(input, &Self::CHOICES, loc, errors)
    }
}
