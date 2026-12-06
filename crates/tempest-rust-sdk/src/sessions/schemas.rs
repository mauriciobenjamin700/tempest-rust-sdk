//! The session row and the bodies of the session router: Python's
//! `tempest_fastapi_sdk.sessions.schemas`.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::schemas::Loc;
use crate::schemas::input::{FromInput, InputErrors, Schema, field_loc, min_length, not_an_object};

/// A live server-side session: Python's `Session`.
///
/// Stored in a [`SessionStore`](super::SessionStore) under the SHA-256 hash
/// of the session id; the plaintext lives only in the cookie. Serializes as
/// Pydantic dumps it (`2026-01-02T03:04:05Z`, fields in declaration order),
/// which is also the JSON value the Redis store writes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    /// SHA-256 hex digest of the cookie value, never the plaintext.
    pub session_id: String,
    /// Owner of the session.
    pub user_id: Uuid,
    /// When the session was issued.
    #[serde(with = "crate::schemas::utc_datetime")]
    pub created_at: DateTime<Utc>,
    /// After this instant the session is refused. Moved forward on every
    /// request under `SESSION_SLIDING`.
    #[serde(with = "crate::schemas::utc_datetime")]
    pub expires_at: DateTime<Utc>,
    /// The last request that resolved the session.
    #[serde(with = "crate::schemas::utc_datetime")]
    pub last_seen_at: DateTime<Utc>,
    /// Client IP at creation.
    #[serde(default)]
    pub ip: Option<String>,
    /// `User-Agent` at creation.
    #[serde(default)]
    pub user_agent: Option<String>,
    /// Free-form application data; the SDK never reads it.
    #[serde(default)]
    pub data: Map<String, Value>,
    /// RFC 8176 methods the session was opened with (`pwd`, `email`,
    /// `otp`). Empty when the opener did not record them.
    #[serde(default)]
    pub amr: Vec<String>,
}

/// Body of `POST /auth/session/login`: Python's `SessionLoginSchema`.
///
/// `email` passes the first checks of Pydantic's `EmailStr` (an `@`,
/// something on each side of it, a period after it), with the same error
/// item; the rest of `email-validator` is not ported (see the page's
/// "Different from Python" section). `password` needs one character.
///
/// ```
/// use serde_json::json;
/// use tempest_rust_sdk::schemas::input::Schema;
/// use tempest_rust_sdk::sessions::SessionLoginSchema;
///
/// let body = SessionLoginSchema::model_validate(&json!({
///     "email": "ana@example.com",
///     "password": "correct horse",
/// }))
/// .unwrap();
/// assert_eq!(body.email, "ana@example.com");
/// assert!(SessionLoginSchema::model_validate(&json!({"email": "ana", "password": "x"})).is_err());
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionLoginSchema {
    /// Account e-mail; the service strips and lower-cases it.
    pub email: String,
    /// Plaintext password.
    pub password: String,
}

/// Why an e-mail fails the ported subset of `email-validator`, or `None`.
fn email_problem(email: &str) -> Option<&'static str> {
    let Some((local, domain)) = email.rsplit_once('@') else {
        return Some("An email address must have an @-sign.");
    };
    if local.is_empty() {
        return Some("There must be something before the @-sign.");
    }
    if domain.is_empty() {
        return Some("There must be something after the @-sign.");
    }
    if !domain.contains('.') {
        return Some("The part after the @-sign is not valid. It should have a period.");
    }
    None
}

fn parse_email(raw: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<String> {
    let email: String = String::from_input(raw, loc, errors)?;
    if let Some(reason) = email_problem(&email) {
        errors.push(
            loc,
            "value_error",
            format!("value is not a valid email address: {reason}"),
            raw,
            Some(Map::from_iter([("reason".to_owned(), Value::from(reason))])),
        );
        return None;
    }
    Some(email)
}

fn parse_password(raw: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<String> {
    let password: String = String::from_input(raw, loc, errors)?;
    min_length(&password, 1, loc, raw, errors).then_some(password)
}

impl Schema for SessionLoginSchema {
    const FIELDS: &'static [(&'static str, bool)] = &[("email", false), ("password", false)];

    fn from_object(
        object: &Map<String, Value>,
        loc: &[Loc],
        errors: &mut InputErrors,
        missing_input: &Value,
    ) -> Option<Self> {
        let email_loc: Vec<Loc> = field_loc(loc, "email");
        let email: Option<String> = if let Some(raw) = object.get("email") {
            parse_email(raw, &email_loc, errors)
        } else {
            errors.missing(&email_loc, missing_input);
            None
        };
        let password_loc: Vec<Loc> = field_loc(loc, "password");
        let password: Option<String> = if let Some(raw) = object.get("password") {
            parse_password(raw, &password_loc, errors)
        } else {
            errors.missing(&password_loc, missing_input);
            None
        };
        Some(Self {
            email: email?,
            password: password?,
        })
    }
}

impl FromInput for SessionLoginSchema {
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        match input {
            Value::Object(object) => Self::from_object(object, loc, errors, input),
            other => {
                not_an_object(loc, other, errors);
                None
            }
        }
    }
}

/// Body of `POST /auth/session/login`: Python's `SessionResponseSchema`.
/// The session id travels only in `Set-Cookie`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionResponseSchema {
    /// The authenticated user.
    pub user_id: Uuid,
    /// When the cookie stops being accepted.
    #[serde(with = "crate::schemas::utc_datetime")]
    pub expires_at: DateTime<Utc>,
}

/// One entry of `GET /auth/session/list`: Python's `SessionSummarySchema`.
///
/// Leaves `session_id` out; `id` is its first 32 hex characters, the handle
/// of `DELETE /auth/session/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummarySchema {
    /// Public id: the first 32 characters of the hashed session id.
    pub id: String,
    /// When the session was issued.
    #[serde(with = "crate::schemas::utc_datetime")]
    pub created_at: DateTime<Utc>,
    /// When the session expires.
    #[serde(with = "crate::schemas::utc_datetime")]
    pub expires_at: DateTime<Utc>,
    /// The last request that resolved it.
    #[serde(with = "crate::schemas::utc_datetime")]
    pub last_seen_at: DateTime<Utc>,
    /// Client IP at creation.
    pub ip: Option<String>,
    /// `User-Agent` at creation.
    pub user_agent: Option<String>,
    /// Whether this is the session of the request that listed it.
    pub is_current: bool,
}

#[cfg(test)]
mod tests {
    use super::email_problem;

    #[test]
    fn the_ported_email_checks_answer_in_order() {
        assert_eq!(
            email_problem("ana"),
            Some("An email address must have an @-sign.")
        );
        assert_eq!(
            email_problem("@x.com"),
            Some("There must be something before the @-sign.")
        );
        assert_eq!(
            email_problem("ana@"),
            Some("There must be something after the @-sign.")
        );
        assert_eq!(
            email_problem("ana@localhost"),
            Some("The part after the @-sign is not valid. It should have a period.")
        );
        assert_eq!(email_problem("ana@example.com"), None);
    }
}
