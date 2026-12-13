//! The `typ` and `amr` claim vocabulary shared by every token the SDK mints.
//!
//! Port of `tempest_fastapi_sdk.utils.token_types`. One signing secret backs
//! the access token, the refresh token and the token that bridges the two
//! steps of an MFA login; without a type marker the three verify alike, and
//! the MFA-pending token would authorize every request as a full session.
//! `auth::BearerToken` (feature `api`) accepts only [`ACCESS_TOKEN_TYPE`]
//! unless told otherwise.

use std::sync::LazyLock;

use serde_json::{Map, Value};

/// `typ` of a token that authorizes API calls.
pub const ACCESS_TOKEN_TYPE: &str = "access";

/// `typ` of a token that only buys a new access/refresh pair.
pub const REFRESH_TOKEN_TYPE: &str = "refresh";

/// `typ` of the token bridging step one and step two of an MFA login.
pub const MFA_TOKEN_TYPE: &str = "mfa";

/// `typ` of a short-lived SSE ticket: it opens one event stream and
/// authorizes nothing else.
pub const STREAM_TOKEN_TYPE: &str = "stream";

/// Claim names read as the token type, in order, when `typ` is absent.
///
/// Covers the two legacy spellings (`type`, `token_type`) so a migrated
/// `{"type": "refresh"}` token is classified as a refresh token by default
/// rather than reaching the untyped fallback.
pub const DEFAULT_LEGACY_TYPE_CLAIMS: &[&str] = &["type", "token_type"];

static DEFAULT_LEGACY_CLAIMS_OWNED: LazyLock<Vec<String>> = LazyLock::new(|| {
    DEFAULT_LEGACY_TYPE_CLAIMS
        .iter()
        .map(|claim| (*claim).to_owned())
        .collect()
});

/// Claim listing how the session was authenticated (RFC 8176, `amr`).
pub const AMR_CLAIM: &str = "amr";

/// `amr` value for a password check (RFC 8176).
pub const AMR_PASSWORD: &str = "pwd";

/// `amr` value for a one-time code: a TOTP code or a single-use recovery
/// code, both "one-time password" in RFC 8176.
pub const AMR_OTP: &str = "otp";

/// `amr` value for a `WebAuthn` assertion (RFC 8176: proof of possession of a
/// hardware-secured key).
pub const AMR_HARDWARE_KEY: &str = "hwk";

/// `amr` value for a session an OAuth provider authenticated. Not in the
/// RFC 8176 registry: the SDK cannot see which methods the provider used.
pub const AMR_EXTERNAL: &str = "ext";

/// `amr` value for a session opened by a single-use emailed link (account
/// activation or password reset). Not in the RFC 8176 registry, and kept out
/// of [`MFA_AMR_METHODS`]: a link is one factor.
pub const AMR_EMAIL_LINK: &str = "email";

/// `amr` of a session opened with the password alone.
pub const PASSWORD_AMR: &[&str] = &[AMR_PASSWORD];

/// `amr` of a session that passed the password and the second factor.
pub const MFA_AMR: &[&str] = &[AMR_PASSWORD, AMR_OTP];

/// The `amr` values that prove a second factor by default.
pub const MFA_AMR_METHODS: &[&str] = &[AMR_OTP];

/// Claim naming the actor behind a delegated token (RFC 8693, `act`).
///
/// An impersonation token carries `{"sub": <operator id>}` here; read it
/// with [`token_actor`].
pub const ACT_CLAIM: &str = "act";

/// The keyword arguments of [`token_type_allowed`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TokenTypeOptions<'a> {
    /// Refuse a payload whose type cannot be determined instead of
    /// accepting it. Closes the migration window at the cost of logging out
    /// sessions minted before `typ`.
    pub strict: bool,
    /// Extra claim names to read the type from, in order, when `typ` is
    /// absent: defaults to [`DEFAULT_LEGACY_TYPE_CLAIMS`] (`type`,
    /// `token_type`). Pass `&[]` to read none.
    pub legacy_claims: &'a [String],
}

impl Default for TokenTypeOptions<'_> {
    fn default() -> Self {
        Self {
            strict: false,
            legacy_claims: DEFAULT_LEGACY_CLAIMS_OWNED.as_slice(),
        }
    }
}

