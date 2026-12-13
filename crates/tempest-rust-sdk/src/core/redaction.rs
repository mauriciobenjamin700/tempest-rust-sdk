//! Redaction of personal data and credentials from log records.
//!
//! A service that handles personal data has to keep e-mails, tokens and
//! verification codes out of every log line, including the ones it did not
//! write itself. [`RedactionPolicy`] describes what to hide and
//! [`RedactionFilter`](super::RedactionFilter) applies it to a
//! [`LogRecord`](super::LogRecord) before any formatter sees it.
//!
//! The patterns are the Python SDK's, compiled with `fancy-regex` because
//! they use look-around. Python's `\w`, `\s` and `\b` are spelled out as
//! explicit classes so they match what Python's `re` matches: `\w` is a
//! letter, a number or `_`; `\s` adds the four ASCII separators
//! `\x1c`–`\x1f` to Unicode white space.

use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::LazyLock;

use fancy_regex::{Captures, NoExpand, Regex};
use serde_json::{Map, Value};

use crate::python;

/// The default text that replaces every redacted value.
pub const REDACTED: &str = "[REDACTED]";

/// Key fragments whose value is always redacted.
///
/// Matching is by **substring** on the key normalized to lower case with
/// `-` turned into `_`, so `access_token`, `X-API-Key`, `Set-Cookie` and
/// `client_secret` all match. Substring matching errs on the side of
/// hiding: `email_verified` and `token_type` are redacted too.
///
/// A short, common name such as `code` or `pin` would hide `status_code`
/// as well, so it goes in [`RedactionPolicyOptions::exact_keys`] instead.
pub const DEFAULT_REDACT_KEYS: &[&str] = &[
    "api_key",
    "apikey",
    "authorization",
    "cookie",
    "credential",
    "email",
    "otp",
    "passwd",
    "password",
    "private_key",
    "secret",
    "signature",
    "token",
    "verification_code",
];

/// Path segments under which the SDK's own routes take a token in the URL.
///
/// The segment after each is a live, single-use credential: whoever reads
/// it can redeem it.
pub const CAPABILITY_PATH_SEGMENTS: &[&str] =
    &["activate", "email-change", "email-verify", "password-reset"];

const PY_WORD: &str = r"\p{L}\p{N}_";

const PY_SPACE: &str = r"\s\x1c-\x1f";

fn compile(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|error| panic!("invalid built-in pattern: {error}"))
}

/// An e-mail address anywhere in a string.
pub static EMAIL_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| compile(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}"));

/// A `Bearer <credential>` pair, the shape of an `Authorization` header.
pub static BEARER_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    compile(&format!(
        r"(?i)(?<![{PY_WORD}])Bearer[{PY_SPACE}]+[A-Za-z0-9\-._~+/]+=*"
    ))
});

/// A compact JWS: three base64url segments, the header starting `eyJ`.
///
/// The signature segment may be empty, which is what an `alg: none` token
/// looks like.
pub static JWT_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    compile(&format!(
        r"(?<![{PY_WORD}])eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]*"
    ))
});

/// A third-party secret API key written `sk_...` / `rk_...`.
///
/// Covers the `RevenueCat` secret key and the Stripe secret and restricted
/// keys. Not part of [`DEFAULT_REDACT_PATTERNS`]: a policy opts in with
/// [`RedactionPolicyOptions::extra_patterns`].
pub static SECRET_KEY_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    compile(&format!(
        r"(?<![{PY_WORD}])(?:sk|rk)_(?:live_|test_)?[A-Za-z0-9]{{8,}}"
    ))
});

/// The token segment of a [`CAPABILITY_PATH_SEGMENTS`] URL.
///
/// Only the segment itself matches, so `/auth/password-reset/<token>`
/// reads `/auth/password-reset/[REDACTED]`. The literal sibling routes
/// (`/password-reset/request`, `/email-change/confirm`) are left alone.
pub static CAPABILITY_PATH_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    let behind: Vec<String> = CAPABILITY_PATH_SEGMENTS
        .iter()
        .map(|segment| format!("(?<=/{segment}/)"))
        .collect();
    compile(&format!(
        r#"(?:{})(?!(?:request|confirm)(?:[/?#{PY_SPACE}]|$))[^/?#{PY_SPACE}"']+"#,
        behind.join("|")
    ))
});

