//! Moderation of prompts and replies.
//!
//! A [`ModerationBackend`] screens a text. [`RuleModerator`] is the block
//! list, with no dependency; a classifier or a provider's endpoint is one
//! `impl` away. Python's `ClassifierModerator` runs a local model and stays
//! out (D9).

use std::collections::{BTreeSet, HashSet};
use std::fmt;
use std::sync::LazyLock;

use fancy_regex::Regex;
use serde::Serialize;
use unicode_normalization::UnicodeNormalization;

use super::error::GenAiError;
use super::protocols::GenAiFuture;
use crate::text::{casefold, is_word_character};

/// The most bytes the terms of a block list take together: 16 MiB.
pub const MAX_BLOCKLIST_BYTES: usize = 16 * 1024 * 1024;

/// The invisible format characters.
static FORMAT_CHARACTERS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\p{Cf}").expect("a valid pattern"));

/// The verdict on a text.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct ModerationResult {
    /// Whether the text goes against the policy.
    pub flagged: bool,
    /// What it matched; empty when clean.
    pub categories: Vec<String>,
    /// Confidence of the strongest match, from `0` to `1`.
    pub score: f64,
}

/// Anything that screens a text.
pub trait ModerationBackend: Send + Sync {
    /// The verdict on `text`.
    fn check<'a>(&'a self, text: &'a str) -> GenAiFuture<'a, ModerationResult>;
}

/// The form terms and texts are compared in: NFKC, without the invisible
/// format characters (`Cf`), casefolded.
fn normalize_for_matching(text: &str) -> String {
    let composed: String = text.nfkc().collect();
    casefold(&FORMAT_CHARACTERS.replace_all(&composed, ""))
}

/// A block list: a term anywhere in the text, as a whole word and in any
/// case, flags it.
///
/// A zero-width space inside the word or its fullwidth spelling still
/// matches. A letter of another script that looks the same does not: list
/// that spelling too.
///
/// ```
/// # tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
/// use tempest_rust_sdk::genai::{ModerationBackend, RuleModerator};
///
/// let moderator: RuleModerator = RuleModerator::new(&["secret", "c++"]).unwrap();
/// assert!(moderator.check("the S\u{200b}ECRET plan").await.unwrap().flagged);
/// assert!(!moderator.check("secretary").await.unwrap().flagged);
/// # });
/// ```
///
/// The cost of a check does not grow with the number of terms, so the list
/// can come from a table.
#[derive(Clone)]
pub struct RuleModerator {
    category: String,
    terms: HashSet<String>,
    lengths: BTreeSet<usize>,
}

impl fmt::Debug for RuleModerator {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RuleModerator")
            .field("category", &self.category)
            .field("terms", &self.terms.len())
            .finish_non_exhaustive()
    }
}

impl RuleModerator {
    /// A moderator reporting the category `blocked`.
    ///
    /// # Errors
    ///
    /// [`GenAiError::Invalid`] when the terms take more than
    /// [`MAX_BLOCKLIST_BYTES`]. The message shows none of them.
    pub fn new<T: AsRef<str>>(blocklist: &[T]) -> Result<Self, GenAiError> {
        Self::with_category(blocklist, "blocked")
    }

    /// A moderator reporting `category`. Terms with nothing visible are
    /// ignored.
    ///
    /// # Errors
    ///
    /// As [`new`](Self::new).
    pub fn with_category<T: AsRef<str>>(
        blocklist: &[T],
        category: &str,
    ) -> Result<Self, GenAiError> {
        let mut terms: HashSet<String> = HashSet::new();
        let mut lengths: BTreeSet<usize> = BTreeSet::new();
        let bytes: usize = blocklist.iter().map(|term| term.as_ref().len()).sum();
        if bytes > MAX_BLOCKLIST_BYTES {
            return Err(GenAiError::Invalid(format!(
                "the block list has {bytes} bytes of terms, more than {MAX_BLOCKLIST_BYTES}"
            )));
        }
        for term in blocklist {
            let term: String = normalize_for_matching(term.as_ref());
            if !term.is_empty() {
                lengths.insert(term.len());
                terms.insert(term);
            }
        }
        Ok(Self {
            category: category.to_owned(),
            terms,
            lengths,
        })
    }

    /// Whether `text`, already normalized, has a term with no word character
    /// glued to either side.
    fn matches(&self, text: &str) -> bool {
        let mut glued: bool = false;
        text.char_indices().any(|(start, character)| {
            let begins: bool = !std::mem::replace(&mut glued, is_word_character(character));
            begins
                && self
                    .lengths
                    .iter()
                    .map(|length| start + length)
                    .take_while(|end| *end <= text.len())
                    .any(|end| {
                        text.get(start..end)
                            .is_some_and(|word| self.terms.contains(word))
                            && !text[end..].chars().next().is_some_and(is_word_character)
                    })
        })
    }
}

impl ModerationBackend for RuleModerator {
    fn check<'a>(&'a self, text: &'a str) -> GenAiFuture<'a, ModerationResult> {
        Box::pin(async move {
            let flagged: bool = self.matches(&normalize_for_matching(text));
            Ok(ModerationResult {
                flagged,
                categories: if flagged {
                    vec![self.category.clone()]
                } else {
                    Vec::new()
                },
                score: if flagged { 1.0 } else { 0.0 },
            })
        })
    }
}
