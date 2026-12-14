//! The panel's signed session cookie, its CSRF tokens and revocations:
//! the port of `tempest_fastapi_sdk.admin.session`.

use std::fmt;
use std::sync::Arc;

use axum::http::HeaderMap;
use chrono::{DateTime, Utc};
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Map, Value};
use sha1::{Digest, Sha1};
use sha2::Sha256;

use crate::api::{ClearCookieOptions, SameSite, SetCookieOptions, clear_cookie, set_cookie};
use crate::encoding::{decode_base64_lenient, encode_base64};
use crate::python::{compare_digest, dumps_compact, request_cookie};
use crate::throttle::ThrottleBackend;

/// The panel clock: Python's `utcnow()`, injectable so a test pins time.
pub type AdminClock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

/// Mints `secrets.token_urlsafe(nbytes)`, injectable so a test pins it.
pub type AdminTokenFactory = Arc<dyn Fn(usize) -> String + Send + Sync>;

/// Default lifetime of an admin session cookie (8 hours).
pub const ADMIN_SESSION_MAX_AGE_SECONDS: i64 = 60 * 60 * 8;

/// Key prefix under which a revoked session is marked.
pub const ADMIN_SESSION_REVOKED_PREFIX: &str = "admin-session-revoked:";

/// Key prefix under which a used submission nonce is recorded.
pub const ADMIN_SUBMISSION_NONCE_PREFIX: &str = "admin-submission-nonce:";

/// Longest submission nonce accepted; a 32-byte token is 43 characters.
pub const ADMIN_SUBMISSION_NONCE_MAX_LENGTH: usize = 64;

/// HMAC salt of [`admin_credential_digest`], distinct from the cookie's.
pub const ADMIN_CREDENTIAL_DIGEST_SALT: &[u8] = b"tempest-admin-credential";

/// Cookie carrying the signed pre-login CSRF token of `/login`.
pub const ADMIN_LOGIN_CSRF_COOKIE: &str = "tempest_admin_login_csrf";

/// How long a login form stays submittable after it was rendered.
pub const ADMIN_LOGIN_CSRF_MAX_AGE_SECONDS: i64 = 60 * 60;

/// `itsdangerous` salt of the session cookie.
pub const ADMIN_SESSION_SALT: &str = "tempest-admin-session";

/// `itsdangerous` salt of the login CSRF cookie.
pub const ADMIN_LOGIN_CSRF_SALT: &str = "tempest-admin-login-csrf";

/// `secrets.token_urlsafe(nbytes)`: `nbytes` random bytes, URL-safe base64.
#[must_use]
pub fn token_urlsafe(nbytes: usize) -> String {
    let mut bytes: Vec<u8> = vec![0; nbytes];
    if getrandom::fill(&mut bytes).is_err() {
        tracing::error!("the OS random source failed; refusing to mint a weak token");
    }
    encode_base64(&bytes)
}

/// `itsdangerous.TimestampSigner` with its defaults: SHA-1 HMAC over a
/// `django-concat` derived key, `value.timestamp.signature`.
#[derive(Clone)]
pub(crate) struct TimestampSigner {
    key: Vec<u8>,
    clock: AdminClock,
}

impl fmt::Debug for TimestampSigner {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TimestampSigner")
            .finish_non_exhaustive()
    }
}

pub(crate) fn base64_decode(text: &str) -> Option<Vec<u8>> {
    if !text
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'='))
    {
        return None;
    }
    let standard: String = text.replace('-', "+").replace('_', "/");
    let padded: String = format!("{standard}{}", "=".repeat((4 - standard.len() % 4) % 4));
    decode_base64_lenient(padded.as_bytes())
}

impl TimestampSigner {
    pub(crate) fn new(secret_key: &str, salt: &str, clock: AdminClock) -> Self {
        let mut digest = Sha1::new();
        digest.update(salt.as_bytes());
        digest.update(b"signer");
        digest.update(secret_key.as_bytes());
        Self {
            key: digest.finalize().to_vec(),
            clock,
        }
    }

    fn signature(&self, value: &[u8]) -> Vec<u8> {
        let mut mac = <Hmac<Sha1> as KeyInit>::new_from_slice(&self.key)
            .unwrap_or_else(|_| unreachable!("HMAC takes a key of any length"));
        mac.update(value);
        mac.finalize().into_bytes().to_vec()
    }

    pub(crate) fn sign(&self, value: &str) -> String {
        let now: u64 = u64::try_from((self.clock)().timestamp()).unwrap_or_default();
        let bytes: Vec<u8> = now
            .to_be_bytes()
            .into_iter()
            .skip_while(|byte| *byte == 0)
            .collect();
        let stamped: String = format!("{value}.{}", encode_base64(&bytes));
        let signature: String = encode_base64(&self.signature(stamped.as_bytes()));
        format!("{stamped}.{signature}")
    }

