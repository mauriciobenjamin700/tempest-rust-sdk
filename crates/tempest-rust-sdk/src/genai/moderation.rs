//! Moderation of prompts and replies.
//!
//! A [`ModerationBackend`] screens a text. [`RuleModerator`] is the block
//! list, with no dependency; a classifier or a provider's endpoint is one
//! `impl` away. Python's `ClassifierModerator` runs a local model and stays
//! out (D9).

use fancy_regex::Regex;
use serde::Serialize;
use unicode_normalization::UnicodeNormalization;

use super::protocols::GenAiFuture;
use crate::text::casefold;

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
fn normalize_for_matching(text: &str, format_characters: &Regex) -> String {
    let composed: String = text.nfkc().collect();
    casefold(&format_characters.replace_all(&composed, ""))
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
/// let moderator: RuleModerator = RuleModerator::new(&["secret", "c++"]);
/// assert!(moderator.check("the S\u{200b}ECRET plan").await.unwrap().flagged);
/// assert!(!moderator.check("secretary").await.unwrap().flagged);
/// # });
/// ```
#[derive(Debug, Clone)]
pub struct RuleModerator {
    category: String,
    format_characters: Regex,
    terms: Option<Regex>,
}

impl RuleModerator {
    /// A moderator reporting the category `blocked`.
    ///
    /// # Panics
    ///
    /// When the list is too large to compile as one pattern (megabytes of
    /// terms).
    #[must_use]
    pub fn new(blocklist: &[&str]) -> Self {
        Self::with_category(blocklist, "blocked")
    }

    /// A moderator reporting `category`. Terms with nothing visible are
    /// ignored.
    ///
    /// # Panics
    ///
    /// As [`new`](Self::new).
    #[must_use]
    pub fn with_category(blocklist: &[&str], category: &str) -> Self {
        let format_characters: Regex = Regex::new(r"\p{Cf}").expect("a valid pattern");
        let terms: Vec<String> = blocklist
            .iter()
            .map(|term| normalize_for_matching(term, &format_characters))
            .filter(|term| !term.is_empty())
            .map(|term| fancy_regex::escape(&term).into_owned())
            .collect();
        let pattern: String = format!(
            r"(?<![\p{{L}}\p{{N}}_])(?:{})(?![\p{{L}}\p{{N}}_])",
            terms.join("|")
        );
        Self {
            category: category.to_owned(),
            format_characters,
            terms: (!terms.is_empty())
                .then(|| Regex::new(&pattern).expect("escaped terms are a valid pattern")),
        }
    }
}

impl ModerationBackend for RuleModerator {
    fn check<'a>(&'a self, text: &'a str) -> GenAiFuture<'a, ModerationResult> {
        let normalized: String = normalize_for_matching(text, &self.format_characters);
        let flagged: Result<bool, fancy_regex::Error> = self
            .terms
            .as_ref()
            .map_or(Ok(false), |terms| terms.is_match(&normalized));
        Box::pin(async move {
            let flagged: bool =
                flagged.map_err(|error| super::GenAiError::Failed(Box::new(error)))?;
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
