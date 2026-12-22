//! Lax parsing of strings, numbers, booleans, UUIDs, lists and maps.
//!
//! The rules are pydantic-core's for Python input (FastAPI validates the
//! decoded JSON as Python objects), measured case by case in
//! `tests/fixtures/input.json`.

use std::collections::BTreeSet;

use indexmap::IndexMap;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::json_schema::{formatted, object, typed};
use super::{FromInput, InputErrors, JsonSchemaGenerator};
use crate::schemas::validation::Loc;

impl FromInput for String {
    fn json_schema(_generator: &mut JsonSchemaGenerator) -> Map<String, Value> {
        typed("string")
    }

    fn json_default(&self) -> Option<Value> {
        Some(Value::from(self.as_str()))
    }

    fn input_text(&self) -> Option<String> {
        Some(self.clone())
    }

    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        if let Value::String(text) = input {
            return Some(text.trim().to_owned());
        }
        errors.push(
            loc,
            "string_type",
            "Input should be a valid string",
            input,
            None,
        );
        None
    }
}

/// Remove `_` digit separators: none at either end, never two in a row.
fn strip_underscores(text: &str) -> Option<String> {
    if !text.contains('_') {
        return Some(text.to_owned());
    }
    if text.starts_with('_') || text.ends_with('_') || text.contains("__") {
        return None;
    }
    Some(text.replace('_', ""))
}

/// pydantic-core's `str_as_int`: trimmed, `_` separators, an optional sign,
/// and a decimal part only when it is all zeros (`"3.00"`).
fn str_as_int(text: &str) -> Option<i128> {
    let digits: String = strip_underscores(text.trim())?;
    let whole: &str = match digits.split_once('.') {
        Some((whole, fraction)) => {
            if fraction.is_empty() || !fraction.bytes().all(|byte| byte == b'0') {
                return None;
            }
            whole
        }
        None => &digits,
    };
    let unsigned: &str = whole.strip_prefix(['+', '-']).unwrap_or(whole);
    if unsigned.is_empty() || !unsigned.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    whole.parse::<i128>().ok()
}

enum IntInput {
    Value(i128),
    Fractional,
    Unparsable,
    WrongType,
}

#[allow(clippy::cast_possible_truncation)]
fn int_input(input: &Value) -> IntInput {
    match input {
        Value::Bool(flag) => IntInput::Value(i128::from(*flag)),
        Value::Number(number) => {
            if let Some(value) = number.as_i64() {
                IntInput::Value(i128::from(value))
            } else if let Some(value) = number.as_u64() {
                IntInput::Value(i128::from(value))
            } else {
                let float: f64 = number.as_f64().unwrap_or(f64::NAN);
                if float.is_finite() && float.fract() == 0.0 && float.abs() < 1e38 {
                    IntInput::Value(float as i128)
                } else {
                    IntInput::Fractional
                }
            }
        }
        Value::String(text) => str_as_int(text).map_or(IntInput::Unparsable, IntInput::Value),
        _ => IntInput::WrongType,
    }
}

macro_rules! integer_input {
    ($($ty:ty),* $(,)?) => {$(
        impl FromInput for $ty {
            fn json_schema(_generator: &mut JsonSchemaGenerator) -> Map<String, Value> {
                let mut schema: Map<String, Value> = typed("integer");
                if <$ty>::MIN == 0 {
                    schema.insert("minimum".to_owned(), Value::from(0));
                }
                schema
            }

            fn json_default(&self) -> Option<Value> {
                Some(Value::from(*self))
            }

            fn input_kind() -> super::InputKind {
                super::InputKind::Integer
            }

            fn input_text(&self) -> Option<String> {
                Some(self.to_string())
            }

            fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
                match int_input(input) {
                    IntInput::Value(value) => {
                        if let Ok(fitted) = <$ty>::try_from(value) {
                            return Some(fitted);
                        }
                        errors.push(
                            loc,
                            "int_parsing_size",
                            "Unable to parse input string as an integer, exceeded maximum size",
                            input,
                            None,
                        );
                    }
                    IntInput::Fractional => errors.push(
                        loc,
                        "int_from_float",
                        "Input should be a valid integer, got a number with a fractional part",
                        input,
                        None,
                    ),
                    IntInput::Unparsable => errors.push(
                        loc,
                        "int_parsing",
                        "Input should be a valid integer, unable to parse string as an integer",
                        input,
                        None,
                    ),
                    IntInput::WrongType => {
                        errors.push(loc, "int_type", "Input should be a valid integer", input, None);
                    }
                }
                None
            }
        }
    )*};
}

