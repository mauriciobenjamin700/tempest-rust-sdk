//! Bodies of the passkey routes: the port of `WebAuthnOptionsSchema`,
//! `WebAuthnRegisterBeginSchema`, `WebAuthnRegisterCompleteSchema`,
//! `WebAuthnAuthenticateBeginSchema`, `WebAuthnAuthenticateCompleteSchema`,
//! `WebAuthnCredentialSchema` and `WebAuthnDeleteSchema`.

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::auth::webauthn::websafe_encode;
use crate::db::user_webauthn_credential_model::Model as CredentialModel;
use crate::schemas::utc_datetime;

/// Answer of both `/auth/webauthn/*/begin` routes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WebAuthnOptionsSchema {
    /// Names the server-side ceremony; echo it on the `/complete` call.
    /// Single use, short lived (`AUTH_WEBAUTHN_CHALLENGE_TTL_SECONDS`).
    pub challenge_id: String,
    /// `{"publicKey": ...}`, for `navigator.credentials.create()` or
    /// `.get()`, passed through as the browser expects it.
    pub options: Value,
}

/// `POST /auth/webauthn/register/begin`: fresh proof of the account's
/// factors, because a passkey signs in without either.
#[derive(Debug, Clone, PartialEq, Eq, crate::Schema)]
pub struct WebAuthnRegisterBeginSchema {
    /// The account's password, re-verified.
    #[schema(min_length = 1)]
    pub current_password: String,
    /// A TOTP or recovery code; required when MFA is enrolled.
    #[schema(min_length = 6, max_length = 16)]
    pub code: Option<String>,
}

/// `POST /auth/webauthn/register/complete`.
#[derive(Debug, Clone, PartialEq, Eq, crate::Schema)]
pub struct WebAuthnRegisterCompleteSchema {
    /// The handle the begin call returned.
    #[schema(min_length = 1)]
    pub challenge_id: String,
    /// What `navigator.credentials.create()` returned, as
    /// `PublicKeyCredential.toJSON()` serializes it.
    pub credential: Map<String, Value>,
    /// A label to tell several passkeys apart.
    #[schema(max_length = 120)]
    pub name: Option<String>,
}

/// `POST /auth/webauthn/authenticate/begin`.
#[derive(Debug, Clone, PartialEq, Eq, crate::Schema)]
pub struct WebAuthnAuthenticateBeginSchema {
    /// Narrows the ceremony to one account's keys; omit it for the
    /// usernameless flow. An unknown address gets an empty list.
    pub email: Option<String>,
}

/// `POST /auth/webauthn/authenticate/complete`.
#[derive(Debug, Clone, PartialEq, Eq, crate::Schema)]
pub struct WebAuthnAuthenticateCompleteSchema {
    /// The handle the begin call returned.
    #[schema(min_length = 1)]
    pub challenge_id: String,
    /// What `navigator.credentials.get()` returned, as
    /// `PublicKeyCredential.toJSON()` serializes it.
    pub credential: Map<String, Value>,
}

/// One registered authenticator, as `GET /auth/webauthn/credentials`
/// lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WebAuthnCredentialSchema {
    /// Base64url credential id, without padding: what the delete route
    /// takes.
    pub credential_id: String,
    /// The label given at registration.
    pub name: Option<String>,
    /// Comma-separated transport hints.
    pub transports: Option<String>,
    /// The authenticator model, hex. Informational only.
    pub aaguid: Option<String>,
    /// Whether the authenticator reported the credential as synced.
    pub backed_up: bool,
    /// When it was registered.
    #[serde(with = "utc_datetime")]
    pub created_at: DateTime<Utc>,
    /// The last successful assertion.
    #[serde(with = "utc_datetime::option")]
    pub last_used_at: Option<DateTime<Utc>>,
}

impl From<CredentialModel> for WebAuthnCredentialSchema {
    fn from(record: CredentialModel) -> Self {
        Self {
            credential_id: websafe_encode(&record.credential_id),
            name: record.name,
            transports: record.transports,
            aaguid: record.aaguid,
            backed_up: record.backed_up,
            created_at: record.created_at,
            last_used_at: record.last_used_at,
        }
    }
}

/// `POST /auth/webauthn/credentials/delete`.
#[derive(Debug, Clone, PartialEq, Eq, crate::Schema)]
pub struct WebAuthnDeleteSchema {
    /// The credential id, base64url, with or without padding.
    #[schema(min_length = 1)]
    pub credential_id: String,
}