    pub(crate) fn unsign(&self, signed: &str, max_age: i64) -> Option<String> {
        let (stamped, signature) = signed.rsplit_once('.')?;
        let given: Vec<u8> = base64_decode(signature)?;
        if !compare_digest(&given, &self.signature(stamped.as_bytes())) {
            return None;
        }
        let (value, stamp) = stamped.rsplit_once('.')?;
        let stamp: Vec<u8> = base64_decode(stamp)?;
        if stamp.len() > 8 {
            return None;
        }
        let issued: i64 = stamp
            .iter()
            .fold(0_i64, |acc, byte| (acc << 8) | i64::from(*byte));
        let age: i64 = (self.clock)().timestamp() - issued;
        if age > max_age || age < 0 {
            return None;
        }
        Some(value.to_owned())
    }
}

/// A signed-in admin: Python's `AdminSession`.
#[derive(Debug, Clone, PartialEq)]
pub struct AdminSession {
    /// The principal's id.
    pub principal_id: String,
    /// When the session began, as a POSIX timestamp.
    pub issued_at: f64,
    /// The CSRF token every form of the session posts.
    pub csrf_token: String,
    /// Whether the second factor is still owed.
    pub mfa_pending: bool,
    /// The id a logout revokes.
    pub session_id: String,
    /// [`admin_credential_digest`] of the principal at sign-in.
    pub credential_digest: String,
}

impl AdminSession {
    fn to_payload(&self) -> Value {
        let mut payload: Map<String, Value> = Map::new();
        payload.insert("pid".to_owned(), Value::from(self.principal_id.clone()));
        payload.insert("iat".to_owned(), Value::from(self.issued_at));
        payload.insert("csrf".to_owned(), Value::from(self.csrf_token.clone()));
        payload.insert("mfap".to_owned(), Value::from(self.mfa_pending));
        payload.insert("sid".to_owned(), Value::from(self.session_id.clone()));
        payload.insert(
            "cfp".to_owned(),
            Value::from(self.credential_digest.clone()),
        );
        Value::Object(payload)
    }

    fn from_payload(payload: &Map<String, Value>) -> Option<Self> {
        let text = |value: &Value| -> String { crate::python::str_value(value) };
        Some(Self {
            principal_id: text(payload.get("pid")?),
            issued_at: payload.get("iat")?.as_f64()?,
            csrf_token: text(payload.get("csrf")?),
            mfa_pending: payload.get("mfap").is_some_and(crate::python::is_truthy),
            session_id: payload.get("sid").map(text).unwrap_or_default(),
            credential_digest: payload.get("cfp").map(text).unwrap_or_default(),
        })
    }
}

/// The signed cookie that carries the [`AdminSession`]: Python's
/// `SignedCookieSessionStore`.
#[derive(Debug, Clone)]
pub struct SignedCookieSessionStore {
    signer: TimestampSigner,
    /// Cookie name.
    pub cookie_name: String,
    /// Cookie lifetime and signature age limit.
    pub max_age_seconds: i64,
    /// Whether the cookie is `Secure`.
    pub secure: bool,
    /// `SameSite` policy.
    pub same_site: SameSite,
    /// Cookie path: the admin prefix.
    pub path: String,
}

impl SignedCookieSessionStore {
    pub(crate) fn new(secret_key: &str, secure: bool, path: &str, clock: AdminClock) -> Self {
        Self {
            signer: TimestampSigner::new(secret_key, ADMIN_SESSION_SALT, clock),
            cookie_name: "tempest_admin".to_owned(),
            max_age_seconds: ADMIN_SESSION_MAX_AGE_SECONDS,
            secure,
            same_site: SameSite::Lax,
            path: path.to_owned(),
        }
    }

    /// The session of the request, `None` when absent or not authentic.
    #[must_use]
    pub fn load(&self, headers: &HeaderMap) -> Option<AdminSession> {
        let raw: String =
            request_cookie(headers, &self.cookie_name).filter(|raw| !raw.is_empty())?;
        let decoded: String = self.signer.unsign(&raw, self.max_age_seconds)?;
        let payload: Value = serde_json::from_str(&decoded).ok()?;
        AdminSession::from_payload(payload.as_object()?)
    }

    /// Set the cookie carrying `session`.
    pub fn save(&self, headers: &mut HeaderMap, session: &AdminSession) {
        let encoded: String = dumps_compact(&session.to_payload(), true);
        let signed: String = self.signer.sign(&encoded);
        let _ = set_cookie(
            headers,
            &self.cookie_name,
            &signed,
            &SetCookieOptions {
                max_age: Some(self.max_age_seconds),
                path: self.path.clone(),
                domain: None,
                http_only: true,
                secure: self.secure,
                samesite: self.same_site,
            },
        );
    }

    /// Expire the cookie.
    pub fn clear(&self, headers: &mut HeaderMap) {
        let _ = clear_cookie(headers, &self.cookie_name, &starlette_delete(&self.path));
    }
}

