//! What a `minijinja` environment needs to print as Jinja2 does: the
//! escaping of `markupsafe` and the autoescape choice by file extension.
//! Shared by the e-mail templates and the admin pages.

use std::path::Path;

use minijinja::{AutoEscape, Error, ErrorKind, Output, State, Value};

/// `markupsafe.escape`: the five characters Jinja escapes, with the
/// numeric references Python writes.
pub(crate) fn markupsafe_escape(text: &str) -> String {
    let mut escaped: String = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&#34;"),
            '\'' => escaped.push_str("&#39;"),
            other => escaped.push(other),
        }
    }
    escaped
}

/// Print a value as Jinja's autoescaping environment prints it.
pub(crate) fn formatter(
    output: &mut Output<'_>,
    state: &mut State<'_, '_>,
    value: &Value,
) -> Result<(), Error> {
    if matches!(state.auto_escape(), AutoEscape::Html)
        && !value.is_safe()
        && !value.is_undefined()
        && !value.is_none()
    {
        return output
            .write_str(&markupsafe_escape(&value.to_string()))
            .map_err(|_| Error::new(ErrorKind::WriteFailure, "could not write the output"));
    }
    minijinja::escape_formatter(output, state, value)
}

/// `select_autoescape(["html", "htm", "xml"])`.
pub(crate) fn auto_escape(name: &str) -> AutoEscape {
    let escaped: bool = Path::new(name)
        .extension()
        .and_then(std::ffi::OsStr::to_str)
        .is_some_and(|extension| {
            ["html", "htm", "xml"]
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known))
        });
    if escaped {
        AutoEscape::Html
    } else {
        AutoEscape::None
    }
}
