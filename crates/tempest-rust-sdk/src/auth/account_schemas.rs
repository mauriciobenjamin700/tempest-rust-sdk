//! Request bodies, responses and service results of the password and
//! e-mail flows: the port of the password-reset, password-change,
//! e-mail-change, e-mail-verification and e-mail-recovery schemas of
//! `tempest_fastapi_sdk.auth.schemas`.
//!
//! Re-exported from [`auth::schemas`](super::schemas), next to the signup
//! and login ones.

use chrono::{DateTime, Utc};
use serde::Serialize;
use uuid::Uuid;

use crate::schemas::input::EmailStr;
use crate::schemas::utc_datetime;

/// `POST /auth/password-reset/request`: the address asking for a reset.
///
/// The route answers `202` with the same message whether the address is
/// on file or not.
#[derive(Debug, Clone, PartialEq, Eq, crate::Schema)]
pub struct PasswordResetRequestSchema {
    /// Account e-mail.
    pub email: EmailStr,
}

/// Answer of `POST /auth/password-reset/request`, the same for every
/// address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PasswordResetResponseSchema {
    /// The fixed, non-committal message.
    pub message: String,
    /// The reset link, only when surfaced instead of mailed.
    pub reset_url: Option<String>,
}

/// `POST /auth/password-reset/confirm`: the token of the reset link and
/// the replacement password.
///
/// The password only needs to be non-empty here; the configured policy is
/// checked by the service.
#[derive(Debug, Clone, PartialEq, Eq, crate::Schema)]
pub struct PasswordResetConfirmSchema {
    /// The plaintext token of the link.
    #[schema(min_length = 16)]
    pub token: String,
    /// Plaintext replacement password.
    #[schema(min_length = 1)]
    pub new_password: String,
}

/// `POST /auth/password-change`: an authenticated user rotating their own
/// password.
#[derive(Debug, Clone, PartialEq, Eq, crate::Schema)]
pub struct PasswordChangeSchema {
    /// The current password, re-entered for confirmation.
    #[schema(min_length = 1)]
    pub current_password: String,
    /// Plaintext replacement password.
    #[schema(min_length = 1)]
    pub new_password: String,
    /// A TOTP or recovery code, read only for an account with MFA.
    #[schema(min_length = 1)]
    pub code: Option<String>,
}

/// `POST /auth/email-change/request`: an authenticated user staging a move
/// to `new_email`.
#[derive(Debug, Clone, PartialEq, Eq, crate::Schema)]
pub struct EmailChangeRequestSchema {
    /// The address to move to.
    pub new_email: EmailStr,
    /// The current password, re-entered for confirmation.
    #[schema(min_length = 1)]
    pub current_password: String,
}

/// `POST /auth/email-change/confirm` and `POST /auth/email-verify/confirm`:
/// the token of the link.
#[derive(Debug, Clone, PartialEq, Eq, crate::Schema)]
pub struct EmailChangeConfirmSchema {
    /// The plaintext token of the link.
    #[schema(min_length = 16)]
    pub token: String,
}

/// `POST /auth/email-recovery/request`: move an account whose mailbox is
/// lost, on proof of the password (and the second factor, when enrolled).
#[derive(Debug, Clone, PartialEq, Eq, crate::Schema)]
pub struct EmailRecoveryRequestSchema {
    /// The account's current (old) address.
    pub email: EmailStr,
    /// The address to recover the account to.
    pub new_email: EmailStr,
    /// The account password.
    #[schema(min_length = 1)]
    pub current_password: String,
    /// A TOTP or recovery code, required when the account has MFA.
    pub mfa_code: Option<String>,
}

/// Answer of the e-mail change, verification and recovery routes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EmailChangeResponseSchema {
    /// The fixed message of the route.
    pub message: String,
    /// The link, only when surfaced instead of mailed.
    pub confirm_url: Option<String>,
}

/// A password-reset token issued by `request_password_reset`, returned
/// only when the link is surfaced instead of mailed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PasswordResetToken {
    /// The account the token resets.
    pub user_id: Uuid,
    /// The plaintext token.
    pub token: String,
    /// The reset URL with the token substituted.
    pub url: String,
    /// When the token stops working.
    #[serde(with = "utc_datetime")]
    pub expires_at: DateTime<Utc>,
}

/// An e-mail-change token issued by `request_email_change` or
/// `request_email_recovery`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EmailChangeToken {
    /// The account the token moves.
    pub user_id: Uuid,
    /// The pending address the token confirms.
    pub new_email: String,
    /// The plaintext token.
    pub token: String,
    /// The confirmation URL with the token substituted.
    pub url: String,
    /// When the token stops working.
    #[serde(with = "utc_datetime")]
    pub expires_at: DateTime<Utc>,
}

/// An e-mail-verification token issued by `request_email_verification`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EmailVerificationToken {
    /// The account the token verifies.
    pub user_id: Uuid,
    /// The plaintext token.
    pub token: String,
    /// The verification URL with the token substituted.
    pub url: String,
    /// When the token stops working.
    #[serde(with = "utc_datetime")]
    pub expires_at: DateTime<Utc>,
}
