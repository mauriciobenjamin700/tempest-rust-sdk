//! The prompt the daemon cut without saying so.

use serde_json::Value;

use super::Body;
use super::requests::Engine;
use crate::python::repr_str;

/// How far above half the window the count of a cut prompt lands.
///
/// Ollama cuts a prompt longer than the window to about half of it and
/// answers `200`. Python measured half plus 2 or 3 at every window tried
/// (0.30.11, 2048 to 16384), so the band is narrow: a prompt that fits and
/// lands in it gets a false warning.
const TRUNCATION_SLACK_TOKENS: u64 = 16;

/// The target of the warning, for a log filter.
const LOG_TARGET: &str = "tempest_rust_sdk::genai::ollama";

fn positive(value: Option<&Value>) -> Option<u64> {
    value.and_then(Value::as_u64).filter(|count| *count > 0)
}

/// The window a request asks for.
pub(super) fn requested_window(payload: &Body) -> Option<u64> {
    positive(payload.get("options")?.get("num_ctx"))
}

/// Whether `count` is what a cut prompt reports in a `window`.
const fn looks_truncated(count: u64, window: u64) -> bool {
    let half: u64 = window / 2;
    (half <= count && count <= half + TRUNCATION_SLACK_TOKENS) || count >= window
}

impl Engine {
    /// Log a warning when `reply` (the reply, or the last line of a stream)
    /// shows that the daemon cut the prompt. `requested` is the window of
    /// the request; without one, it is the window of the loaded model.
    pub(super) async fn warn_if_truncated(&self, requested: Option<u64>, reply: &Body) {
        let Some(count) = positive(reply.get("prompt_eval_count")) else {
            return;
        };
        let window: Option<u64> = match requested {
            Some(window) => Some(window),
            None => self.loaded_window().await,
        };
        let Some(window) = window.filter(|window| looks_truncated(count, *window)) else {
            return;
        };
        let model: &str = &self.daemon.model;
        tracing::warn!(
            target: LOG_TARGET,
            model,
            prompt_eval_count = count,
            num_ctx = window,
            "Ollama model {} evaluated {count} prompt tokens with a {window}-token context \
             window: an overflowing prompt is cut to about half the window without an error, so \
             this prompt was likely truncated. Raise num_ctx on the generator.",
            repr_str(model),
        );
    }

    /// The window the model is loaded with, asked until the daemon knows.
    async fn loaded_window(&self) -> Option<u64> {
        if let Some(window) = self.loaded_num_ctx.get() {
            return Some(*window);
        }
        let window: u64 = self.lookup_loaded_window().await?;
        Some(*self.loaded_num_ctx.get_or_init(|| window))
    }

    /// `context_length` of this model in `/api/ps`. A lookup that fails
    /// skips the check: it must not fail the call.
    async fn lookup_loaded_window(&self) -> Option<u64> {
        let listing: Body = match self.daemon.get("/api/ps").await {
            Ok(listing) => listing,
            Err(error) => {
                tracing::debug!(target: LOG_TARGET, %error, "Ollama /api/ps lookup failed");
                return None;
            }
        };
        let model: &str = &self.daemon.model;
        let latest: String = format!("{model}:latest");
        let is_model = |name: Option<&Value>| -> bool {
            name.and_then(Value::as_str)
                .is_some_and(|name| name == model || name == latest)
        };
        listing
            .get("models")?
            .as_array()?
            .iter()
            .filter(|entry| is_model(entry.get("name")) || is_model(entry.get("model")))
            .find_map(|entry| positive(entry.get("context_length")))
    }
}
