//! The decimal number a grid cell is made of: the part of Python's
//! `decimal.Decimal` the grid uses, exact and without float drift.

use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::str::FromStr;

use serde::{Serialize, Serializer};
use serde_json::Value;

use crate::schemas::Loc;
use crate::schemas::input::{FromInput, InputErrors, InputKind};

/// Digits of the default `decimal` context: a result longer than this is
/// Python's `InvalidOperation`.
pub(super) const CONTEXT_PRECISION: u32 = 28;

/// The smallest exponent a quantized result can take: `Etiny` of the
/// default `decimal` context (`Emin - prec + 1`).
const CONTEXT_ETINY: i64 = -999_999 - 27;

/// A finite decimal number, `coefficient × 10^exponent` with a sign: the
/// `Decimal` of [`GridCellSchema`](super::GridCellSchema).
///
/// Equality, ordering and hashing go by value, as Python's: `1.0`, `1.00`
/// and `1E+0` are the same key. The text form keeps the exponent and is
/// Python's `str()` (`"-23.55"`, `"0E-8"`, `"-1E+1"`), which is also how a
/// cell serializes. The coefficient holds up to 38 digits; a longer input
/// does not parse.
///
/// ```
/// use tempest_rust_sdk::geo::GridDecimal;
///
/// let value: GridDecimal = "-23.550".parse().expect("decimal");
/// assert_eq!(value.to_string(), "-23.550");
/// assert_eq!(value, GridDecimal::new(-2355, 2));
/// ```
#[derive(Debug, Clone, Copy)]
pub struct GridDecimal {
    negative: bool,
    coefficient: u128,
    exponent: i32,
}

/// Text that is not a finite decimal number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseGridDecimalError {
    /// Not a decimal number at all: Pydantic's `decimal_parsing`.
    Invalid,
    /// `NaN` or an infinity, which Python parses and the grid refuses:
    /// Pydantic's `finite_number`.
    NotFinite,
}

impl fmt::Display for ParseGridDecimalError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Invalid => "Input should be a valid decimal",
            Self::NotFinite => "Input should be a finite number",
        })
    }
}

impl std::error::Error for ParseGridDecimalError {}

fn digits(value: u128) -> u32 {
    value.checked_ilog10().map_or(1, |log| log + 1)
}

impl GridDecimal {
    /// `units × 10^-decimal_places`: `GridDecimal::new(-2355, 2)` is
    /// `-23.55`.
    ///
    /// # Panics
    ///
    /// When `decimal_places` is above `i32::MAX`.
    #[must_use]
    pub fn new(units: i128, decimal_places: u32) -> Self {
        let exponent: i32 = i32::try_from(decimal_places).expect("decimal_places fits i32");
        Self {
            negative: units < 0,
            coefficient: units.unsigned_abs(),
            exponent: -exponent,
        }
    }

    /// The exponent of the last digit: `-2` for `-23.55`.
    #[must_use]
    pub const fn exponent(&self) -> i32 {
        self.exponent
    }

    /// Whether the value is zero, of either sign.
    #[must_use]
    pub const fn is_zero(&self) -> bool {
        self.coefficient == 0
    }

    /// The nearest `f64`, as Python's `float(Decimal)`.
    #[must_use]
    pub fn to_f64(&self) -> f64 {
        self.to_string().parse::<f64>().unwrap_or(f64::NAN)
    }

    /// `Decimal(str(value))`: the shortest digits that round-trip the
    /// float. `None` for `NaN` and the infinities.
    pub(super) fn from_f64(value: f64) -> Option<Self> {
        if !value.is_finite() {
            return None;
        }
        crate::python::repr_float(value).parse().ok()
    }

    /// The signed coefficient, for values that share one exponent.
    pub(super) fn units(&self) -> i128 {
        let magnitude: i128 = i128::try_from(self.coefficient).expect("quantized fits i128");
        if self.negative { -magnitude } else { magnitude }
    }

    /// `quantize(Decimal(1).scaleb(-decimal_places), ROUND_HALF_UP)`, then
    /// `-0` turned into `0`. `None` is Python's `InvalidOperation`: the
    /// result needs more than 28 digits, or the exponent is below `Etiny`.
    pub(super) fn quantize_half_up(&self, decimal_places: u32) -> Option<Self> {
        let target: i64 = -i64::from(decimal_places);
        if target < CONTEXT_ETINY {
            return None;
        }
        let exponent: i32 = i32::try_from(target).ok()?;
        let current: i64 = i64::from(self.exponent);
        let coefficient: u128 = if self.coefficient == 0 {
            0
        } else if current >= target {
            let shift: u32 = u32::try_from(current - target).ok()?;
            10_u128
                .checked_pow(shift)
                .and_then(|scale| self.coefficient.checked_mul(scale))?
        } else {
            let shift: u32 = u32::try_from(target - current).ok()?;
            match 10_u128.checked_pow(shift) {
                None => 0,
                Some(divisor) => {
                    let quotient: u128 = self.coefficient / divisor;
                    let remainder: u128 = self.coefficient % divisor;
                    if remainder * 2 >= divisor {
                        quotient + 1
                    } else {
                        quotient
                    }
                }
            }
        };
        if digits(coefficient) > CONTEXT_PRECISION {
            return None;
        }
        Some(Self {
            negative: self.negative && coefficient != 0,
            coefficient,
            exponent,
        })
    }

