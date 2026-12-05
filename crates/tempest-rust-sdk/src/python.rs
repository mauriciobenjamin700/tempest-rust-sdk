//! Python built-in behaviors the port must reproduce exactly.

use std::fmt::Write;

use serde_json::Value;

/// Whether `character` is whitespace for Python's `str.strip()`.
///
/// Unicode `White_Space` plus the four ASCII separators `\x1c`–`\x1f`,
/// which Python strips and Rust's `char::is_whitespace` does not.
pub(crate) fn is_python_whitespace(character: char) -> bool {
    character.is_whitespace() || ('\x1c'..='\x1f').contains(&character)
}

/// Python's `str.strip()` with no argument.
pub(crate) fn strip(value: &str) -> &str {
    value.trim_matches(is_python_whitespace)
}

/// Python's `repr()` of a `str`.
///
/// Single quotes unless the text holds a `'` and no `"`. Backslash, the
/// chosen quote, `\t`, `\n` and `\r` are escaped, and the remaining ASCII
/// control characters become `\xhh`.
pub(crate) fn repr_str(value: &str) -> String {
    let quote: char = if value.contains('\'') && !value.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut rendered: String = String::with_capacity(value.len() + 2);
    rendered.push(quote);
    for character in value.chars() {
        match character {
            '\\' => rendered.push_str("\\\\"),
            '\t' => rendered.push_str("\\t"),
            '\n' => rendered.push_str("\\n"),
            '\r' => rendered.push_str("\\r"),
            control if control < ' ' || control == '\x7f' => {
                let _ = write!(rendered, "\\x{:02x}", u32::from(control));
            }
            other if other == quote => {
                rendered.push('\\');
                rendered.push(other);
            }
            other => rendered.push(other),
        }
    }
    rendered.push(quote);
    rendered
}

/// Python's `repr()` of a `float`: the shortest round-trip digits, with
/// an exponent of two digits or more outside `1e-4 <= |x| < 1e16`.
pub(crate) fn repr_float(value: f64) -> String {
    if value.is_nan() {
        return "nan".to_owned();
    }
    if value.is_infinite() {
        return if value > 0.0 { "inf" } else { "-inf" }.to_owned();
    }
    let magnitude: f64 = value.abs();
    if magnitude != 0.0 && !(1e-4..1e16).contains(&magnitude) {
        let scientific: String = format!("{value:e}");
        let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
        let (sign, digits) = exponent
            .strip_prefix('-')
            .map_or(("+", exponent), |digits| ("-", digits));
        return format!("{mantissa}e{sign}{digits:0>2}");
    }
    let plain: String = format!("{value}");
    if plain.contains('.') {
        plain
    } else {
        format!("{plain}.0")
    }
}

/// Python's `repr()` of the value a JSON document decodes to.
pub(crate) fn repr_value(value: &Value) -> String {
    match value {
        Value::Null => "None".to_owned(),
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        Value::Number(number) => number
            .as_i64()
            .map(|integer| integer.to_string())
            .or_else(|| number.as_u64().map(|integer| integer.to_string()))
            .unwrap_or_else(|| repr_float(number.as_f64().unwrap_or(f64::NAN))),
        Value::String(text) => repr_str(text),
        Value::Array(items) => {
            let inner: Vec<String> = items.iter().map(repr_value).collect();
            format!("[{}]", inner.join(", "))
        }
        Value::Object(entries) => {
            let inner: Vec<String> = entries
                .iter()
                .map(|(key, item)| format!("{}: {}", repr_str(key), repr_value(item)))
                .collect();
            format!("{{{}}}", inner.join(", "))
        }
    }
}

/// Python's `str()` of a JSON-decoded value: the text itself for a
/// string, `repr()` for everything else.
#[cfg(any(feature = "db", feature = "api", feature = "auth"))]
pub(crate) fn str_value(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => repr_value(other),
    }
}

/// Python's truthiness of a JSON-decoded value.
#[cfg(any(feature = "db", feature = "auth"))]
pub(crate) fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|float| float != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(entries) => !entries.is_empty(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[cfg(feature = "db")]
    use super::{is_truthy, str_value};
    use super::{repr_float, repr_str, repr_value, strip};

    #[test]
    fn value_repr_matches_python() {
        assert_eq!(
            repr_value(&json!([1, "a", null, true, 1.5])),
            "[1, 'a', None, True, 1.5]"
        );
        assert_eq!(repr_value(&json!({"lo": 1})), "{'lo': 1}");
        assert_eq!(repr_float(1.0), "1.0");
        assert_eq!(repr_float(1e20), "1e+20");
        assert_eq!(repr_float(1.5e-5), "1.5e-05");
        assert_eq!(repr_float(0.0001), "0.0001");
        assert_eq!(repr_float(-2.5e16), "-2.5e+16");
    }

    #[cfg(feature = "db")]
    #[test]
    fn str_and_truthiness_match_python() {
        assert_eq!(str_value(&json!("a_b")), "a_b");
        assert_eq!(str_value(&json!(false)), "False");
        for falsy in [
            json!(null),
            json!(false),
            json!(0),
            json!(0.0),
            json!(""),
            json!([]),
            json!({}),
        ] {
            assert!(!is_truthy(&falsy), "{falsy}");
        }
        for truthy in [
            json!(true),
            json!(-1),
            json!("0"),
            json!([0]),
            json!({"a": null}),
        ] {
            assert!(is_truthy(&truthy), "{truthy}");
        }
    }

    #[test]
    fn repr_matches_python() {
        assert_eq!(repr_str("price"), "'price'");
        assert_eq!(repr_str("it's"), "\"it's\"");
        assert_eq!(repr_str("a'b\"c"), "'a\\'b\"c'");
        assert_eq!(repr_str("tab\there\\"), "'tab\\there\\\\'");
        assert_eq!(repr_str("\u{1}"), "'\\x01'");
        assert_eq!(repr_str("ção"), "'ção'");
    }

    #[test]
    fn strip_matches_python() {
        assert_eq!(strip("\u{1c} a \u{a0}\n"), "a");
        assert_eq!(strip("   "), "");
    }
}
