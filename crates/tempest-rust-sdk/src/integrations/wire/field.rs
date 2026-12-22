//! One field on the wire: its constraints and the JSON it becomes.

use std::fmt::Debug;
use std::sync::LazyLock;

use chrono::{DateTime, NaiveDate, Utc};
use fancy_regex::Regex;
use indexmap::IndexMap;
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::decimal::Decimal;
use crate::python::repr_float;
use crate::schemas::input::{InputErrors, finite, ge, le, max_length, min_length};
use crate::schemas::{EmailStr, Loc, ValidateError, format_utc};

/// A `ge` or `le` bound, integer or not as the document writes it.
#[derive(Clone, Copy)]
#[cfg_attr(
    not(any(feature = "openpix", feature = "mercado-pago")),
    allow(dead_code)
)]
enum Bound {
    Int(i64),
    Float(f64),
}

impl Bound {
    /// The bound as an error message prints it.
    fn text(self) -> String {
        match self {
            Self::Int(value) => value.to_string(),
            Self::Float(value) => repr_float(value),
        }
    }

    #[allow(clippy::cast_precision_loss)]
    fn float(self) -> f64 {
        match self {
            Self::Int(value) => value as f64,
            Self::Float(value) => value,
        }
    }
}

/// The constraints of a Pydantic `Field`.
#[derive(Clone, Copy)]
pub(crate) struct Rule {
    min_length: Option<usize>,
    max_length: Option<usize>,
    pattern: Option<&'static LazyLock<Regex>>,
    ge: Option<Bound>,
    le: Option<Bound>,
}

impl Rule {
    /// No constraint.
    pub(crate) const ANY: Self = Self {
        min_length: None,
        max_length: None,
        pattern: None,
        ge: None,
        le: None,
    };

    /// `min_length` and `max_length`.
    pub(crate) const fn length(min_length: usize, max_length: usize) -> Self {
        Self {
            min_length: Some(min_length),
            max_length: Some(max_length),
            ..Self::ANY
        }
    }

    /// `max_length` alone.
    pub(crate) const fn at_most(max_length: usize) -> Self {
        Self {
            max_length: Some(max_length),
            ..Self::ANY
        }
    }

    /// `min_length` alone.
    pub(crate) const fn at_least(min_length: usize) -> Self {
        Self {
            min_length: Some(min_length),
            ..Self::ANY
        }
    }

    /// These constraints and `pattern`.
    pub(crate) const fn matching(mut self, pattern: &'static LazyLock<Regex>) -> Self {
        self.pattern = Some(pattern);
        self
    }

