//! Python `Literal[...]` and string `Enum` members, by exact value.

use serde_json::{Map, Value};

use super::InputErrors;
use crate::python::repr_str;
use crate::schemas::Loc;

/// Parse a Python `Literal[...]`: the exact string, no strip, no case
/// folding, or Pydantic's `literal_error` listing every choice.
pub(crate) fn literal<T: Copy>(
    input: &Value,
    choices: &[(&str, T)],
    loc: &[Loc],
    errors: &mut InputErrors,
) -> Option<T> {
    choice(input, choices, "literal_error", loc, errors)
}

/// Parse a Python string `Enum` member by value: the exact string, or
/// Pydantic's `enum` error listing every value.
#[cfg(any(feature = "settings", feature = "share"))]
pub(crate) fn enum_member<T: Copy>(
    input: &Value,
    choices: &[(&str, T)],
    loc: &[Loc],
    errors: &mut InputErrors,
) -> Option<T> {
    choice(input, choices, "enum", loc, errors)
}

/// The exact string among `choices`, or `error_type` with Pydantic's
/// `Input should be 'a', 'b' or 'c'`.
fn choice<T: Copy>(
    input: &Value,
    choices: &[(&str, T)],
    error_type: &str,
    loc: &[Loc],
    errors: &mut InputErrors,
) -> Option<T> {
    if let Value::String(text) = input
        && let Some((_, value)) = choices.iter().find(|(choice, _)| choice == text)
    {
        return Some(*value);
    }
    let quoted: Vec<String> = choices.iter().map(|(choice, _)| repr_str(choice)).collect();
    let expected: String = match quoted.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} or {last}", rest.join(", ")),
        _ => quoted.join(""),
    };
    errors.push(
        loc,
        error_type,
        format!("Input should be {expected}"),
        input,
        Some(Map::from_iter([(
            "expected".to_owned(),
            Value::from(expected),
        )])),
    );
    None
}
