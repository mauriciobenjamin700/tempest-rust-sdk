//! The Unicode data of the pinned Python, embedded so normalization does
//! not drift with the Rust toolchain.
//!
//! `unicode_tables.json` is written by `scripts/python_fixtures.py` from
//! Python's `unicodedata` (Unicode 15.1 for Python 3.13): which code points
//! are assigned, which are letters or digits (`str.isalnum`, what the
//! tokenizer's `[^\W_]` matches) and where `str.casefold` differs from
//! `str.lower`. Rust's standard library follows a newer Unicode, so a code
//! point Python does not know yet is passed through untouched, as Python
//! passes it.

use std::sync::LazyLock;

use serde::Deserialize;

/// The raw document, as recorded.
const TABLES_JSON: &str = include_str!("unicode_tables.json");

/// The parsed tables.
#[derive(Deserialize)]
struct Tables {
    /// The `unicodedata.unidata_version` the tables come from.
    unidata_version: String,
    /// Inclusive ranges of assigned code points (category other than `Cn`).
    assigned: Vec<(u32, u32)>,
    /// Inclusive ranges of `str.isalnum` code points.
    word: Vec<(u32, u32)>,
    /// `(code point, casefold)` where `str.casefold` is not `str.lower`.
    casefold: Vec<(u32, String)>,
}

/// The tables, parsed on first use.
static TABLES: LazyLock<Tables> = LazyLock::new(|| {
    serde_json::from_str(TABLES_JSON).unwrap_or_else(|_| Tables {
        unidata_version: String::new(),
        assigned: Vec::new(),
        word: Vec::new(),
        casefold: Vec::new(),
    })
});

/// Whether `ranges` covers `point`.
fn covers(ranges: &[(u32, u32)], point: u32) -> bool {
    ranges
        .binary_search_by(|&(start, end)| {
            if end < point {
                std::cmp::Ordering::Less
            } else if start > point {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

/// The Unicode version the tables were recorded from (`"15.1.0"`).
pub(crate) fn unidata_version() -> &'static str {
    &TABLES.unidata_version
}

/// Whether Python's `unicodedata` knows `character`.
pub(crate) fn is_assigned(character: char) -> bool {
    covers(&TABLES.assigned, u32::from(character))
}

/// Python's `str.isalnum` for one character.
pub(crate) fn is_word(character: char) -> bool {
    covers(&TABLES.word, u32::from(character))
}

/// Append Python's `str.casefold` of `character` to `output`.
pub(crate) fn push_casefold(character: char, output: &mut String) {
    if !is_assigned(character) {
        output.push(character);
        return;
    }
    let point: u32 = u32::from(character);
    match TABLES
        .casefold
        .binary_search_by_key(&point, |(code, _)| *code)
    {
        Ok(found) => output.push_str(&TABLES.casefold[found].1),
        Err(_) => output.extend(character.to_lowercase()),
    }
}
