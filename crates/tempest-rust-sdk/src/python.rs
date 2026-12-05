//! Python built-in behaviors the port must reproduce exactly.

use std::fmt::Write;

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

#[cfg(test)]
mod tests {
    use super::{repr_str, strip};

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
