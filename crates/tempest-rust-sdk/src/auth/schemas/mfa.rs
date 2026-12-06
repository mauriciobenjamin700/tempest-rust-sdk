//! Request bodies and the enrollment answer of the MFA routes: the port of
//! `MFAEnrollResponseSchema`, `MFAConfirmSchema`, `MFADisableSchema` and
//! `MFAVerifySchema`.

use serde::Serialize;

/// Answer of `POST /auth/mfa/enroll`, shown **once**.
///
/// Calling enroll again rotates the secret and invalidates every recovery
/// code issued before.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MfaEnrollResponseSchema {
    /// Base32 TOTP secret, for a user who types it into a password manager.
    pub secret: String,
    /// The `otpauth://` URI to render as a QR code. It **is** the secret.
    pub provisioning_uri: String,
    /// The URI drawn as a QR code. Always `None` here: the client draws it
    /// (D21); Python fills it when `segno` is installed.
    pub provisioning_qr: Option<String>,
    /// The single-use recovery codes, in plaintext this once.
    pub recovery_codes: Vec<String>,
}

/// `POST /auth/mfa/confirm`: the code that proves the QR was read.
#[derive(Debug, Clone, PartialEq, Eq, crate::Schema)]
pub struct MfaConfirmSchema {
    /// The six-digit code of the authenticator app.
    #[schema(min_length = 6, max_length = 8)]
    pub code: String,
}

/// `POST /auth/mfa/disable`: the password and an active code.
#[derive(Debug, Clone, PartialEq, Eq, crate::Schema)]
pub struct MfaDisableSchema {
    /// The account password, verified again.
    #[schema(min_length = 1)]
    pub password: String,
    /// A TOTP code or one of the recovery codes.
    #[schema(min_length = 6, max_length = 16)]
    pub code: String,
}

/// `POST /auth/mfa/verify`: step two of the login.
#[derive(Debug, Clone, PartialEq, Eq, crate::Schema)]
pub struct MfaVerifySchema {
    /// The short-lived token `POST /auth/login` answered with.
    #[schema(min_length = 1)]
    pub mfa_token: String,
    /// A TOTP code or one of the recovery codes.
    #[schema(min_length = 6, max_length = 16)]
    pub code: String,
}
