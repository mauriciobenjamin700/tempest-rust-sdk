//! Moderation without a classifier: the port of the `FakeModerationBackend`
//! of `testing/fakes/genai.py`.

use std::collections::BTreeSet;

use indexmap::IndexMap;

use super::control::{Shared, Steering, steerable};
use crate::genai::{GenAiError, GenAiFuture, ModerationBackend, ModerationResult};
use crate::text::casefold;

/// The score of a flagged text when none is given.
const FLAGGED_SCORE: f64 = 0.99;

/// The category of a trigger registered without one.
const FAKE_CATEGORY: &str = "fake";

#[derive(Default)]
struct State {
    steering: Steering<GenAiError>,
    triggers: IndexMap<String, String>,
    checked: Vec<String>,
}

/// A [`ModerationBackend`] that flags what you tell it to flag, anywhere in
/// the text and in any case. A clean text scores `0`.
///
/// ```
/// use tempest_rust_sdk::genai::ModerationBackend;
/// use tempest_rust_sdk::testing::fakes::FakeModerationBackend;
///
/// # tokio::runtime::Runtime::new().unwrap().block_on(async {
/// let moderator = FakeModerationBackend::default();
/// moderator.flag_as("idiota", "insult");
/// assert_eq!(moderator.check("Seu IDIOTA").await?.categories, ["insult"]);
/// assert!(!moderator.check("Bom dia").await?.flagged);
/// assert_eq!(moderator.checked(), ["Seu IDIOTA", "Bom dia"]);
/// # Ok::<(), tempest_rust_sdk::genai::GenAiError>(())
/// # }).unwrap();
/// ```
#[derive(Debug, Clone)]
pub struct FakeModerationBackend {
    state: Shared<State>,
    flagged_score: f64,
}

steerable!(FakeModerationBackend, GenAiError);

impl Default for FakeModerationBackend {
    /// Flags nothing yet; a flagged text will score `0.99`.
    fn default() -> Self {
        Self::new(FLAGGED_SCORE)
    }
}

impl FakeModerationBackend {
    /// Flags nothing yet; a flagged text will score `flagged_score`.
    #[must_use]
    pub fn new(flagged_score: f64) -> Self {
        Self {
            state: Shared::default(),
            flagged_score,
        }
    }

    /// Flag any text with `substring`, under the category `fake`.
    pub fn flag(&self, substring: &str) {
        self.flag_as(substring, FAKE_CATEGORY);
    }

    /// Flag any text with `substring`, under `category`.
    pub fn flag_as(&self, substring: &str, category: impl Into<String>) {
        self.state
            .lock()
            .triggers
            .insert(casefold(substring), category.into());
    }

    /// Every text checked, in order.
    #[must_use]
    pub fn checked(&self) -> Vec<String> {
        self.state.lock().checked.clone()
    }
}

impl ModerationBackend for FakeModerationBackend {
    fn check<'a>(&'a self, text: &'a str) -> GenAiFuture<'a, ModerationResult> {
        Box::pin(async move {
            let mut state = self.state.lock();
            state.steering.record("check")?;
            state.checked.push(text.to_owned());
            let haystack: String = casefold(text);
            let categories: BTreeSet<&String> = state
                .triggers
                .iter()
                .filter(|(needle, _)| haystack.contains(needle.as_str()))
                .map(|(_, category)| category)
                .collect();
            let flagged: bool = !categories.is_empty();
            Ok(ModerationResult {
                flagged,
                categories: categories.into_iter().cloned().collect(),
                score: if flagged { self.flagged_score } else { 0.0 },
            })
        })
    }
}
