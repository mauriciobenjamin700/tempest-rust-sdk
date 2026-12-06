//! Refusals of the bundled auth flow that carry their own `code`, and the
//! table of factories [`AuthExceptions`] the service raises through.
//!
//! Port of `tempest_fastapi_sdk.auth.exceptions`; the MFA refusals live in
//! the `mfa` submodule and are re-exported here.

mod mfa;

pub use mfa::{MfaAlreadyEnrolledException, MfaNotEnrolledException, MfaThrottledException};

use crate::exceptions::{
    AppError, ConflictException, Details, ForbiddenException, InvalidTokenException, MessageParams,
    TooManyRequestsException, UnauthorizedException, ValidationException,
};

/// 403: the right password opened a deactivated account.
///
/// Only under `AUTH_REVEAL_INACTIVE_ACCOUNT`: by default a deactivated
/// account answers the same `401` as a wrong password, so the response does
/// not say which e-mails have an account.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    parent = ForbiddenException,
    code = "ACCOUNT_INACTIVE",
    message = "Account is not active",
    summary = "Raised when the right password opens a deactivated account."
)]
pub struct AccountInactiveException;

/// 403: an account the `refuses_email_link` predicate matches tried to
/// spend an e-mailed link.
///
/// The request routes answer such an account like an unknown address; the
/// confirm routes consume the token and then raise this, so a link that
/// leaked anyway authorizes nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    parent = ForbiddenException,
    code = "EMAIL_LINK_FORBIDDEN",
    message = "This account does not accept email links",
    summary = "Raised when a refused account tries to spend an emailed link."
)]
pub struct EmailLinkForbiddenException;

/// Build a `429` with its own code, `Retry-After` and
/// `details.retry_after_seconds`, as a `TooManyRequestsException` subclass.
fn throttled(code: &str, message: String, retry_after_seconds: Option<u64>) -> AppError {
    let mut error: AppError = TooManyRequestsException {
        message: Some(message),
        retry_after_seconds,
        ..TooManyRequestsException::default()
    }
    .into();
    code.clone_into(&mut error.code);
    error
}

/// 429: `POST /auth/login` is over its attempt budget.
///
/// The same code for the per-e-mail and the per-client budget, so the
/// answer never says which ran out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoginThrottledException {
    /// Overrides the message. `None` keeps the default.
    pub message: Option<String>,
    /// Seconds until the budget refills: `Retry-After`.
    pub retry_after_seconds: Option<u64>,
}

impl LoginThrottledException {
    /// The stable code.
    pub const CODE: &'static str = "LOGIN_THROTTLED";
    /// The default message.
    pub const MESSAGE: &'static str = "too many login attempts, try again later";

    /// The throttle factory: `AttemptThrottle` refusals become this class.
    #[must_use]
    pub fn factory(message: Option<String>, retry_after_seconds: u64) -> AppError {
        Self {
            message,
            retry_after_seconds: Some(retry_after_seconds),
        }
        .into()
    }
}

impl From<LoginThrottledException> for AppError {
    fn from(error: LoginThrottledException) -> Self {
        throttled(
            LoginThrottledException::CODE,
            error
                .message
                .filter(|message| !message.is_empty())
                .unwrap_or_else(|| LoginThrottledException::MESSAGE.to_owned()),
            error.retry_after_seconds,
        )
    }
}

/// 429: `POST /auth/signup` is over the per-client budget.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SignupThrottledException {
    /// Overrides the message. `None` keeps the default.
    pub message: Option<String>,
    /// Seconds until the budget refills: `Retry-After`.
    pub retry_after_seconds: Option<u64>,
}

impl SignupThrottledException {
    /// The stable code.
    pub const CODE: &'static str = "SIGNUP_THROTTLED";
    /// The default message.
    pub const MESSAGE: &'static str = "too many signup attempts, try again later";
}

impl From<SignupThrottledException> for AppError {
    fn from(error: SignupThrottledException) -> Self {
        throttled(
            SignupThrottledException::CODE,
            error
                .message
                .filter(|message| !message.is_empty())
                .unwrap_or_else(|| SignupThrottledException::MESSAGE.to_owned()),
            error.retry_after_seconds,
        )
    }
}