/// A `signature=` or `*token=` parameter of a query string.
pub static CAPABILITY_QUERY_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    compile(&format!(
        r"(?i)(?:^|(?<=[?&]))(?P<key>[{PY_WORD}.-]*(?:token|signature)=)[^&#]*"
    ))
});

/// The patterns redacted from free text by default, in application order.
pub static DEFAULT_REDACT_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    vec![
        JWT_PATTERN.clone(),
        BEARER_PATTERN.clone(),
        EMAIL_PATTERN.clone(),
        CAPABILITY_PATH_PATTERN.clone(),
    ]
});

/// How deep [`RedactionPolicy::redact_value`] walks nested containers.
const MAX_DEPTH: usize = 8;

fn replace_all<'t>(
    pattern: &Regex,
    text: &'t str,
    replace: impl FnMut(&Captures<'_, str>) -> String,
    replacement: &str,
) -> Cow<'t, str> {
    pattern
        .try_replacen(text, 0, replace)
        .unwrap_or_else(|_| Cow::Owned(replacement.to_owned()))
}

/// Hide the credentials the SDK itself puts in URLs.
///
/// Replaces the token segment of every [`CAPABILITY_PATH_SEGMENTS`] route
/// and the value of every `signature=` / `*token=` query parameter. Apply
/// it separately to a path and to a query string, which is what
/// [`AccessLogMiddleware`](crate::api::AccessLogMiddleware) does.
///
/// ```
/// use tempest_rust_sdk::core::{RedactCapabilityUrlOptions, redact_capability_url};
///
/// let path: String = redact_capability_url("/auth/password-reset/abc123", &RedactCapabilityUrlOptions::default());
/// assert_eq!(path, "/auth/password-reset/[REDACTED]");
/// let query: String = redact_capability_url("expires=60&signature=deadbeef", &RedactCapabilityUrlOptions::default());
/// assert_eq!(query, "expires=60&signature=[REDACTED]");
/// ```
#[must_use]
pub fn redact_capability_url(value: &str, options: &RedactCapabilityUrlOptions) -> String {
    let replacement: &str = &options.replacement;
    let path: Cow<'_, str> = CAPABILITY_PATH_PATTERN
        .try_replacen(value, 0, NoExpand(replacement))
        .unwrap_or_else(|_| Cow::Owned(replacement.to_owned()));
    replace_all(
        &CAPABILITY_QUERY_PATTERN,
        &path,
        |captures: &Captures<'_, str>| format!("{}{replacement}", &captures["key"]),
        replacement,
    )
    .into_owned()
}

/// The keyword arguments of [`redact_capability_url`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedactCapabilityUrlOptions {
    /// What a hidden value is written as. Defaults to [`REDACTED`].
    pub replacement: String,
}

impl Default for RedactCapabilityUrlOptions {
    fn default() -> Self {
        Self {
            replacement: REDACTED.to_owned(),
        }
    }
}

