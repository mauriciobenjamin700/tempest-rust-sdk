//! Pix vocabulary: the part of `tempest_fastapi_sdk.utils.regex` the
//! wallet needs.
//!
//! Python's `utils` is ported on demand, with the code that uses it; the
//! key detection and normalization (`detect_pix_key_type`,
//! `normalize_pix_key`) join this module when a port needs them.

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::schemas::Loc;
use crate::schemas::input::{FromInput, InputErrors, enum_member};

/// The five kinds of Pix key defined by BACEN: `PixKeyType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PixKeyType {
    /// `cpf`: an 11-digit CPF (individual taxpayer id).
    Cpf,
    /// `cnpj`: a 14-digit CNPJ (company taxpayer id).
    Cnpj,
    /// `email`: an e-mail address.
    Email,
    /// `phone`: an E.164 phone (`+55` + DDD + number).
    Phone,
    /// `random`: a random key (EVP), a UUID.
    Random,
}

impl PixKeyType {
    /// Every member, in declaration order.
    pub const MEMBERS: [Self; 5] = [
        Self::Cpf,
        Self::Cnpj,
        Self::Email,
        Self::Phone,
        Self::Random,
    ];

    /// The member's value, as Python's `str()` writes it.
    #[must_use]
    pub const fn value(self) -> &'static str {
        match self {
            Self::Cpf => "cpf",
            Self::Cnpj => "cnpj",
            Self::Email => "email",
            Self::Phone => "phone",
            Self::Random => "random",
        }
    }

    /// The member whose value is exactly `value`.
    #[must_use]
    pub fn from_value(value: &str) -> Option<Self> {
        Self::MEMBERS
            .into_iter()
            .find(|member| member.value() == value)
    }
}

impl fmt::Display for PixKeyType {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.value())
    }
}

impl FromInput for PixKeyType {
    /// Pydantic's enum validation: the exact value, or an `enum` error
    /// listing every value.
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        let choices: [(&str, Self); 5] = Self::MEMBERS.map(|member| (member.value(), member));
        enum_member(input, &choices, loc, errors)
    }
}
