//! Exact conversion between cents and the amounts Mercado Pago states.
//!
//! Mercado Pago states money in **reais**, not cents: a JSON `number` in most
//! schemas and a decimal string in the Orders API. `OpenPix` is the opposite,
//! cents inside a float. Mixing the two is a factor-of-100 error, so convert
//! at the boundary and keep integer cents inside your own code.

use std::fmt;

use crate::decimal::{Decimal, ParseDecimalError};
use crate::python::{repr_float, repr_str};

/// An amount in reais, in any of the types [`to_cents`] takes.
///
/// There is a `From` for each, so a call reads `to_cents(19.9)` or
/// `to_cents("19.90")`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MercadoPagoAmount<'a> {
    /// A JSON `number`, read by its shortest digits: `19.9` is `19.9`, not
    /// its binary expansion.
    Float(f64),
    /// A whole number of reais.
    Integer(i64),
    /// The decimal string of the Orders API.
    Text(&'a str),
    /// An exact decimal.
    Decimal(Decimal),
}

impl From<f64> for MercadoPagoAmount<'_> {
    fn from(value: f64) -> Self {
        Self::Float(value)
    }
}

impl From<i64> for MercadoPagoAmount<'_> {
    fn from(value: i64) -> Self {
        Self::Integer(value)
    }
}

impl From<i32> for MercadoPagoAmount<'_> {
    fn from(value: i32) -> Self {
        Self::Integer(i64::from(value))
    }
}

impl<'a> From<&'a str> for MercadoPagoAmount<'a> {
    fn from(value: &'a str) -> Self {
        Self::Text(value)
    }
}

impl<'a> From<&'a String> for MercadoPagoAmount<'a> {
    fn from(value: &'a String) -> Self {
        Self::Text(value)
    }
}

impl From<Decimal> for MercadoPagoAmount<'_> {
    fn from(value: Decimal) -> Self {
        Self::Decimal(value)
    }
}

impl MercadoPagoAmount<'_> {
    /// Python's `repr()` of the amount, as its error messages show it.
    fn repr(&self) -> String {
        match self {
            Self::Float(value) => repr_float(*value),
            Self::Integer(value) => value.to_string(),
            Self::Text(value) => repr_str(value),
            Self::Decimal(value) => format!("Decimal('{value}')"),
        }
    }

    fn decimal(&self) -> Result<Decimal, ParseDecimalError> {
        match self {
            Self::Float(value) => Decimal::from_f64(*value).ok_or(ParseDecimalError::NotFinite),
            Self::Integer(value) => Ok(Decimal::from(*value)),
            Self::Text(value) => Decimal::try_from(*value),
            Self::Decimal(value) => Ok(*value),
        }
    }
}

/// An amount that cannot be converted. The messages of the negative and
/// fractional cases are Python's.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum MercadoPagoMoneyError {
    /// Not a finite decimal number.
    Invalid(ParseDecimalError),
    /// The amount in reais is negative; holds its `repr`.
    NegativeAmount(String),
    /// The amount carries a fraction of a cent; holds its `repr`.
    FractionOfCent(String),
    /// The number of cents is negative.
    NegativeCents(i64),
    /// The cents do not fit an `i64`.
    OutOfRange,
}

impl fmt::Display for MercadoPagoMoneyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(error) => error.fmt(formatter),
            Self::NegativeAmount(amount) => {
                write!(formatter, "amount must not be negative: {amount}")
            }
            Self::FractionOfCent(amount) => write!(
                formatter,
                "amount {amount} is not a whole number of cents; rounding it here would hide the \
                 mismatch"
            ),
            Self::NegativeCents(cents) => {
                write!(formatter, "cents must not be negative: {cents}")
            }
            Self::OutOfRange => formatter.write_str("amount out of range"),
        }
    }
}

impl std::error::Error for MercadoPagoMoneyError {}

/// Turn an amount Mercado Pago states in reais into exact cents.
///
/// Never rounds: a fraction of a cent means the field is not what the caller
/// thinks it is, and a plausible number would hide that.
///
/// ```
/// use tempest_rust_sdk::integrations::payment::mercado_pago::to_cents;
///
/// assert_eq!(to_cents(19.9), Ok(1990));
/// assert_eq!(to_cents("19.90"), Ok(1990));
/// assert!(to_cents("19.999").is_err());
/// ```
///
/// # Errors
///
/// [`MercadoPagoMoneyError`] when the amount is not a finite number, is
/// negative, carries a fraction of a cent or does not fit an `i64`.
pub fn to_cents<'a>(
    amount: impl Into<MercadoPagoAmount<'a>>,
) -> Result<i64, MercadoPagoMoneyError> {
    let amount: MercadoPagoAmount<'a> = amount.into();
    let value: Decimal = amount.decimal().map_err(MercadoPagoMoneyError::Invalid)?;
    if value < Decimal::from(0) {
        return Err(MercadoPagoMoneyError::NegativeAmount(amount.repr()));
    }
    let cents: Decimal = value
        .quantize_half_up(2)
        .ok_or(MercadoPagoMoneyError::OutOfRange)?;
    if cents != value {
        return Err(MercadoPagoMoneyError::FractionOfCent(amount.repr()));
    }
    i64::try_from(cents.units()).map_err(|_| MercadoPagoMoneyError::OutOfRange)
}

/// A decoded JSON amount in cents: a string or a number, never a bool.
///
/// The error is the text Python shows after the dash.
pub(crate) fn value_cents(amount: &serde_json::Value) -> Result<i64, String> {
    use serde_json::Value;

    let cents: Result<i64, MercadoPagoMoneyError> = match amount {
        Value::String(text) => to_cents(text),
        Value::Number(number) => match number.as_i64() {
            Some(integer) => to_cents(integer),
            None => to_cents(number.as_f64().unwrap_or(f64::NAN)),
        },
        _ => return Err("not a decimal number".to_owned()),
    };
    cents.map_err(|error| error.to_string())
}

/// Turn exact cents into the amount Mercado Pago expects, with two places.
///
/// ```
/// use tempest_rust_sdk::integrations::payment::mercado_pago::from_cents;
///
/// assert_eq!(from_cents(1990).unwrap().to_string(), "19.90");
/// ```
///
/// # Errors
///
/// [`MercadoPagoMoneyError::NegativeCents`] when `cents` is negative.
pub fn from_cents(cents: i64) -> Result<Decimal, MercadoPagoMoneyError> {
    if cents < 0 {
        return Err(MercadoPagoMoneyError::NegativeCents(cents));
    }
    Ok(Decimal::new(i128::from(cents), 2))
}

/// Render an amount for a log line or a receipt: two decimal places and no
/// currency symbol (`"19.90"`).
///
/// # Errors
///
/// [`MercadoPagoMoneyError::NegativeCents`] when `cents` is negative.
pub fn format_amount(cents: i64) -> Result<String, MercadoPagoMoneyError> {
    from_cents(cents).map(|amount| amount.to_string())
}
