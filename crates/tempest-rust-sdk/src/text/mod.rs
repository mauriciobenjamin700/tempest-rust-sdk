//! Text matching without a model: normalization, edit distance, fuzzy
//! lookup. The port of `tempest_fastapi_sdk.text`.
//!
//! For "what did the user mean?" over a known list of names (cities,
//! products, categories), lexical matching answers faster and more
//! predictably than an embedding model: no weights, no GPU, a typo costs
//! one edit.
//!
//! - [`normalize_text`] / [`strip_accents`] / [`tokenize`]: one canonical
//!   form (no accents, case folded, punctuation as spaces), tokens with
//!   their offsets in the original string.
//! - [`levenshtein`] / [`similarity`] / [`trigrams`]: edit distance with
//!   adjacent swaps, the `0..1` ratio, the trigram set.
//! - [`FuzzyIndex`]: names to values, exact and typo-tolerant search
//!   through a trigram index.
//!
//! Lengths and offsets count characters (code points), as Python does.
//! The Unicode data is Python's (see [`unidata_version`]), so a string
//! normalizes to the same text in both SDKs whatever Unicode version the
//! Rust toolchain ships.

mod fuzzy;
mod normalize;
#[cfg(feature = "geo")]
mod sequence;
mod similarity;
mod tables;

pub use fuzzy::{CutoffError, FuzzyIndex, FuzzyMatch, SearchOptions, max_edits};
pub use normalize::{Token, normalize_text, strip_accents, tokenize};
#[cfg(feature = "geo")]
pub(crate) use sequence::sequence_ratio;
pub use similarity::{levenshtein, similarity, trigrams};

/// The Unicode version of the embedded tables: the `unicodedata` of the
/// pinned Python (`"15.1.0"`).
#[must_use]
pub fn unidata_version() -> &'static str {
    tables::unidata_version()
}

/// Python's `re.findall(r"\w+", text.lower())`: runs of letters, digits and
/// `_`, lower case, accents kept.
pub(crate) fn lowercase_words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|character: char| !is_word_character(character))
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Whether Python's `\w` matches `character`.
pub(crate) fn is_word_character(character: char) -> bool {
    character == '_' || tables::is_word(character)
}

/// Python's `str.casefold` using the embedded Python Unicode tables.
pub(crate) fn casefold(text: &str) -> String {
    let mut folded: String = String::with_capacity(text.len());
    for character in text.chars() {
        tables::push_casefold(character, &mut folded);
    }
    folded
}