integer_input!(i8, i16, i32, i64, u8, u16, u32, u64);

/// pydantic-core's `str_as_float`: trimmed, `_` separators, Rust's float
/// grammar (`inf`, `.5`, `5.`, exponents).
fn str_as_float(text: &str) -> Option<f64> {
    strip_underscores(text.trim())?.parse::<f64>().ok()
}

fn float_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<f64> {
    match input {
        Value::Bool(flag) => Some(if *flag { 1.0 } else { 0.0 }),
        Value::Number(number) => number.as_f64(),
        Value::String(text) => {
            let parsed: Option<f64> = str_as_float(text);
            if parsed.is_none() {
                errors.push(
                    loc,
                    "float_parsing",
                    "Input should be a valid number, unable to parse string as a number",
                    input,
                    None,
                );
            }
            parsed
        }
        _ => {
            errors.push(
                loc,
                "float_type",
                "Input should be a valid number",
                input,
                None,
            );
            None
        }
    }
}

impl FromInput for f64 {
    fn json_schema(_generator: &mut JsonSchemaGenerator) -> Map<String, Value> {
        typed("number")
    }

    fn json_default(&self) -> Option<Value> {
        Some(Value::from(*self))
    }

    fn input_kind() -> super::InputKind {
        super::InputKind::Number
    }

    fn input_text(&self) -> Option<String> {
        Some(crate::python::repr_float(*self))
    }

    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        float_input(input, loc, errors)
    }
}

impl FromInput for f32 {
    fn json_schema(_generator: &mut JsonSchemaGenerator) -> Map<String, Value> {
        typed("number")
    }

    fn json_default(&self) -> Option<Value> {
        Some(Value::from(*self))
    }

    fn input_kind() -> super::InputKind {
        super::InputKind::Number
    }

    fn input_text(&self) -> Option<String> {
        Some(crate::python::repr_float(f64::from(*self)))
    }

    #[allow(clippy::cast_possible_truncation)]
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        float_input(input, loc, errors).map(|value| value as Self)
    }
}

fn bool_parsing(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<bool> {
    errors.push(
        loc,
        "bool_parsing",
        "Input should be a valid boolean, unable to interpret input",
        input,
        None,
    );
    None
}

impl FromInput for bool {
    fn json_schema(_generator: &mut JsonSchemaGenerator) -> Map<String, Value> {
        typed("boolean")
    }

    fn json_default(&self) -> Option<Value> {
        Some(Value::from(*self))
    }

    fn input_kind() -> super::InputKind {
        super::InputKind::Boolean
    }

    fn input_text(&self) -> Option<String> {
        Some(if *self { "True" } else { "False" }.to_owned())
    }

    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        match input {
            Value::Bool(flag) => Some(*flag),
            Value::Number(number) if number.is_f64() => match number.as_f64() {
                Some(0.0) => Some(false),
                Some(1.0) => Some(true),
                _ => {
                    errors.push(
                        loc,
                        "bool_type",
                        "Input should be a valid boolean",
                        input,
                        None,
                    );
                    None
                }
            },
            Value::Number(number) => match number.as_i64() {
                Some(0) => Some(false),
                Some(1) => Some(true),
                _ => bool_parsing(input, loc, errors),
            },
            Value::String(text) => match text.to_ascii_lowercase().as_str() {
                "0" | "off" | "f" | "false" | "n" | "no" => Some(false),
                "1" | "on" | "t" | "true" | "y" | "yes" => Some(true),
                _ => bool_parsing(input, loc, errors),
            },
            _ => {
                errors.push(
                    loc,
                    "bool_type",
                    "Input should be a valid boolean",
                    input,
                    None,
                );
                None
            }
        }
    }
}