/// Whether a decoded token's type is one of `accepted`.
///
/// `typ` decides when it is a string; otherwise the first string among
/// `legacy_claims` (default [`DEFAULT_LEGACY_TYPE_CLAIMS`]). Without either,
/// the markers the SDK stamped before `typ` existed classify the token:
/// `refresh: true` is a refresh token, `purpose: "mfa_pending"` an
/// MFA-pending one, and any other `purpose` is a single-purpose token that
/// passes only where that purpose is accepted. A token with none of these
/// passes unless `strict`.
///
/// ```
/// use serde_json::json;
/// use tempest_rust_sdk::auth::{ACCESS_TOKEN_TYPE, TokenTypeOptions, token_type_allowed};
///
/// let reset = json!({"purpose": "password_reset"});
/// let options = TokenTypeOptions::default();
/// assert!(!token_type_allowed(reset.as_object().unwrap(), &[ACCESS_TOKEN_TYPE], options));
///
/// let legacy = json!({"type": "refresh"});
/// assert!(!token_type_allowed(legacy.as_object().unwrap(), &[ACCESS_TOKEN_TYPE], options));
///
/// let custom = json!({"kind": "refresh"});
/// let claims: Vec<String> = vec!["kind".to_owned()];
/// let strict = TokenTypeOptions { strict: true, legacy_claims: &claims };
/// assert!(token_type_allowed(custom.as_object().unwrap(), &[ACCESS_TOKEN_TYPE], options));
/// assert!(!token_type_allowed(custom.as_object().unwrap(), &[ACCESS_TOKEN_TYPE], strict));
/// ```
#[must_use]
pub fn token_type_allowed<S: AsRef<str>>(
    payload: &Map<String, Value>,
    accepted: &[S],
    options: TokenTypeOptions<'_>,
) -> bool {
    let is_accepted = |kind: &str| -> bool { accepted.iter().any(|item| item.as_ref() == kind) };
    let declared: Option<&str> = payload.get("typ").and_then(Value::as_str).or_else(|| {
        options
            .legacy_claims
            .iter()
            .find_map(|claim| payload.get(claim).and_then(Value::as_str))
    });
    if let Some(declared) = declared {
        return is_accepted(declared);
    }
    if payload.get("refresh") == Some(&Value::Bool(true)) {
        return is_accepted(REFRESH_TOKEN_TYPE);
    }
    match payload.get("purpose") {
        None | Some(Value::Null) => !options.strict,
        Some(Value::String(purpose)) if purpose == "mfa_pending" => is_accepted(MFA_TOKEN_TYPE),
        Some(Value::String(purpose)) => is_accepted(purpose),
        Some(_) => false,
    }
}

/// Who is acting behind a decoded token, if anyone.
///
/// `None` only when `act` is absent (or `null`). A malformed `act`, not an
/// object with a non-empty string `sub`, is `"unknown"`, so a guard never
/// reads a broken delegation as the user's own session.
///
/// ```
/// use serde_json::json;
/// use tempest_rust_sdk::auth::token_actor;
///
/// let delegated = json!({"sub": "u1", "act": {"sub": "op7"}});
/// assert_eq!(token_actor(delegated.as_object().unwrap()).as_deref(), Some("op7"));
/// assert_eq!(token_actor(json!({"sub": "u1"}).as_object().unwrap()), None);
/// ```
#[must_use]
pub fn token_actor(payload: &Map<String, Value>) -> Option<String> {
    match payload.get(ACT_CLAIM) {
        None | Some(Value::Null) => None,
        Some(Value::Object(act)) => Some(
            act.get("sub")
                .and_then(Value::as_str)
                .filter(|actor| !actor.is_empty())
                .unwrap_or("unknown")
                .to_owned(),
        ),
        Some(_) => Some("unknown".to_owned()),
    }
}

/// The `amr` methods of a decoded token, in the order they were stamped.
///
/// `None` when the claim is absent or not a list of strings: callers treat
/// it as "no second factor proven".
///
/// ```
/// use serde_json::json;
/// use tempest_rust_sdk::auth::token_amr;
///
/// let claims = json!({"amr": ["pwd", "otp"]});
/// assert_eq!(token_amr(claims.as_object().unwrap()), Some(vec!["pwd".to_owned(), "otp".to_owned()]));
/// assert_eq!(token_amr(json!({"amr": "otp"}).as_object().unwrap()), None);
/// ```
#[must_use]
pub fn token_amr(payload: &Map<String, Value>) -> Option<Vec<String>> {
    payload
        .get(AMR_CLAIM)?
        .as_array()?
        .iter()
        .map(|method| method.as_str().map(str::to_owned))
        .collect()
}
