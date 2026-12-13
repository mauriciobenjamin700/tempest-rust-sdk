//! Field constraints (`ge`, `min_length`, …) with Pydantic's error items.
//!
//! The derive calls these after a field parsed. Each returns whether the
//! value passed, records the error otherwise, and reports the field's raw
//! input, as Pydantic does.

use serde_json::{Map, Value};

use super::InputErrors;
use crate::schemas::validation::Loc;

/// The value a constraint looks at: the field itself, or the content of an
/// `Option` (a `None` passes every constraint).
pub trait Constrained {
    /// The constrained type.
    type Item;

    /// The value to check, `None` to skip.
    fn constrained(&self) -> Option<&Self::Item>;
}

macro_rules! constrained_self {
    ($($ty:ty),* $(,)?) => {$(
        impl Constrained for $ty {
            type Item = $ty;

            fn constrained(&self) -> Option<&Self::Item> {
                Some(self)
            }
        }
    )*};
}

constrained_self!(i8, i16, i32, i64, u8, u16, u32, u64, f32, f64, String);

impl<T> Constrained for Vec<T> {
    type Item = Self;

    fn constrained(&self) -> Option<&Self::Item> {
        Some(self)
    }
}

impl<T: Constrained> Constrained for Option<T> {
    type Item = T::Item;

    fn constrained(&self) -> Option<&Self::Item> {
        self.as_ref().and_then(Constrained::constrained)
    }
}

fn ctx(entries: impl IntoIterator<Item = (&'static str, Value)>) -> Map<String, Value> {
    entries
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}

macro_rules! bound_check {
    ($(#[$meta:meta])* $name:ident, $kind:literal, $words:literal, $key:literal, $pass:expr) => {
        $(#[$meta])*
        pub fn $name<N: Copy + PartialOrd + Into<Value>>(
            value: N,
            bound: N,
            bound_text: &str,
            loc: &[Loc],
            input: &Value,
            errors: &mut InputErrors,
        ) -> bool {
            let pass: fn(N, N) -> bool = $pass;
            if pass(value, bound) {
                return true;
            }
            errors.push(
                loc,
                $kind,
                format!(concat!("Input should be ", $words, " {}"), bound_text),
                input,
                Some(ctx([($key, bound.into())])),
            );
            false
        }
    };
}

bound_check!(
    /// `value > bound`, else `greater_than`.
    gt, "greater_than", "greater than", "gt", |value, bound| value > bound
);
bound_check!(
    /// `value >= bound`, else `greater_than_equal`.
    ge, "greater_than_equal", "greater than or equal to", "ge", |value, bound| value >= bound
);
bound_check!(
    /// `value < bound`, else `less_than`.
    lt, "less_than", "less than", "lt", |value, bound| value < bound
);
bound_check!(
    /// `value <= bound`, else `less_than_equal`.
    le, "less_than_equal", "less than or equal to", "le", |value, bound| value <= bound
);

/// `allow_inf_nan=False`: the value must be finite, else `finite_number`.
pub fn finite<N: Copy + Into<f64>>(
    value: N,
    loc: &[Loc],
    input: &Value,
    errors: &mut InputErrors,
) -> bool {
    if value.into().is_finite() {
        return true;
    }
    errors.push(
        loc,
        "finite_number",
        "Input should be a finite number",
        input,
        None,
    );
    false
}

/// Whether a length counts characters or items.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LengthKind {
    /// Characters of a string, as Python's `len`.
    String,
    /// Items of a list.
    List,
    /// Items of a generic sized value (`SecretStr`), reported as `too_short` /
    /// `too_long` with `field_type: "Value"`.
    Value,
}

/// A value `min_length` and `max_length` measure.
pub trait Length {
    /// What the length counts.
    const KIND: LengthKind;

    /// The length.
    fn length(&self) -> usize;
}

impl Length for String {
    const KIND: LengthKind = LengthKind::String;

    fn length(&self) -> usize {
        self.chars().count()
    }
}

impl<T> Length for Vec<T> {
    const KIND: LengthKind = LengthKind::List;

    fn length(&self) -> usize {
        self.len()
    }
}

const fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

fn length_error<L: Length>(
    value: &L,
    bound: usize,
    at_least: bool,
    loc: &[Loc],
    input: &Value,
    errors: &mut InputErrors,
) {
    let (side, key): (&str, &'static str) = if at_least {
        ("at least", "min_length")
    } else {
        ("at most", "max_length")
    };
    match L::KIND {
        LengthKind::String => errors.push(
            loc,
            if at_least {
                "string_too_short"
            } else {
                "string_too_long"
            },
            format!(
                "String should have {side} {bound} character{}",
                plural(bound)
            ),
            input,
            Some(ctx([(key, Value::from(bound))])),
        ),
        LengthKind::List | LengthKind::Value => {
            let actual: usize = value.length();
            let field_type: &str = match L::KIND {
                LengthKind::List => "List",
                LengthKind::Value => "Value",
                LengthKind::String => unreachable!(),
            };
            errors.push(
                loc,
                if at_least { "too_short" } else { "too_long" },
                format!(
                    "{field_type} should have {side} {bound} item{} after validation, not {actual}",
                    plural(bound)
                ),
                input,
                Some(ctx([
                    ("field_type", Value::from(field_type)),
                    (key, Value::from(bound)),
                    ("actual_length", Value::from(actual)),
                ])),
            );
        }
    }
}

/// `length >= bound`, else `string_too_short` or `too_short`.
pub fn min_length<L: Length>(
    value: &L,
    bound: usize,
    loc: &[Loc],
    input: &Value,
    errors: &mut InputErrors,
) -> bool {
    if value.length() >= bound {
        return true;
    }
    length_error(value, bound, true, loc, input, errors);
    false
}

/// `length <= bound`, else `string_too_long` or `too_long`.
pub fn max_length<L: Length>(
    value: &L,
    bound: usize,
    loc: &[Loc],
    input: &Value,
    errors: &mut InputErrors,
) -> bool {
    if value.length() <= bound {
        return true;
    }
    length_error(value, bound, false, loc, input, errors);
    false
}