/// The message pydantic-core reports for an unparsable UUID.
///
/// Ported from the `uuid` crate's `InvalidUuid::into_err` as pydantic-core
/// pins it: 1-based character positions counted inside the braces or after
/// `urn:uuid:`, and one message per length failure. The current `uuid` crate words them differently.
fn legacy_uuid_error(input: &str) -> String {
    const BLOCK_STARTS: [usize; 5] = [0, 9, 14, 19, 24];
    const GROUP_LENGTHS: [usize; 5] = [8, 4, 4, 4, 12];
    let (body, simple): (&str, bool) = if let Some(inner) = input
        .strip_prefix('{')
        .and_then(|rest| rest.strip_suffix('}'))
    {
        (inner, false)
    } else if let Some(inner) = input.strip_prefix("urn:uuid:") {
        (inner, false)
    } else {
        (input, true)
    };
    let mut hyphens: usize = 0;
    let mut bounds: [usize; 4] = [0; 4];
    for (index, character) in body.char_indices() {
        if character == '-' {
            if hyphens < 4 {
                bounds[hyphens] = index;
            }
            hyphens += 1;
        } else if !character.is_ascii_hexdigit() {
            return format!("invalid character: found `{character}` at {}", index + 1);
        }
    }
    if hyphens == 0 && simple {
        return format!(
            "invalid length: expected length 32 for simple format, found {}",
            input.len()
        );
    }
    if hyphens != 4 {
        return format!("invalid group count: expected 5, found {}", hyphens + 1);
    }
    let (group, len): (usize, usize) = (0..4)
        .find(|&group| bounds[group] != BLOCK_STARTS[group + 1] - 1)
        .map_or((4, input.len().saturating_sub(BLOCK_STARTS[4])), |group| {
            (group, bounds[group].saturating_sub(BLOCK_STARTS[group]))
        });
    format!(
        "invalid group length in group {group}: expected {}, found {len}",
        GROUP_LENGTHS[group]
    )
}

impl FromInput for Uuid {
    fn json_schema(_generator: &mut JsonSchemaGenerator) -> Map<String, Value> {
        formatted("uuid")
    }

    fn json_default(&self) -> Option<Value> {
        Some(Value::from(self.to_string()))
    }

    fn input_text(&self) -> Option<String> {
        Some(self.to_string())
    }

    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        let Value::String(text) = input else {
            errors.push(
                loc,
                "uuid_type",
                "UUID input should be a string, bytes or UUID object",
                input,
                None,
            );
            return None;
        };
        if let Ok(parsed) = Self::parse_str(text) {
            return Some(parsed);
        }
        let reason: String = legacy_uuid_error(text);
        errors.push(
            loc,
            "uuid_parsing",
            format!("Input should be a valid UUID, {reason}"),
            input,
            Some(Map::from_iter([("error".to_owned(), Value::from(reason))])),
        );
        None
    }
}

impl FromInput for Value {
    fn json_default(&self) -> Option<Value> {
        Some(self.clone())
    }

    fn from_input(input: &Value, _loc: &[Loc], _errors: &mut InputErrors) -> Option<Self> {
        Some(input.clone())
    }

    fn when_missing() -> Option<Self> {
        Some(Self::Null)
    }
}

impl FromInput for Map<String, Value> {
    fn json_schema(_generator: &mut JsonSchemaGenerator) -> Map<String, Value> {
        object([
            ("additionalProperties", Value::from(true)),
            ("type", Value::from("object")),
        ])
    }

    /// A `dict[str, Any]`: every key stripped, as any string of a schema;
    /// the values stay as they came.
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        if let Value::Object(object) = input {
            return Some(
                object
                    .iter()
                    .map(|(key, value)| (key.trim().to_owned(), value.clone()))
                    .collect(),
            );
        }
        errors.push(
            loc,
            "dict_type",
            "Input should be a valid dictionary",
            input,
            None,
        );
        None
    }
}

