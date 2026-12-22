//! What a failure says, and to whom.

use std::sync::LazyLock;

use fancy_regex::Regex;

use super::tools::AgentToolError;
use crate::genai::{GenAiError, ToolError};

/// The shapes a credential takes in the message of an HTTP client or of a
/// database driver, with what each is replaced by: a parameter whose name
/// has `key`, `token`, `secret` or `password` in it, an `Authorization`
/// value, and the password of a URL, with or without a user.
static SECRET_PATTERNS: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    [
        (
            r#"(?i)([?&;][\w.\-]*?(?:key|token|secret|password|passwd|pwd)[\w.\-]*=)[^&#\s'"]+"#,
            "${1}***",
        ),
        (
            r#"(?i)\b((?:proxy-)?authorization["']?\s*[:=]\s*["']?)((?:bearer|basic|token|digest)\s+)?[^\s"',}]+"#,
            "${1}${2}***",
        ),
        (
            r"(?i)(\b[a-z][a-z0-9+.\-]*://[^\s:/@]*:)[^\s@/]+@",
            "${1}***@",
        ),
    ]
    .into_iter()
    .filter_map(|(pattern, replacement)| {
        Regex::new(pattern).ok().map(|regex| (regex, replacement))
    })
    .collect()
});

/// Replace the obvious credentials of an error text by `***`. A backstop:
/// a secret in another shape goes through.
pub(super) fn mask_secrets(text: &str) -> String {
    SECRET_PATTERNS
        .iter()
        .fold(text.to_owned(), |text, (pattern, replacement)| {
            pattern
                .try_replacen(&text, 0, *replacement)
                .map_or_else(|_| "***".to_owned(), std::borrow::Cow::into_owned)
        })
}

/// One failure as the model reads it and as the trace records it.
pub(super) struct Failure {
    pub(super) observation: String,
    pub(super) error: String,
}

impl Failure {
    pub(super) fn shown(text: String) -> Self {
        Self {
            observation: text.clone(),
            error: text,
        }
    }

    /// The failure of the tool `tool`. An [`AgentToolError`] was written to
    /// be shown; anything else shows its type, unless `expose`.
    pub(super) fn of_tool(agent: &str, tool: &str, error: &ToolError, expose: bool) -> Self {
        if let Some(curated) = error.downcast_ref::<AgentToolError>() {
            return Self::shown(format!("AgentToolError: {curated}"));
        }
        let kind: &str = error.kind();
        tracing::warn!(agent, tool, kind, "an agent tool failed");
        let detailed: String = mask_secrets(&format!("{kind}: {}", error.message()));
        tracing::debug!(agent, tool, error = detailed, "what the tool failed with");
        if expose {
            return Self::shown(detailed);
        }
        Self {
            observation: format!("tool failed: {kind}"),
            error: format!("{kind}: the tool failed (details withheld)"),
        }
    }
}

/// The failure of a model call, for the trace and the answer of the run.
/// The text of the error is as private as a tool's: it can carry the URL
/// or the key of the provider.
pub(super) fn model_failure(agent: &str, error: &GenAiError, expose: bool) -> String {
    let detailed: String = mask_secrets(&format!("GenAiError: {error}"));
    tracing::debug!(agent, error = detailed, "what the model call failed with");
    if expose {
        return detailed;
    }
    match error {
        GenAiError::Hosted(hosted) => format!(
            "HostedApiError: {} answered {} (details withheld)",
            hosted.provider, hosted.status_code
        ),
        _ => "GenAiError: the model call failed (details withheld)".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::{SECRET_PATTERNS, mask_secrets};

    #[test]
    fn every_pattern_compiles() {
        assert_eq!(SECRET_PATTERNS.len(), 3);
    }

    #[test]
    fn a_password_without_a_user_is_masked_too() {
        assert_eq!(
            mask_secrets("cannot reach redis://:hunter2@cache:6379/0"),
            "cannot reach redis://:***@cache:6379/0"
        );
    }
}
