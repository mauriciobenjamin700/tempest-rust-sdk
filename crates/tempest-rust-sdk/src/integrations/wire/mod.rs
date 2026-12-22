//! What the clients generated from a provider's `OpenAPI` document share:
//! string enums, Pydantic's field constraints, lax field parsing and the
//! JSON a body goes out as.

mod field;
#[cfg(any(feature = "openpix", feature = "mercado-pago"))]
mod model;

use serde::{Deserialize, Deserializer, de};
use serde_json::Value;

pub(crate) use field::{Outgoing, Rule, WireBody, WireField};
#[cfg(any(feature = "openpix", feature = "mercado-pago"))]
pub use model::OpenEnum;
#[cfg(feature = "openpix")]
pub(crate) use model::wire_union;
#[cfg(any(feature = "openpix", feature = "mercado-pago"))]
pub(crate) use model::{
    FieldSpec, Model, Reader, body_of, debug_model, dump_model, model_from_input, serialize_model,
    wire_model, wire_read, wire_serde, wire_setter, wire_setters, wire_spec, wire_type,
};
#[cfg(any(feature = "openpix", all(feature = "mercado-pago", test)))]
pub(crate) use model::{member_of, union_from_input};

use crate::schemas::input::{FromInput, parse_input};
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
                $crate::integrations::wire::lax(deserializer)
            }
        }

        impl $crate::schemas::FromInput for $name {
            fn from_input(
                input: &::serde_json::Value,
                loc: &[$crate::schemas::Loc],
                errors: &mut $crate::schemas::input::InputErrors,
            ) -> Option<Self> {
                $crate::schemas::input::enum_member(
                    input,
                    &[$(($value, Self::$variant)),+],
                    loc,
                    errors,
                )
            }
        }

        impl $crate::integrations::wire::WireField for $name {
            fn wire(
                &self,
                _rule: &$crate::integrations::wire::Rule,
                _out: &mut $crate::integrations::wire::Outgoing,
            ) -> Option<::serde_json::Value> {
                Some(::serde_json::Value::from(self.as_str()))
            }
        }
    };
}

pub(crate) use wire_enum;

/// Deserialize a field with Pydantic's lax rules, strings stripped. The field
/// stays required: an absent one is an error even when it is an `Option`.
pub(crate) fn lax<'de, T: FromInput, D: Deserializer<'de>>(deserializer: D) -> Result<T, D::Error> {
    let value: Value = Value::deserialize(deserializer)?;
    parse_input(&value, &[]).map_err(|error| de::Error::custom(describe(&error)))
}

/// Deserialize a required field that may be `null`.
pub(crate) fn nullable<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    Option::<T>::deserialize(deserializer)
}

/// What Pydantic says of any refused email, before the reason.
const EMAIL_MESSAGE: &str = "value is not a valid email address";

/// The messages of `error`, each after its location: never the input, which
/// may be a credential or somebody's message. Two of Pydantic's messages
/// quote characters of the input after the constant part (a UUID, an email):
/// they are cut there.
pub(crate) fn describe(error: &ValidateError) -> String {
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
                let message: &str = match item.error_type.as_str() {
                    "uuid_parsing" => "Input should be a valid UUID",
                    "value_error" if item.msg.starts_with(EMAIL_MESSAGE) => EMAIL_MESSAGE,
                    _ => &item.msg,
                };
                if path.is_empty() {
                    message.to_owned()
                } else {
                    format!("{}: {message}", path.join("."))
                }
            })
            .collect::<Vec<String>>()
            .join("; "),
    }
}