impl<T: FromInput> FromInput for Option<T> {
    const IS_SEQUENCE: bool = T::IS_SEQUENCE;

    fn json_schema(generator: &mut JsonSchemaGenerator) -> Map<String, Value> {
        let schema: Map<String, Value> = T::json_schema(generator);
        object([("anyOf", json!([schema, {"type": "null"}]))])
    }

    fn json_default(&self) -> Option<Value> {
        self.as_ref().map_or(Some(Value::Null), T::json_default)
    }

    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        if input.is_null() {
            return Some(None);
        }
        T::from_input(input, loc, errors).map(Some)
    }

    fn when_missing() -> Option<Self> {
        Some(None)
    }

    fn input_kind() -> super::InputKind {
        T::input_kind()
    }

    fn input_text(&self) -> Option<String> {
        self.as_ref().and_then(T::input_text)
    }
}

/// Parse every item of a JSON array, each at its index, or record
/// `error_type` when the input is no array.
fn items<T: FromInput>(
    input: &Value,
    loc: &[Loc],
    errors: &mut InputErrors,
    error_type: &str,
    message: &str,
) -> Option<Vec<T>> {
    let Value::Array(items) = input else {
        errors.push(loc, error_type, message, input, None);
        return None;
    };
    let mut parsed: Vec<T> = Vec::with_capacity(items.len());
    let mut failed: bool = false;
    for (index, item) in items.iter().enumerate() {
        let mut item_loc: Vec<Loc> = loc.to_vec();
        item_loc.push(Loc::from(index));
        match T::from_input(item, &item_loc, errors) {
            Some(value) => parsed.push(value),
            None => failed = true,
        }
    }
    (!failed).then_some(parsed)
}

impl<T: FromInput> FromInput for Vec<T> {
    const IS_SEQUENCE: bool = true;

    fn json_schema(generator: &mut JsonSchemaGenerator) -> Map<String, Value> {
        object([
            ("items", Value::Object(T::json_schema(generator))),
            ("type", Value::from("array")),
        ])
    }

    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        items(
            input,
            loc,
            errors,
            "list_type",
            "Input should be a valid list",
        )
    }
}

/// A Python `set[T]`: a JSON array whose items parse as `T`, duplicates
/// dropped after parsing (`[" a ", "a"]` is one string). Anything else is
/// Pydantic's `set_type`.
impl<T: FromInput + Ord> FromInput for BTreeSet<T> {
    const IS_SEQUENCE: bool = true;

    fn json_schema(generator: &mut JsonSchemaGenerator) -> Map<String, Value> {
        object([
            ("items", Value::Object(T::json_schema(generator))),
            ("type", Value::from("array")),
            ("uniqueItems", Value::from(true)),
        ])
    }

    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        items(
            input,
            loc,
            errors,
            "set_type",
            "Input should be a valid set",
        )
        .map(|parsed: Vec<T>| parsed.into_iter().collect())
    }
}

impl<T: FromInput> FromInput for IndexMap<String, T> {
    fn json_schema(generator: &mut JsonSchemaGenerator) -> Map<String, Value> {
        object([
            (
                "additionalProperties",
                Value::Object(T::json_schema(generator)),
            ),
            ("type", Value::from("object")),
        ])
    }

    /// A `dict[str, T]`: every key stripped like a string field, every
    /// value parsed at `loc + [key]`, insertion order kept (a repeated key
    /// keeps its first position and its last value, as a Python `dict`).
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        let Value::Object(object) = input else {
            errors.push(
                loc,
                "dict_type",
                "Input should be a valid dictionary",
                input,
                None,
            );
            return None;
        };
        let mut parsed: Self = Self::with_capacity(object.len());
        let mut failed: bool = false;
        for (key, item) in object {
            let mut item_loc: Vec<Loc> = loc.to_vec();
            item_loc.push(Loc::from(key.as_str()));
            match T::from_input(item, &item_loc, errors) {
                Some(value) => {
                    parsed.insert(key.trim().to_owned(), value);
                }
                None => failed = true,
            }
        }
        (!failed).then_some(parsed)
    }
}
