//! `OpenPix` amounts as exact integer cents.
//!
//! The API states money in **cents**, but its document types the field as a
//! JSON `number`, so a raw payload may carry `1990.0`. [`to_cents`] narrows a
//! value that is already in cents; [`reais_to_cents`] is the other operation,
//! turning an amount in BRL into them.

use std::fmt;

use serde_json::Value;

use crate::decimal::{Decimal, ParseDecimalError};
use crate::python::{repr_float, repr_str, repr_value};

/// An amount as it arrives, in any of the types the functions here take.
///
/// There is a `From` for each, so a call reads `to_cents(1990)`,
/// `to_cents("1990")` or `to_cents(&payload["charge"]["value"])`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum OpenPixAmount<'a> {
    /// A JSON `number`, read by its shortest digits.
    Float(f64),
    /// A whole number.
    Integer(i64),
    /// Decimal text.
    Text(&'a str),
    /// An exact decimal.
    Decimal(Decimal),
    /// JSON straight off the wire.
    Json(&'a Value),
}

impl From<f64> for OpenPixAmount<'_> {
    fn from(value: f64) -> Self {
        Self::Float(value)
    }
}

impl From<i64> for OpenPixAmount<'_> {
    fn from(value: i64) -> Self {
        Self::Integer(value)
    }
}

impl From<i32> for OpenPixAmount<'_> {
    fn from(value: i32) -> Self {
        Self::Integer(i64::from(value))
    }
}

impl<'a> From<&'a str> for OpenPixAmount<'a> {
    fn from(value: &'a str) -> Self {
        Self::Text(value)
    }
}

impl<'a> From<&'a String> for OpenPixAmount<'a> {
    fn from(value: &'a String) -> Self {
        Self::Text(value)
    }
}

impl From<Decimal> for OpenPixAmount<'_> {
    fn from(value: Decimal) -> Self {
        Self::Decimal(value)
    }
}

impl<'a> From<&'a Value> for OpenPixAmount<'a> {
    fn from(value: &'a Value) -> Self {
        Self::Json(value)
    }
}

impl OpenPixAmount<'_> {
    /// Python's `repr()` of the amount, as its error messages show it.
    fn repr(&self) -> String {
        match self {
            Self::Float(value) => repr_float(*value),
            Self::Integer(value) => value.to_string(),
            Self::Text(value) => repr_str(value),
            Self::Decimal(value) => format!("Decimal('{value}')"),
            Self::Json(value) => repr_value(value),
        }
    }

    fn decimal(&self) -> Result<Decimal, ParseDecimalError> {
        match self {
            Self::Float(value) => Decimal::from_f64(*value).ok_or(ParseDecimalError::NotFinite),
            Self::Integer(value) => Ok(Decimal::from(*value)),
            Self::Text(value) => Decimal::try_from(*value),
            Self::Decimal(value) => Ok(*value),
            Self::Json(Value::String(text)) => Decimal::try_from(text.as_str()),
            Self::Json(Value::Number(number)) => match number.as_i64() {
                Some(value) => Ok(Decimal::from(value)),
                None => Decimal::from_f64(number.as_f64().unwrap_or(f64::NAN))
                    .ok_or(ParseDecimalError::NotFinite),
            },
            Self::Json(_) => Err(ParseDecimalError::Invalid),
        }
    }

    /// The finite decimal, or Python's refusal.
    fn finite(&self) -> Result<Decimal, OpenPixMoneyError> {
        self.decimal().map_err(|error| match error {
            ParseDecimalError::Invalid => OpenPixMoneyError::NotANumber(self.repr()),
            ParseDecimalError::NotFinite => OpenPixMoneyError::NotFinite(self.repr()),
        })
    }
}

/// An amount that cannot be converted: Python's `ValueError`, with the same
/// messages. A variant holds the `repr` of what was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum OpenPixMoneyError {
    /// Not a decimal number.
    NotANumber(String),
    /// `NaN` or an infinity.
    NotFinite(String),
    /// A negative value where cents were expected.
    NegativeValue(String),
    /// A value in cents with a fraction: it was probably an amount in reais.
    FractionOfCent(String),
    /// A negative amount in reais.
    NegativeAmount(String),
    /// A negative number of cents.
    NegativeCents(i64),
    /// The cents do not fit an `i64`.
    OutOfRange,
}