    fn magnitude_cmp(&self, other: &Self) -> Ordering {
        match (self.coefficient == 0, other.coefficient == 0) {
            (true, true) => return Ordering::Equal,
            (true, false) => return Ordering::Less,
            (false, true) => return Ordering::Greater,
            (false, false) => {}
        }
        let adjusted =
            |value: &Self| i64::from(digits(value.coefficient)) + i64::from(value.exponent);
        adjusted(self).cmp(&adjusted(other)).then_with(|| {
            match self.exponent.cmp(&other.exponent) {
                Ordering::Equal => self.coefficient.cmp(&other.coefficient),
                Ordering::Greater => {
                    let scale: u128 = 10_u128.pow(self.exponent.abs_diff(other.exponent));
                    (self.coefficient * scale).cmp(&other.coefficient)
                }
                Ordering::Less => {
                    let scale: u128 = 10_u128.pow(other.exponent.abs_diff(self.exponent));
                    self.coefficient.cmp(&(other.coefficient * scale))
                }
            }
        })
    }

    const fn sign(&self) -> i8 {
        if self.coefficient == 0 {
            0
        } else if self.negative {
            -1
        } else {
            1
        }
    }
}

impl PartialEq for GridDecimal {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for GridDecimal {}

impl PartialOrd for GridDecimal {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for GridDecimal {
    fn cmp(&self, other: &Self) -> Ordering {
        self.sign()
            .cmp(&other.sign())
            .then_with(|| match self.sign() {
                -1 => other.magnitude_cmp(self),
                _ => self.magnitude_cmp(other),
            })
    }
}

impl Hash for GridDecimal {
    fn hash<H: Hasher>(&self, state: &mut H) {
        if self.coefficient == 0 {
            0_u8.hash(state);
            return;
        }
        let mut coefficient: u128 = self.coefficient;
        let mut exponent: i64 = i64::from(self.exponent);
        while coefficient.is_multiple_of(10) {
            coefficient /= 10;
            exponent += 1;
        }
        (self.negative, coefficient, exponent).hash(state);
    }
}

impl fmt::Display for GridDecimal {
    /// Python's `str(Decimal)`: plain notation while the exponent is not
    /// positive and the number does not start more than six places after
    /// the point, scientific (`1.0E-7`, `-1E+1`) otherwise.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text: String = self.coefficient.to_string();
        let length: i64 = i64::try_from(text.len()).expect("short");
        let exponent: i64 = i64::from(self.exponent);
        let left_digits: i64 = exponent + length;
        let dot_place: i64 = if exponent <= 0 && left_digits > -6 {
            left_digits
        } else {
            1
        };
        if self.negative {
            formatter.write_str("-")?;
        }
        if dot_place <= 0 {
            let zeros: usize = usize::try_from(-dot_place).expect("small");
            write!(formatter, "0.{}{text}", "0".repeat(zeros))?;
        } else if dot_place >= length {
            let zeros: usize = usize::try_from(dot_place - length).expect("small");
            write!(formatter, "{text}{}", "0".repeat(zeros))?;
        } else {
            let split: usize = usize::try_from(dot_place).expect("small");
            write!(formatter, "{}.{}", &text[..split], &text[split..])?;
        }
        if left_digits != dot_place {
            write!(formatter, "E{:+}", left_digits - dot_place)?;
        }
        Ok(())
    }
}

impl FromStr for GridDecimal {
    type Err = ParseGridDecimalError;