    /// Record the first constraint `text` breaks, in pydantic-core's order.
    fn check_text(&self, text: &String, loc: &[Loc], input: &Value, errors: &mut InputErrors) {
        if !self.check_length(text, loc, input, errors) {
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

    /// Whether the length is within the bounds.
    fn check_length<L: crate::schemas::input::Length>(
        &self,
        value: &L,
        loc: &[Loc],
        input: &Value,
        errors: &mut InputErrors,
    ) -> bool {
        self.min_length
            .is_none_or(|bound| min_length(value, bound, loc, input, errors))
            && self
                .max_length
                .is_none_or(|bound| max_length(value, bound, loc, input, errors))
    }

    /// Record the bound `value` breaks: `le` is looked at first, as
    /// pydantic-core does.
    fn check_number(&self, value: f64, loc: &[Loc], input: &Value, errors: &mut InputErrors) {
        let _ = self
            .le
            .is_none_or(|bound| le(value, bound.float(), &bound.text(), loc, input, errors))
            && self
                .ge
                .is_none_or(|bound| ge(value, bound.float(), &bound.text(), loc, input, errors));
    }

    /// The integer form of [`check_number`](Self::check_number), exact.
    fn check_integer(&self, value: i64, loc: &[Loc], input: &Value, errors: &mut InputErrors) {
        match (self.ge, self.le) {
            (None | Some(Bound::Int(_)), None | Some(Bound::Int(_))) => {
                let int = |bound: Option<Bound>| match bound {
                    Some(Bound::Int(bound)) => Some(bound),
                    _ => None,
                };
                let _ = int(self.le)
                    .is_none_or(|bound| le(value, bound, &bound.to_string(), loc, input, errors))
                    && int(self.ge).is_none_or(|bound| {
                        ge(value, bound, &bound.to_string(), loc, input, errors)
                    });
            }
            #[allow(clippy::cast_precision_loss)]
            _ => self.check_number(value as f64, loc, input, errors),
        }
    }
}

#[cfg(any(feature = "openpix", feature = "mercado-pago"))]
impl Rule {
    /// These constraints and `ge`.
    pub(crate) const fn ge(mut self, bound: i64) -> Self {
        self.ge = Some(Bound::Int(bound));
        self
    }

    /// These constraints and `le`.
    #[allow(dead_code)]
    pub(crate) const fn le(mut self, bound: i64) -> Self {
        self.le = Some(Bound::Int(bound));
        self
    }

    /// These constraints and a fractional `ge`.
    #[allow(dead_code)]
    pub(crate) const fn ge_float(mut self, bound: f64) -> Self {
        self.ge = Some(Bound::Float(bound));
        self
    }
}

/// A body on its way out: where the writer is, and what is wrong so far.
#[derive(Default)]
pub(crate) struct Outgoing {
    /// The path of the field being written.
    pub(crate) loc: Vec<Loc>,
    /// The constraints broken.
    pub(crate) errors: InputErrors,
    /// Whether absent fields are written as `null` (Pydantic's plain
    /// `model_dump`) or left out (what a request body does).
    #[cfg_attr(
        not(any(feature = "openpix", feature = "mercado-pago")),
        allow(dead_code)
    )]
    pub(crate) full: bool,
}

/// A request body being checked: the wire object, strings stripped and `None`
/// left out, plus what is wrong with it.
#[derive(Default)]
pub(crate) struct WireBody {
    object: Map<String, Value>,
    out: Outgoing,
}

impl WireBody {
    /// Add `value` under `name`, checked against `rule`.
    pub(crate) fn put(&mut self, name: &str, value: &impl WireField, rule: &Rule) {
        self.out.loc.push(Loc::from(name));
        if let Some(value) = value.wire(rule, &mut self.out) {
            self.object.insert(name.to_owned(), value);
        }
        self.out.loc.pop();
    }

    /// The object, or every error found.
    pub(crate) fn finish(self) -> Result<Value, ValidateError> {
        self.out.errors.finish(Some(Value::Object(self.object)))
    }
}

/// A field of a body: Pydantic's serialization of one annotation, and the
/// constraints of its `Field`.
pub(crate) trait WireField: Debug {
    /// The JSON sent, or `None` for a field left off the wire. Records at
    /// `out.loc` the constraints of `rule` it breaks.
    fn wire(&self, rule: &Rule, out: &mut Outgoing) -> Option<Value>;

    /// Record the constraints of `rule` a parsed value breaks; `input` is
    /// what it was parsed from.
    #[cfg_attr(
        not(any(feature = "openpix", feature = "mercado-pago")),
        allow(dead_code)
    )]
    fn check(&self, _rule: &Rule, _loc: &[Loc], _input: &Value, _errors: &mut InputErrors) {}
}

impl WireField for String {
    fn wire(&self, rule: &Rule, out: &mut Outgoing) -> Option<Value> {
        let text: Self = self.trim().to_owned();
        rule.check_text(
            &text,
            &out.loc,
            &Value::from(self.as_str()),
            &mut out.errors,
        );
        Some(Value::String(text))
    }

    fn check(&self, rule: &Rule, loc: &[Loc], input: &Value, errors: &mut InputErrors) {
        rule.check_text(self, loc, input, errors);
    }
}

impl WireField for i64 {
    fn wire(&self, rule: &Rule, out: &mut Outgoing) -> Option<Value> {
        let value: Value = Value::from(*self);
        rule.check_integer(*self, &out.loc, &value, &mut out.errors);
        Some(value)
    }