/// The keyword arguments every refusal of the service passes: Python's
/// `exception(message=..., details=..., message_key=..., ...)`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AuthExceptionArgs {
    /// Overrides the class message. `None` or empty keeps it.
    pub message: Option<String>,
    /// Structured context, sent as `details`.
    pub details: Details,
    /// The input the refusal blames, sent as `field`.
    pub field: Option<String>,
    /// Catalog key to localize against. `None` keeps the class key.
    pub message_key: Option<String>,
    /// Values interpolated into the localized message.
    pub message_params: MessageParams,
}

impl AuthExceptionArgs {
    /// Arguments carrying only a message.
    #[must_use]
    pub fn message(message: impl Into<String>) -> Self {
        Self {
            message: Some(message.into()),
            ..Self::default()
        }
    }

    /// Apply the arguments to an error built from the class defaults.
    #[must_use]
    pub fn apply(self, mut error: AppError) -> AppError {
        if let Some(message) = self.message.filter(|message| !message.is_empty()) {
            error.message = message;
        }
        if !self.details.is_empty() {
            error.details = self.details;
        }
        if self.field.is_some() {
            error.field = self.field;
        }
        if self.message_key.is_some() {
            error.message_key = self.message_key;
        }
        if !self.message_params.is_empty() {
            error.message_params = self.message_params;
        }
        error
    }
}

/// Builds one refusal from its arguments: the class Python's
/// [`AuthExceptions`] field holds.
pub type AuthExceptionFactory = fn(AuthExceptionArgs) -> AppError;

/// Which error `UserAuthService` raises at each refusal.
///
/// A service adopting the bundled flow keeps the `code` its clients already
/// handle by passing its own factories here. A replacement should keep the
/// default's status (Python enforces it by requiring a subclass): only the
/// `code` is meant to change.
#[derive(Debug, Clone, Copy)]
pub struct AuthExceptions {
    /// Wrong password, unknown e-mail and, unless
    /// `AUTH_REVEAL_INACTIVE_ACCOUNT` is on, a deactivated account.
    pub invalid_credentials: AuthExceptionFactory,
    /// The right password on a deactivated account, under
    /// `AUTH_REVEAL_INACTIVE_ACCOUNT`.
    pub account_inactive: AuthExceptionFactory,
    /// Signup or e-mail change to an address another account holds.
    pub email_taken: AuthExceptionFactory,
    /// An account matched by `refuses_email_link` spends a link.
    pub email_link_forbidden: AuthExceptionFactory,
    /// A password below the policy minimum.
    pub password_too_short: AuthExceptionFactory,
    /// A password above the policy's byte limit.
    pub password_too_long: AuthExceptionFactory,
    /// A password missing a character class under complexity mode.
    pub password_too_weak: AuthExceptionFactory,
    /// A single-use link that is unknown, used, expired or orphaned.
    /// Refresh tokens are not covered.
    pub invalid_token: AuthExceptionFactory,
}

fn unauthorized(args: AuthExceptionArgs) -> AppError {
    args.apply(UnauthorizedException::default().into())
}

fn account_inactive(args: AuthExceptionArgs) -> AppError {
    args.apply(AccountInactiveException.into())
}

fn conflict(args: AuthExceptionArgs) -> AppError {
    args.apply(ConflictException::default().into())
}

fn email_link_forbidden(args: AuthExceptionArgs) -> AppError {
    args.apply(EmailLinkForbiddenException.into())
}

fn validation(args: AuthExceptionArgs) -> AppError {
    args.apply(ValidationException::default().into())
}

fn invalid_token(args: AuthExceptionArgs) -> AppError {
    args.apply(InvalidTokenException.into())
}

impl Default for AuthExceptions {
    /// The SDK's own classes.
    fn default() -> Self {
        Self {
            invalid_credentials: unauthorized,
            account_inactive,
            email_taken: conflict,
            email_link_forbidden,
            password_too_short: validation,
            password_too_long: validation,
            password_too_weak: validation,
            invalid_token,
        }
    }
}

/// An [`InvalidTokenException`] with `message`: the refusals of the
/// refresh-token flow, which [`AuthExceptions`] does not cover.
#[must_use]
pub fn invalid_token_error(message: &str) -> AppError {
    let mut error: AppError = InvalidTokenException.into();
    message.clone_into(&mut error.message);
    error
}