    /// Python's `Decimal(text)` for ASCII text: an optional sign, digits
    /// with an optional point and an optional exponent. `NaN`, `sNaN`,
    /// `Inf` and `Infinity` (any case) are [`ParseGridDecimalError::NotFinite`].
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (negative, body): (bool, &str) = match text.as_bytes().first() {
            Some(b'-') => (true, &text[1..]),
            Some(b'+') => (false, &text[1..]),
            _ => (false, text),
        };
        let lower: String = body.to_ascii_lowercase();
        if matches!(lower.as_str(), "inf" | "infinity")
            || ["nan", "snan"].iter().any(|prefix| {
                lower
                    .strip_prefix(prefix)
                    .is_some_and(|payload| payload.bytes().all(|byte| byte.is_ascii_digit()))
            })
        {
            return Err(ParseGridDecimalError::NotFinite);
        }
        let (mantissa, exponent_text): (&str, Option<&str>) = match body.find(['e', 'E']) {
            Some(index) => (&body[..index], Some(&body[index + 1..])),
            None => (body, None),
        };
        let (whole, fraction): (&str, &str) = mantissa.split_once('.').unwrap_or((mantissa, ""));
        if (whole.is_empty() && fraction.is_empty())
            || !whole
                .bytes()
                .chain(fraction.bytes())
                .all(|byte| byte.is_ascii_digit())
        {
            return Err(ParseGridDecimalError::Invalid);
        }
        let exponent: i64 = match exponent_text {
            None => 0,
            Some(digits_text) => {
                let unsigned: &str = digits_text.strip_prefix(['+', '-']).unwrap_or(digits_text);
                if unsigned.is_empty() || !unsigned.bytes().all(|byte| byte.is_ascii_digit()) {
                    return Err(ParseGridDecimalError::Invalid);
                }
                digits_text
                    .parse::<i64>()
                    .map_err(|_| ParseGridDecimalError::Invalid)?
            }
        };
        let joined: String = format!("{whole}{fraction}");
        let significant: &str = joined.trim_start_matches('0');
        if significant.len() > 38 {
            return Err(ParseGridDecimalError::Invalid);
        }
        let coefficient: u128 = if significant.is_empty() {
            0
        } else {
            significant
                .parse::<u128>()
                .map_err(|_| ParseGridDecimalError::Invalid)?
        };
        let fraction_length: i64 =
            i64::try_from(fraction.len()).map_err(|_| ParseGridDecimalError::Invalid)?;
        let exponent: i32 = exponent
            .checked_sub(fraction_length)
            .and_then(|value| i32::try_from(value).ok())
            .ok_or(ParseGridDecimalError::Invalid)?;
        Ok(Self {
            negative,
            coefficient,
            exponent,
        })
    }
}

impl Serialize for GridDecimal {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

fn decimal_type(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<GridDecimal> {
    errors.push(
        loc,
        "decimal_type",
        "Decimal input should be an integer, float, string or Decimal object",
        input,
        None,
    );
    None
}

impl FromInput for GridDecimal {
    fn input_kind() -> InputKind {
        InputKind::Number
    }

    fn input_text(&self) -> Option<String> {
        Some(self.to_string())
    }

    /// Pydantic's `Decimal` in lax mode: an integer exactly, a float by
    /// its `repr`, a string stripped and parsed. `NaN` and the infinities
    /// are `finite_number`.
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        let parsed: Result<Self, ParseGridDecimalError> = match input {
            Value::Number(number) => number.as_i64().map_or_else(
                || {
                    number.as_u64().map_or_else(
                        || {
                            Self::from_f64(number.as_f64().unwrap_or(f64::NAN))
                                .ok_or(ParseGridDecimalError::NotFinite)
                        },
                        |value| Ok(Self::new(i128::from(value), 0)),
                    )
                },
                |value| Ok(Self::new(i128::from(value), 0)),
            ),
            Value::String(text) => crate::python::strip(text).parse(),
            _ => return decimal_type(input, loc, errors),
        };
        match parsed {
            Ok(value) => Some(value),
            Err(error) => {
                let kind: &str = match error {
                    ParseGridDecimalError::Invalid => "decimal_parsing",
                    ParseGridDecimalError::NotFinite => "finite_number",
                };
                errors.push(loc, kind, error.to_string(), input, None);
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::GridDecimal;

    fn decimal(text: &str) -> GridDecimal {
        text.parse().expect("decimal")
    }

    #[test]
    fn text_follows_python_str() {
        for (input, expected) in [
            ("0.00", "0.00"),
            ("-0", "-0"),
            ("1e-7", "1E-7"),
            ("0.0000001", "1E-7"),
            ("0.00000010", "1.0E-7"),
            ("0.000001", "0.000001"),
            ("-1E+1", "-1E+1"),
            ("1E+2", "1E+2"),
            (".5", "0.5"),
            ("1.", "1"),
            ("+12.000", "12.000"),
            ("0E-30", "0E-30"),
        ] {
            assert_eq!(decimal(input).to_string(), expected, "{input}");
        }
    }

    #[test]
    fn value_order_ignores_the_exponent() {
        assert_eq!(decimal("1.0"), decimal("1.00"));
        assert_eq!(decimal("-0.00"), decimal("0"));
        assert!(decimal("-1E+1") < decimal("-9.99"));
        assert!(decimal("0.1") > decimal("0.0999999999999"));
        assert!(decimal("-180.00") < decimal("-179.99"));
    }

    #[test]
    fn quantize_rounds_half_up_on_the_magnitude() {
        let quantize = |text: &str, places: u32| {
            decimal(text)
                .quantize_half_up(places)
                .map(|value| value.to_string())
        };
        assert_eq!(quantize("-0.005", 2).as_deref(), Some("-0.01"));
        assert_eq!(quantize("-0.0049", 2).as_deref(), Some("0.00"));
        assert_eq!(quantize("1E+2", 1).as_deref(), Some("100.0"));
        assert_eq!(quantize("0", 1000).as_deref(), Some("0E-1000"));
        assert_eq!(quantize("1.5", 28), None);
        assert_eq!(quantize("1e-400", 2).as_deref(), Some("0.00"));
    }
}
