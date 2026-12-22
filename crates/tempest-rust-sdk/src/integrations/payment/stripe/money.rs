//! Stripe's integer amounts, and the currency that gives them a scale.
//!
//! `1050` is 10.50 BRL and 1050 JPY. Dividing by 100 everywhere charges a
//! Japanese customer a hundredth of the price.

use std::convert::Infallible;
use std::fmt;

use crate::decimal::{Decimal, ParseDecimalError};
use crate::python::strip;

/// Currencies Stripe charges in whole units.
///
/// Ported from Stripe's "Zero-decimal currencies" table. Python 1.0.0 also
/// lists `ugx`, which Stripe asks for with two decimals (`500` for 5 UGX):
/// it charges a hundredth of the price there, so it is left out here.
pub const ZERO_DECIMAL_CURRENCIES: [&str; 15] = [
    "bif", "clp", "djf", "gnf", "jpy", "kmf", "krw", "mga", "pyg", "rwf", "vnd", "vuv", "xaf",
    "xof", "xpf",
];

/// Currencies with three decimal places.
///
/// Ported from Stripe's "Three-decimal currencies" table. Stripe wants the
/// last digit of these to be `0`; the conversion does not round it for you.
pub const THREE_DECIMAL_CURRENCIES: [&str; 5] = ["bhd", "jod", "kwd", "omr", "tnd"];

/// An amount that cannot be charged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StripeMoneyError {
    /// The text is not a finite decimal number.
    Invalid(ParseDecimalError),
    /// The amount does not fit the integer Stripe charges.
    OutOfRange,
}

impl fmt::Display for StripeMoneyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(error) => error.fmt(formatter),
            Self::OutOfRange => formatter.write_str("amount out of range"),
        }
    }
}

impl std::error::Error for StripeMoneyError {}

impl From<ParseDecimalError> for StripeMoneyError {
    fn from(error: ParseDecimalError) -> Self {
        Self::Invalid(error)
    }
}

impl From<Infallible> for StripeMoneyError {
    fn from(error: Infallible) -> Self {
        match error {}
    }
}

/// How many decimal places a currency has on Stripe: `0`, `3`, or `2` for
/// everything not listed. The code is read in any case.
#[must_use]
pub fn currency_exponent(currency: &str) -> u32 {
    let code: String = strip(currency).to_lowercase();
    if ZERO_DECIMAL_CURRENCIES.contains(&code.as_str()) {
        0
    } else if THREE_DECIMAL_CURRENCIES.contains(&code.as_str()) {
        3
    } else {
        2
    }
}

/// Convert an amount in major units into the integer Stripe charges, rounded
/// half up.
///
/// Takes text, an integer or a [`Decimal`]. Python also takes a `float`,
/// which cannot hold every cent; here it does not compile.
///
/// ```
/// use tempest_rust_sdk::integrations::payment::stripe::to_minor_units;
///
/// assert_eq!(to_minor_units("10.50", "BRL"), Ok(1050));
/// assert_eq!(to_minor_units(1050, "JPY"), Ok(1050));
/// ```
///
/// ```compile_fail
/// use tempest_rust_sdk::integrations::payment::stripe::to_minor_units;
///
/// let cents = to_minor_units(10.5, "BRL");
/// ```
///
/// # Errors
///
/// [`StripeMoneyError`] when the text is not a finite number or the result
/// does not fit an `i64`.
pub fn to_minor_units<A>(amount: A, currency: &str) -> Result<i64, StripeMoneyError>
where
    A: TryInto<Decimal>,
    A::Error: Into<StripeMoneyError>,
{
    let amount: Decimal = amount.try_into().map_err(Into::into)?;
    amount
        .quantize_half_up(currency_exponent(currency))
        .and_then(|value| i64::try_from(value.units()).ok())
        .ok_or(StripeMoneyError::OutOfRange)
}

/// Convert the integer Stripe reports into an amount in major units, exact.
///
/// ```
/// use tempest_rust_sdk::integrations::payment::stripe::from_minor_units;
///
/// assert_eq!(from_minor_units(1050, "BRL").to_string(), "10.50");
/// assert_eq!(from_minor_units(1050, "JPY").to_string(), "1050");
/// ```
#[must_use]
pub fn from_minor_units(amount: i64, currency: &str) -> Decimal {
    Decimal::new(i128::from(amount), currency_exponent(currency))
}

/// Render a Stripe amount as `"<value> <CODE>"` (`"10.50 BRL"`), without a
/// locale.
#[must_use]
pub fn format_amount(amount: i64, currency: &str) -> String {
    format!(
        "{} {}",
        from_minor_units(amount, currency),
        strip(currency).to_uppercase()
    )
}