/// Starlette's `delete_cookie(key, path=path)`: no `HttpOnly`, no `Secure`.
fn starlette_delete(path: &str) -> ClearCookieOptions {
    ClearCookieOptions {
        path: path.to_owned(),
        domain: None,
        http_only: false,
        secure: false,
        samesite: SameSite::Lax,
    }
}

/// `HMAC-SHA256(secret, salt \0 fingerprint)[:32]` in hex, `""` when the
/// backend has no fingerprint: Python's `admin_credential_digest`.
#[must_use]
pub fn admin_credential_digest(secret_key: &str, fingerprint: Option<&str>) -> String {
    let Some(fingerprint) = fingerprint else {
        return String::new();
    };
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(secret_key.as_bytes())
        .unwrap_or_else(|_| unreachable!("HMAC takes a key of any length"));
    mac.update(ADMIN_CREDENTIAL_DIGEST_SALT);
    mac.update(b"\x00");
    mac.update(fingerprint.as_bytes());
    let digest: String = crate::encoding::hex(&mac.finalize().into_bytes());
    digest[..32].to_owned()
}

/// The pre-login CSRF token of `/login`, kept in its own signed cookie:
/// Python's `AdminLoginCSRF`.
#[derive(Debug, Clone)]
pub(crate) struct AdminLoginCsrf {
    signer: TimestampSigner,
    secure: bool,
    path: String,
}

impl AdminLoginCsrf {
    pub(crate) fn new(secret_key: &str, secure: bool, path: &str, clock: AdminClock) -> Self {
        Self {
            signer: TimestampSigner::new(secret_key, ADMIN_LOGIN_CSRF_SALT, clock),
            secure,
            path: path.to_owned(),
        }
    }

    pub(crate) fn current(&self, headers: &HeaderMap) -> Option<String> {
        let raw: String =
            request_cookie(headers, ADMIN_LOGIN_CSRF_COOKIE).filter(|raw| !raw.is_empty())?;
        self.signer.unsign(&raw, ADMIN_LOGIN_CSRF_MAX_AGE_SECONDS)
    }

    pub(crate) fn attach(&self, headers: &mut HeaderMap, token: &str) {
        let _ = set_cookie(
            headers,
            ADMIN_LOGIN_CSRF_COOKIE,
            &self.signer.sign(token),
            &SetCookieOptions {
                max_age: Some(ADMIN_LOGIN_CSRF_MAX_AGE_SECONDS),
                path: self.path.clone(),
                domain: None,
                http_only: true,
                secure: self.secure,
                samesite: SameSite::Lax,
            },
        );
    }

    pub(crate) fn verify(&self, headers: &HeaderMap, submitted: &str) -> bool {
        let Some(expected) = self.current(headers) else {
            return false;
        };
        !submitted.is_empty() && compare_digest(expected.as_bytes(), submitted.as_bytes())
    }

    pub(crate) fn clear(&self, headers: &mut HeaderMap) {
        let _ = clear_cookie(
            headers,
            ADMIN_LOGIN_CSRF_COOKIE,
            &starlette_delete(&self.path),
        );
    }
}

/// Server-side record of logged-out sessions and spent nonces: Python's
/// `AdminSessionRevocations` and `AdminSubmissionNonces` over one
/// throttle backend.
#[derive(Clone)]
pub(crate) struct AdminRevocations {
    pub(crate) backend: Arc<dyn ThrottleBackend>,
    pub(crate) ttl_seconds: u64,
}

impl fmt::Debug for AdminRevocations {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AdminRevocations")
            .field("ttl_seconds", &self.ttl_seconds)
            .finish_non_exhaustive()
    }
}

impl AdminRevocations {
    pub(crate) async fn revoke(&self, session: &AdminSession) {
        if session.session_id.is_empty() {
            return;
        }
        let key: String = format!("{ADMIN_SESSION_REVOKED_PREFIX}{}", session.session_id);
        if self.backend.incr(&key).await.is_ok() {
            let _ = self.backend.expire(&key, self.ttl_seconds).await;
        }
    }

    /// Python's `AdminSubmissionNonces.consume`: `true` only on the first
    /// submission of `nonce` by `session`.
    pub(crate) async fn consume_nonce(&self, session: &AdminSession, nonce: &str) -> bool {
        if nonce.is_empty() || nonce.len() > ADMIN_SUBMISSION_NONCE_MAX_LENGTH {
            return false;
        }
        let key: String = format!(
            "{ADMIN_SUBMISSION_NONCE_PREFIX}{}:{nonce}",
            session.session_id
        );
        let Ok(count) = self.backend.incr(&key).await else {
            return false;
        };
        let _ = self.backend.expire(&key, self.ttl_seconds).await;
        count == 1
    }

    pub(crate) async fn is_revoked(&self, session: &AdminSession) -> bool {
        if session.session_id.is_empty() {
            return false;
        }
        let key: String = format!("{ADMIN_SESSION_REVOKED_PREFIX}{}", session.session_id);
        matches!(self.backend.get(&key).await, Ok(Some(_)))
    }
}