fn build_key_value_pattern(replacement: &str) -> Regex {
    let marker: String = if replacement.is_empty() {
        String::new()
    } else {
        format!("{}|", fancy_regex::escape(replacement))
    };
    let bare: String = format!(r#"[^{PY_SPACE}"',;&}}\]]"#);
    let group: String = format!(r#"\[[^{PY_SPACE}"',;&}}\[\]]*\]"#);
    let closers: String = format!(r"[\]}}]+(?={bare})");
    compile(&format!(
        r#"(?i)(?<![{PY_WORD}-])(?P<key>[{PY_WORD}-]++)(?P<sep>["']?[{PY_SPACE}]*[=:][{PY_SPACE}]*["']?)(?P<value>(?:(?:basic|bearer|digest|token)[{PY_SPACE}]+)?(?:{marker}{group}|{bare}|{closers})++)"#
    ))
}

fn normalize_key(key: &str) -> String {
    key.to_lowercase().replace('-', "_")
}

/// The keyword arguments of [`RedactionPolicy::new`], with the Python
/// defaults.
///
/// Use `extra_keys` / `extra_patterns` to add domain terms without
/// restating the defaults; set `keys` / `patterns` only to replace them.
#[derive(Debug, Clone)]
pub struct RedactionPolicyOptions {
    /// Base sensitive key fragments. Defaults to [`DEFAULT_REDACT_KEYS`].
    pub keys: Vec<String>,
    /// Additional key fragments, added to `keys`.
    pub extra_keys: Vec<String>,
    /// Keys matched by **equality** after the same normalization, for a
    /// short name a substring would over-match: `code` hides `code` and
    /// `Code` but leaves `status_code` alone.
    pub exact_keys: Vec<String>,
    /// Base text patterns. Defaults to [`DEFAULT_REDACT_PATTERNS`].
    pub patterns: Vec<Regex>,
    /// Additional text patterns, applied after `patterns`.
    pub extra_patterns: Vec<Regex>,
    /// The text written in place of each redacted value. Defaults to
    /// [`REDACTED`]. Written literally: `$` and `\` have no meaning in it.
    pub replacement: String,
}

impl Default for RedactionPolicyOptions {
    fn default() -> Self {
        Self {
            keys: DEFAULT_REDACT_KEYS
                .iter()
                .map(|key| (*key).to_owned())
                .collect(),
            extra_keys: Vec::new(),
            exact_keys: Vec::new(),
            patterns: DEFAULT_REDACT_PATTERNS.clone(),
            extra_patterns: Vec::new(),
            replacement: REDACTED.to_owned(),
        }
    }
}

/// What [`RedactionFilter`](super::RedactionFilter) hides from a log record.
///
/// Two mechanisms run together:
///
/// - **Sensitive keys**: any mapping key whose normalized name contains one
///   of the key fragments (or equals one of the exact keys) has its whole
///   value replaced. The same keys drive a `key=value` / `key: value`
///   pattern over free text, so `?token=abc` and `{'password': 'x'}`
///   quoted in a message are caught.
/// - **Text patterns**: every string has each pattern replaced. The
///   defaults cover e-mail addresses, `Bearer` credentials, JWTs and the
///   token segment of the SDK's capability routes.
///
/// ```
/// use tempest_rust_sdk::core::RedactionPolicy;
///
/// let policy: RedactionPolicy = RedactionPolicy::default();
/// assert_eq!(
///     policy.redact_text("login a@b.com password=hunter2"),
///     "login [REDACTED] password=[REDACTED]",
/// );
/// ```
#[derive(Debug, Clone)]
pub struct RedactionPolicy {
    fragments: Vec<String>,
    exact: HashSet<String>,
    compiled: Vec<Regex>,
    key_value: Regex,
    replacement: String,
}

impl Default for RedactionPolicy {
    fn default() -> Self {
        Self::new(RedactionPolicyOptions::default())
    }
}

impl RedactionPolicy {
    /// Normalize the key fragments and compile the `key=value` pattern once.
    #[must_use]
    pub fn new(options: RedactionPolicyOptions) -> Self {
        let mut fragments: Vec<String> = options
            .keys
            .iter()
            .chain(&options.extra_keys)
            .map(|key| normalize_key(key))
            .collect();
        fragments.sort();
        fragments.dedup();
        let exact: HashSet<String> = options
            .exact_keys
            .iter()
            .map(|key| normalize_key(key))
            .collect();
        let compiled: Vec<Regex> = options
            .patterns
            .into_iter()
            .chain(options.extra_patterns)
            .collect();
        Self {
            fragments,
            exact,
            compiled,
            key_value: build_key_value_pattern(&options.replacement),
            replacement: options.replacement,
        }
    }

    /// The text written in place of each redacted value.
    #[must_use]
    pub fn replacement(&self) -> &str {
        &self.replacement
    }

    /// Whether a key's value must be redacted whole.
    ///
    /// The key is normalized to lower case with `-` turned into `_`. It
    /// matches when it equals one of the exact keys or contains one of the
    /// fragments.
    #[must_use]
    pub fn is_sensitive_key(&self, key: &str) -> bool {
        let normalized: String = normalize_key(key);
        self.exact.contains(&normalized)
            || self
                .fragments
                .iter()
                .any(|fragment| normalized.contains(fragment.as_str()))
    }

    /// Redact sensitive `key=value` pairs and pattern matches.
    ///
    /// The key and separator of a `key=value` pair are kept, so the line
    /// still says *what* was hidden. A value that already **is** the
    /// replacement is left as is, which keeps redaction idempotent.
    ///
    /// A pattern that fails at match time (`fancy-regex` gives up past its
    /// backtracking limit) hides the whole text rather than let it through.
    #[must_use]
    pub fn redact_text(&self, text: &str) -> String {
        let mut current: String = text.to_owned();
        if (!self.fragments.is_empty() || !self.exact.is_empty())
            && (current.contains('=') || current.contains(':'))
        {
            current = replace_all(
                &self.key_value,
                &current,
                |captures: &Captures<'_, str>| self.replace_pair(captures),
                &self.replacement,
            )
            .into_owned();
        }
        for pattern in &self.compiled {
            current = pattern
                .try_replacen(&current, 0, NoExpand(&self.replacement))
                .map_or_else(|_| self.replacement.clone(), Cow::into_owned);
        }
        current
    }

    fn replace_pair(&self, captures: &Captures<'_, str>) -> String {
        let whole: &str = &captures[0];
        if !self.is_sensitive_key(&captures["key"]) || captures["value"] == self.replacement {
            return whole.to_owned();
        }
        format!(
            "{}{}{}",
            &captures["key"], &captures["sep"], self.replacement
        )
    }

    /// Redact a value of any shape, recursing into containers.
    ///
    /// Objects have sensitive keys replaced and the remaining values
    /// redacted; arrays are redacted item by item; strings go through
    /// [`redact_text`](Self::redact_text); booleans, numbers and `null` are
    /// kept. Past eight levels of nesting the rest is rendered as Python's
    /// `str()` would render it and redacted as text, so a deep structure
    /// cannot hide a secret below the limit. The input is not mutated.
    #[must_use]
    pub fn redact_value(&self, value: &Value) -> Value {
        self.redact_at(value, 0)
    }

    fn redact_at(&self, value: &Value, depth: usize) -> Value {
        match value {
            Value::Null | Value::Bool(_) | Value::Number(_) => value.clone(),
            Value::String(text) => Value::String(self.redact_text(text)),
            _ if depth >= MAX_DEPTH => Value::String(self.redact_text(&python::repr_value(value))),
            Value::Object(entries) => Value::Object(
                entries
                    .iter()
                    .map(|(key, item)| {
                        let redacted: Value = if self.is_sensitive_key(key) {
                            Value::String(self.replacement.clone())
                        } else {
                            self.redact_at(item, depth + 1)
                        };
                        (key.clone(), redacted)
                    })
                    .collect::<Map<String, Value>>(),
            ),
            Value::Array(items) => Value::Array(
                items
                    .iter()
                    .map(|item| self.redact_at(item, depth + 1))
                    .collect(),
            ),
        }
    }

    /// Redact a structure where it stands, with no depth limit.
    ///
    /// The counterpart of [`redact_value`](Self::redact_value) for a payload
    /// that must keep its shape: an object has sensitive keys' values
    /// replaced and the others redacted, an array has its items redacted,
    /// a string goes through [`redact_text`](Self::redact_text). The walk
    /// uses an explicit stack, so a node fifty levels down is still an
    /// object, never its text.
    ///
    /// ```
    /// use serde_json::{Value, json};
    /// use tempest_rust_sdk::core::RedactionPolicy;
    ///
    /// let mut event: Value = json!({"vars": {"headers": {"authorization": "Bearer abc"}}});
    /// RedactionPolicy::default().redact_in_place(&mut event);
    /// assert_eq!(event, json!({"vars": {"headers": {"authorization": "[REDACTED]"}}}));
    /// ```
    pub fn redact_in_place(&self, value: &mut Value) {
        let mut pending: Vec<&mut Value> = vec![value];
        while let Some(node) = pending.pop() {
            match node {
                Value::String(text) => *text = self.redact_text(text),
                Value::Object(entries) => {
                    for (key, item) in entries.iter_mut() {
                        if self.is_sensitive_key(key) {
                            *item = Value::String(self.replacement.clone());
                        } else {
                            pending.push(item);
                        }
                    }
                }
                Value::Array(items) => pending.extend(items.iter_mut()),
                Value::Null | Value::Bool(_) | Value::Number(_) => {}
            }
        }
    }
}
