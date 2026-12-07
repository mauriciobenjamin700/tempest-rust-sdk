//! Text normalization for matching what people type against known names:
//! the port of `tempest_fastapi_sdk.text.normalize`.

use unicode_normalization::char::{canonical_combining_class, decompose_compatible};

use super::tables::{is_assigned, is_word, push_casefold};

/// Remove combining marks: `"São Tomé"` becomes `"Sao Tome"`.
///
/// Decomposes to NFKD and drops every combining character (canonical
/// combining class other than zero), so a letter keeps its base and loses
/// its accent; `"ç"` becomes `"c"` and the ligature `"ﬁ"` becomes `"fi"`.
///
/// ```
/// use tempest_rust_sdk::text::strip_accents;
///
/// assert_eq!(strip_accents("São Tomé"), "Sao Tome");
/// ```
#[must_use]
pub fn strip_accents(text: &str) -> String {
    let mut stripped: String = String::with_capacity(text.len());
    for character in text.chars() {
        if is_assigned(character) {
            decompose_compatible(character, |part| {
                if canonical_combining_class(part) == 0 {
                    stripped.push(part);
                }
            });
        } else {
            stripped.push(character);
        }
    }
    stripped
}

/// The canonical form used for matching.
///
/// Accents stripped ([`strip_accents`]), case folded as Python's
/// `str.casefold` (`"ß"` becomes `"ss"`), every run of characters that is
/// not a letter or digit replaced by one space, and the ends trimmed. Empty
/// when `text` has no letter or digit.
///
/// ```
/// use tempest_rust_sdk::text::normalize_text;
///
/// assert_eq!(normalize_text("  São José-dos Campos/SP "), "sao jose dos campos sp");
/// ```
#[must_use]
pub fn normalize_text(text: &str) -> String {
    let mut folded: String = String::with_capacity(text.len());
    for character in strip_accents(text).chars() {
        push_casefold(character, &mut folded);
    }
    let mut normalized: String = String::with_capacity(folded.len());
    for word in folded.split(|character: char| !is_word(character)) {
        if word.is_empty() {
            continue;
        }
        if !normalized.is_empty() {
            normalized.push(' ');
        }
        normalized.push_str(word);
    }
    normalized
}

/// One normalized word and where it sits in the original text.
///
/// `start` and `end` count characters (code points), as Python's string
/// offsets do, not bytes; `original` is the word as written, so slicing is
/// never needed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    /// The normalized word ([`normalize_text`] of it).
    pub text: String,
    /// Offset of its first character in the original string.
    pub start: usize,
    /// Offset just past its last character.
    pub end: usize,
    /// The word as written.
    pub original: String,
}

/// Split `text` into normalized words with their original offsets.
///
/// One token per run of letters or digits, in order. A word whose
/// normalized form is empty is skipped.
///
/// ```
/// use tempest_rust_sdk::text::tokenize;
///
/// let tokens = tokenize("São-Paulo");
/// assert_eq!(tokens[1].text, "paulo");
/// assert_eq!((tokens[1].start, tokens[1].end), (4, 9));
/// ```
#[must_use]
pub fn tokenize(text: &str) -> Vec<Token> {
    let mut tokens: Vec<Token> = Vec::new();
    let mut word: String = String::new();
    let mut start: usize = 0;
    let mut flush = |word: &mut String, start: usize, end: usize| {
        if word.is_empty() {
            return;
        }
        let normalized: String = normalize_text(word);
        let original: String = std::mem::take(word);
        if !normalized.is_empty() {
            tokens.push(Token {
                text: normalized,
                start,
                end,
                original,
            });
        }
    };
    let mut position: usize = 0;
    for character in text.chars() {
        if is_word(character) {
            if word.is_empty() {
                start = position;
            }
            word.push(character);
        } else {
            flush(&mut word, start, position);
        }
        position += 1;
    }
    flush(&mut word, start, position);
    tokens
}