impl fmt::Display for OpenPixMoneyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotANumber(value) => write!(formatter, "not a number: {value}"),
            Self::NotFinite(value) => write!(formatter, "not a finite number: {value}"),
            Self::NegativeValue(value) => {
                write!(formatter, "value in cents cannot be negative: {value}")
            }
            Self::FractionOfCent(value) => write!(
                formatter,
                "value is not a whole number of cents: {value} — the field is already in cents, \
                 so a fraction means the caller is treating a reais amount as one"
            ),
            Self::NegativeAmount(amount) => {
                write!(formatter, "amount cannot be negative: {amount}")
            }
            Self::NegativeCents(cents) => write!(formatter, "cents cannot be negative: {cents}"),
            Self::OutOfRange => formatter.write_str("amount out of range"),
        }
    }
}

impl std::error::Error for OpenPixMoneyError {}

/// Narrow an `OpenPix` `value`, already in cents, to an exact integer.
///
/// Never rounds: a fraction means the field is not what the caller thinks it
/// is, and a plausible number would hide that.
///
/// ```
/// use serde_json::json;
/// use tempest_rust_sdk::integrations::payment::openpix::to_cents;
///
/// assert_eq!(to_cents(&json!(1990.0)), Ok(1990));
/// assert_eq!(to_cents("1990"), Ok(1990));
/// assert!(to_cents(19.9).is_err());
/// ```
///
/// # Errors
///
/// [`OpenPixMoneyError`] when the value is not a finite number, is negative,
/// has a fraction or does not fit an `i64`.
pub fn to_cents<'a>(value: impl Into<OpenPixAmount<'a>>) -> Result<i64, OpenPixMoneyError> {
    let value: OpenPixAmount<'a> = value.into();
    let amount: Decimal = value.finite()?;
    if amount < Decimal::from(0) {
        return Err(OpenPixMoneyError::NegativeValue(value.repr()));
    }
    let cents: Decimal = amount
        .quantize_half_up(0)
        .ok_or(OpenPixMoneyError::OutOfRange)?;
    if cents != amount {
        return Err(OpenPixMoneyError::FractionOfCent(value.repr()));
    }
    i64::try_from(cents.units()).map_err(|_| OpenPixMoneyError::OutOfRange)
}

/// Convert an amount in BRL to integer cents, rounded half up.
///
/// ```
/// use tempest_rust_sdk::integrations::payment::openpix::reais_to_cents;
///
/// assert_eq!(reais_to_cents("19.90"), Ok(1990));
/// assert_eq!(reais_to_cents(0.005), Ok(1));
/// ```
///
/// # Errors
///
/// [`OpenPixMoneyError`] when the amount is not a finite number, is negative
/// or does not fit an `i64`.
pub fn reais_to_cents<'a>(amount: impl Into<OpenPixAmount<'a>>) -> Result<i64, OpenPixMoneyError> {
    let amount: OpenPixAmount<'a> = amount.into();
    let value: Decimal = amount.finite()?;
    if value < Decimal::from(0) {
        return Err(OpenPixMoneyError::NegativeAmount(amount.repr()));
    }
    value
        .quantize_half_up(2)
        .and_then(|cents| i64::try_from(cents.units()).ok())
        .ok_or(OpenPixMoneyError::OutOfRange)
}

/// Convert integer cents to an amount in BRL, with two decimal places.
///
/// ```
/// use tempest_rust_sdk::integrations::payment::openpix::cents_to_reais;
///
/// assert_eq!(cents_to_reais(1990).unwrap().to_string(), "19.90");
/// ```
///
/// # Errors
///
/// [`OpenPixMoneyError::NegativeCents`] when `cents` is negative.
pub fn cents_to_reais(cents: i64) -> Result<Decimal, OpenPixMoneyError> {
    if cents < 0 {
        return Err(OpenPixMoneyError::NegativeCents(cents));
    }
    Ok(Decimal::new(i128::from(cents), 2))
}
