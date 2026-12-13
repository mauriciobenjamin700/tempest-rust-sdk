//! `WebPushSettings`: the VAPID keys and the push TTL.

use std::sync::LazyLock;

use fancy_regex::Regex;

use crate::python::{repr_str, strip};
use crate::settings::{SecretStr, Settings, WebPushKwargs};

/// The pattern a VAPID `sub` claim must match, case-insensitively: the
/// Python `VAPID_SUBJECT_PATTERN`.
///
/// Ported from `py_vapid` 1.9.4's `_check_sub`, character for character,
/// quirk included: the trailing `$` anchors only the `https://` branch, so
/// a `mailto:` address may be followed by anything.
pub const VAPID_SUBJECT_PATTERN: &str = r"^(mailto:.+@((localhost|[%\w-]+(\.[%\w-]+)+|([0-9a-f]{1,4}):+([0-9a-f]{1,4})?)))|https:\/\/(localhost|[\w-]+\.[\w\.-]+|([0-9a-f]{1,4}:+)+([0-9a-f]{1,4})?)$";

/// [`VAPID_SUBJECT_PATTERN`] for `fancy-regex`, matched from the start as
/// `re.match` does: `\w` spelled as Python's class, `$` as Python's (the
/// end, or before a final newline), `\/` as `/`.
static VAPID_SUBJECT: LazyLock<Regex> = LazyLock::new(|| {
    let word: &str = r"\p{L}\p{N}_";
    let pattern: String = VAPID_SUBJECT_PATTERN
        .replace(r"\/", "/")
        .replace(r"[\w-]", &format!("[{word}-]"))
        .replace(r"[%\w-]", &format!("[%{word}-]"))
        .replace(r"[\w\.-]", &format!(r"[{word}\.-]"))
        .replace('$', r"(?=\n?\z)");
    Regex::new(&format!(r"(?i)\A(?:{pattern})")).expect("the VAPID pattern compiles")
});

/// Whether `py_vapid` would sign with this `sub` claim: a `mailto:<email>`
/// or `https://<host>` value.
#[must_use]
pub fn is_valid_vapid_subject(subject: &str) -> bool {
    VAPID_SUBJECT.is_match(subject).unwrap_or(false)
}

/// Say what is wrong with an invalid subject, for the error message.
fn describe(subject: &str) -> String {
    let stripped: &str = strip(subject);
    if stripped.is_empty() {
        return "an empty value".to_owned();
    }
    if stripped.contains('@') && !stripped.contains(':') {
        return "a bare e-mail; prefix it with 'mailto:'".to_owned();
    }
    if stripped.to_lowercase().starts_with("http://") {
        return "an http:// URL; use https://".to_owned();
    }
    repr_str(subject)
}

/// Refuse a `sub` claim `py_vapid` would not sign with.
///
/// `name` is what the value is called in the message (the setting, or an
/// argument).
///
/// # Errors
///
/// The message naming what the value is instead (`got a bare e-mail;
/// prefix it with 'mailto:'`).
pub fn check_vapid_subject(subject: &str, name: &str) -> Result<(), String> {
    if is_valid_vapid_subject(subject) {
        return Ok(());
    }
    Err(format!(
        "{name} must be 'mailto:<email>' or 'https://<host>' (got {})",
        describe(subject)
    ))
}

/// Web Push / VAPID configuration: the Python `WebPushSettings`. Each
/// field reads the variable of the same name in upper case.
///
/// With `VAPID_PRIVATE_KEY` set, a `VAPID_SUBJECT` the push signature
/// would reject refuses the build, instead of every push failing later.
#[derive(Debug, Clone, PartialEq, Eq, Settings)]
#[settings(model_validator = Self::check_subject)]
pub struct WebPushSettings {
    /// `VAPID_PUBLIC_KEY`: URL-safe base64 public key, advertised to the
    /// browsers. Default: `""`.
    #[settings(default)]
    pub vapid_public_key: String,
    /// `VAPID_PRIVATE_KEY`: URL-safe base64 private key; empty turns
    /// sending off. Default: `""`.
    #[settings(default)]
    pub vapid_private_key: SecretStr,
    /// `VAPID_SUBJECT`: `mailto:` or `https://` contact in the VAPID JWT.
    /// Default: `mailto:admin@example.com`.
    #[settings(default = "mailto:admin@example.com")]
    pub vapid_subject: String,
    /// `WEBPUSH_DEFAULT_TTL_SECONDS`: TTL of an outgoing notification when
    /// the caller names none. Default: `86400`.
    #[settings(default = 86_400, ge = 0)]
    pub webpush_default_ttl_seconds: i64,
}

impl WebPushSettings {
    /// Refuse a subject the signature would reject, when a key signs.
    fn check_subject(&self) -> Result<(), String> {
        if self.vapid_private_key.is_empty() {
            return Ok(());
        }
        check_vapid_subject(&self.vapid_subject, "VAPID_SUBJECT")
    }

    /// The dispatcher's options: the Python `webpush_kwargs()`. The public
    /// key goes to the browsers, not to the dispatcher, so it is left out.
    #[must_use]
    pub fn webpush_kwargs(&self) -> WebPushKwargs {
        WebPushKwargs {
            vapid_private_key: self.vapid_private_key.get_secret_value().to_owned(),
            vapid_subject: self.vapid_subject.clone(),
            ttl_seconds: self.webpush_default_ttl_seconds,
        }
    }

    /// Whether Web Push dispatch is configured: a private key is set.
    #[must_use]
    pub const fn webpush_enabled(&self) -> bool {
        !self.vapid_private_key.is_empty()
    }
}