    fn check(&self, rule: &Rule, loc: &[Loc], input: &Value, errors: &mut InputErrors) {
        rule.check_integer(*self, loc, input, errors);
    }
}

impl WireField for f64 {
    /// A number that is not finite has no JSON: `httpx` raises before
    /// sending, and here it is `finite_number`.
    fn wire(&self, rule: &Rule, out: &mut Outgoing) -> Option<Value> {
        let value: Value = Value::from(*self);
        if finite(*self, &out.loc, &value, &mut out.errors) {
            rule.check_number(*self, &out.loc, &value, &mut out.errors);
        }
        Some(value)
    }

    fn check(&self, rule: &Rule, loc: &[Loc], input: &Value, errors: &mut InputErrors) {
        rule.check_number(*self, loc, input, errors);
    }
}

impl WireField for Decimal {
    fn wire(&self, rule: &Rule, out: &mut Outgoing) -> Option<Value> {
        let value: Value = Value::from(self.to_string());
        rule.check_number(self.to_f64(), &out.loc, &value, &mut out.errors);
        Some(value)
    }

    fn check(&self, rule: &Rule, loc: &[Loc], input: &Value, errors: &mut InputErrors) {
        rule.check_number(self.to_f64(), loc, input, errors);
    }
}

/// A field with no constraint, written by one expression.
macro_rules! plain_field {
    ($($ty:ty => |$value:ident| $json:expr;)+) => {$(
        impl WireField for $ty {
            fn wire(&self, _rule: &Rule, _out: &mut Outgoing) -> Option<Value> {
                let $value: &Self = self;
                Some($json)
            }
        }
    )+};
}

plain_field! {
    bool => |value| Value::from(*value);
    Uuid => |value| Value::from(value.to_string());
    EmailStr => |value| Value::from(value.as_str());
    NaiveDate => |value| Value::from(value.to_string());
    DateTime<Utc> => |value| Value::from(format_utc(value));
    Value => |value| value.clone();
    Map<String, Value> => |value| {
        value
            .iter()
            .map(|(key, value)| (key.trim().to_owned(), value.clone()))
            .collect()
    };
}

impl<T: WireField> WireField for IndexMap<String, T> {
    fn wire(&self, _rule: &Rule, out: &mut Outgoing) -> Option<Value> {
        let mut object: Map<String, Value> = Map::new();
        for (key, item) in self {
            out.loc.push(Loc::from(key.as_str()));
            object.insert(
                key.trim().to_owned(),
                item.wire(&Rule::ANY, out).unwrap_or(Value::Null),
            );
            out.loc.pop();
        }
        Some(Value::Object(object))
    }
}

impl<T: WireField> WireField for Option<T> {
    fn wire(&self, rule: &Rule, out: &mut Outgoing) -> Option<Value> {
        self.as_ref().and_then(|value| value.wire(rule, out))
    }

    fn check(&self, rule: &Rule, loc: &[Loc], input: &Value, errors: &mut InputErrors) {
        if let Some(value) = self {
            value.check(rule, loc, input, errors);
        }
    }
}

impl<T: WireField> WireField for Vec<T> {
    /// The rule bounds the number of items; an item has no constraint.
    fn wire(&self, rule: &Rule, out: &mut Outgoing) -> Option<Value> {
        let mut items: Vec<Value> = Vec::with_capacity(self.len());
        for (index, item) in self.iter().enumerate() {
            out.loc.push(Loc::from(index));
            items.push(item.wire(&Rule::ANY, out).unwrap_or(Value::Null));
            out.loc.pop();
        }
        let items: Value = Value::Array(items);
        rule.check_length(self, &out.loc, &items, &mut out.errors);
        Some(items)
    }

    fn check(&self, rule: &Rule, loc: &[Loc], input: &Value, errors: &mut InputErrors) {
        rule.check_length(self, loc, input, errors);
    }
}
