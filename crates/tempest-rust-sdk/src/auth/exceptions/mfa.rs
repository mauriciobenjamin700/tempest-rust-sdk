//! The MFA refusals: the port of `MFAAlreadyEnrolledException`,
//! `MFANotEnrolledException` and `MfaThrottledException`.

use super::throttled;
use crate::exceptions::{AppError, ConflictException, ValidationException};

/// 409: enrollment was requested for an account whose MFA is active.
///
/// `POST /auth/mfa/enroll` only needs a bearer access token. Enrolling again
/// over an active factor would wipe the recovery codes and reset
/// `totp_enabled_at`, switching MFA off with nothing but that token. A
/// pending enrollment (secret staged, never confirmed) is not active, so
/// enrolling over it is allowed and rotates the staged secret.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    parent = ConflictException,
    code = "MFA_ALREADY_ENROLLED",
    message = "MFA is already active — disable it before enrolling again",
    summary = "Raised when enrollment is requested for an account whose MFA is active."
)]
pub struct MfaAlreadyEnrolledException;

/// 422: a flow that proves the second factor met an account without one.
///
/// [`change_password_with_mfa`](crate::auth::service::UserAuthService::change_password_with_mfa)
/// rotates the password on the strength of a TOTP or recovery code; an
/// account with no active factor is refused rather than downgraded to a
/// password change with no proof. The `AUTH_MFA_ENABLED` kill-switch counts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    parent = ValidationException,
    code = "MFA_NOT_ENROLLED",
    message = "MFA is not active for this account",
    summary = "Raised when a flow that proves the second factor meets an account without one."
)]
pub struct MfaNotEnrolledException;

/// 429: the account is over its second-factor attempt budget.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MfaThrottledException {
    /// Overrides the message. `None` keeps the default.
    pub message: Option<String>,
    /// Seconds until the budget refills: `Retry-After`.
    pub retry_after_seconds: Option<u64>,
}

impl MfaThrottledException {
    /// The stable code.
    pub const CODE: &'static str = "MFA_THROTTLED";
    /// The default message.
    pub const MESSAGE: &'static str = "too many invalid MFA codes, try again later";
}

impl From<MfaThrottledException> for AppError {
    fn from(error: MfaThrottledException) -> Self {
        throttled(
            MfaThrottledException::CODE,
            error
                .message
                .filter(|message| !message.is_empty())
                .unwrap_or_else(|| MfaThrottledException::MESSAGE.to_owned()),
            error.retry_after_seconds,
        )
    }
}
