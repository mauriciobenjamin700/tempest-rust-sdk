//! Request bodies, responses and service results of the account flow: the
//! port of the signup, activation, login, refresh and logout schemas of
//! `tempest_fastapi_sdk.auth.schemas`, plus the password and e-mail ones
//! re-exported from their own module.
//!
//! Requests derive [`Schema`](macro@crate::Schema), so a bad body answers
//! the Pydantic `422`; responses serialize in the Python field order, with
//! `null` for an absent value as FastAPI's `response_model` writes it. The
//! MFA, social-login and passkey schemas live in the `mfa`, `oauth` and
//! `webauthn` submodules and are re-exported here.

mod mfa;
#[cfg(feature = "http")]
mod oauth;
#[cfg(feature = "webauthn")]
mod webauthn;

pub use mfa::{MfaConfirmSchema, MfaDisableSchema, MfaEnrollResponseSchema, MfaVerifySchema};
#[cfg(feature = "http")]
pub use oauth::{OAuthAccountSchema, OAuthTokenLoginSchema, OAuthUnlinkSchema};
#[cfg(feature = "webauthn")]
pub use webauthn::{
    WebAuthnAuthenticateBeginSchema, WebAuthnAuthenticateCompleteSchema, WebAuthnCredentialSchema,
    WebAuthnDeleteSchema, WebAuthnOptionsSchema, WebAuthnRegisterBeginSchema,
    WebAuthnRegisterCompleteSchema,
};

use std::any::Any;

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::schemas::input::EmailStr;
use crate::schemas::utc_datetime;

pub use super::account_schemas::{
    EmailChangeConfirmSchema, EmailChangeRequestSchema, EmailChangeResponseSchema,
    EmailChangeToken, EmailRecoveryRequestSchema, EmailVerificationToken, PasswordChangeSchema,
    PasswordResetConfirmSchema, PasswordResetRequestSchema, PasswordResetResponseSchema,
    PasswordResetToken,
};

/// What `POST /auth/signup` reads off any signup body.
///
/// [`SignupSchema`] implements it; a product schema with more fields
/// implements it too and returns the extra values in
/// [`fields`](Self::fields), Python's `model_dump(exclude=SignupSchema
/// fields)`. The router forwards the ones that are columns of the user
/// table to `signup(fields=...)`.
pub trait SignupPayload: Send + Sync + 'static {
    /// The validated e-mail.
    fn email(&self) -> &str;
    /// The plaintext password.
    fn password(&self) -> &str;
    /// The display name, if any.
    fn name(&self) -> Option<&str>;
    /// The fields beyond `email`, `password` and `name`, by name.
    fn fields(&self) -> Map<String, Value> {
        Map::new()
    }
    /// The concrete schema, for an `on_signup` hook that reads its own
    /// fields.
    fn as_any(&self) -> &dyn Any;
}

/// `POST /auth/signup`: e-mail, password and an optional display name.
///
/// The password only needs to be non-empty here; the configured policy is
/// checked by the service.
#[derive(Debug, Clone, PartialEq, Eq, crate::Schema)]
pub struct SignupSchema {
    /// Account e-mail.
    pub email: EmailStr,
    /// Plaintext password.
    #[schema(min_length = 1)]
    pub password: String,
    /// Optional display name.
    #[schema(max_length = 120)]
    pub name: Option<String>,
}

impl SignupPayload for SignupSchema {
    fn email(&self) -> &str {
        self.email.as_str()
    }

    fn password(&self) -> &str {
        &self.password
    }

    fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Answer of `POST /auth/signup`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SignupResponseSchema {
    /// The created account.
    pub user_id: Uuid,
    /// Whether the account still has to be activated.
    pub activation_required: bool,
    /// The activation link, when it is surfaced instead of mailed.
    pub activation_url: Option<String>,
    /// Access token, when the account was born active.
    pub access_token: Option<String>,
    /// Refresh token, when the account was born active.
    pub refresh_token: Option<String>,
}

/// `POST /auth/activation/request`: the address of a pending account.
#[derive(Debug, Clone, PartialEq, Eq, crate::Schema)]
pub struct ActivationRequestSchema {
    /// Account e-mail.
    pub email: EmailStr,
}

/// Answer of `POST /auth/activation/request`, the same for every address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ActivationResendResponseSchema {
    /// The fixed, non-committal message.
    pub message: String,
    /// The link, only when surfaced instead of mailed.
    pub activation_url: Option<String>,
}

/// Answer of `POST /auth/activate/{token}`: the pair, or the MFA challenge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ActivationResponseSchema {
    /// The activated account.
    pub user_id: Uuid,
    /// Access token, unless a second factor is pending.
    pub access_token: Option<String>,
    /// Refresh token, unless a second factor is pending.
    pub refresh_token: Option<String>,
    /// Whether `POST /auth/mfa/verify` must follow.
    pub mfa_required: bool,
    /// The challenge token for the second factor.
    pub mfa_token: Option<String>,
}

/// `POST /auth/login`: e-mail and password.
#[derive(Debug, Clone, PartialEq, Eq, crate::Schema)]
pub struct LoginSchema {
    /// Login e-mail.
    pub email: EmailStr,
    /// Plaintext password.
    pub password: String,
}

/// Answer of the login-equivalent routes: login, refresh, the cookie
/// routes (which leave the tokens out of the body).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LoginResponseSchema {
    /// The authenticated account.
    pub user_id: Uuid,
    /// Access token, in bearer delivery.
    pub access_token: Option<String>,
    /// Refresh token, in bearer delivery.
    pub refresh_token: Option<String>,
    /// Whether `POST /auth/mfa/verify` must follow.
    pub mfa_required: bool,
    /// The challenge token for the second factor.
    pub mfa_token: Option<String>,
}

impl LoginResponseSchema {
    /// The body that carries only the user: the cookie routes.
    #[must_use]
    pub fn user_only(user_id: Uuid) -> Self {
        Self {
            user_id,
            access_token: None,
            refresh_token: None,
            mfa_required: false,
            mfa_token: None,
        }
    }

    /// The body with a fresh pair.
    #[must_use]
    pub fn pair(user_id: Uuid, access_token: String, refresh_token: String) -> Self {
        Self {
            user_id,
            access_token: Some(access_token),
            refresh_token: Some(refresh_token),
            mfa_required: false,
            mfa_token: None,
        }
    }

    /// The MFA challenge of step one.
    #[must_use]
    pub fn challenge(user_id: Uuid, mfa_token: String) -> Self {
        Self {
            user_id,
            access_token: None,
            refresh_token: None,
            mfa_required: true,
            mfa_token: Some(mfa_token),
        }
    }
}

/// `POST /auth/refresh`: the refresh token to exchange.
#[derive(Debug, Clone, PartialEq, Eq, crate::Schema)]
pub struct RefreshSchema {
    /// The long-lived refresh token.
    pub refresh_token: String,
}

/// `POST /auth/logout`: the refresh token to revoke.
#[derive(Debug, Clone, PartialEq, Eq, crate::Schema)]
pub struct LogoutSchema {
    /// The refresh token whose family is revoked.
    pub refresh_token: String,
    /// Revoke every session of the user instead.
    #[schema(default)]
    pub all_sessions: bool,
}

/// The account behind the bearer token, as `GET /auth/me` returns it: the
/// columns `BaseUserModel` guarantees, `hashed_password` left out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuthUserSchema {
    /// The account id.
    pub id: Uuid,
    /// Whether the account is active.
    pub is_active: bool,
    /// When the account was created.
    #[serde(with = "utc_datetime")]
    pub created_at: DateTime<Utc>,
    /// When the account last changed.
    #[serde(with = "utc_datetime")]
    pub updated_at: DateTime<Utc>,
    /// Login identifier.
    pub email: String,
    /// Whether the account reaches the admin site.
    pub is_admin: bool,
    /// The most recent successful login.
    #[serde(with = "utc_datetime::option")]
    pub last_login_at: Option<DateTime<Utc>>,
    /// When ownership of the current e-mail was proven.
    #[serde(with = "utc_datetime::option")]
    pub email_verified_at: Option<DateTime<Utc>>,
}

/// An activation token issued by `signup` or `request_activation`.
///
/// The plaintext is here exactly once; only its digest is stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ActivationToken {
    /// The account the token activates.
    pub user_id: Uuid,
    /// The plaintext token.
    pub token: String,
    /// The activation URL with the token substituted.
    pub url: String,
    /// When the token stops working.
    #[serde(with = "utc_datetime")]
    pub expires_at: DateTime<Utc>,
}

/// A signup whose activation link was withheld: `refuses_email_link`
/// matched the new account, so no token was stored and no mail sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ActivationWithheld {
    /// The account that stays inactive.
    pub user_id: Uuid,
}

/// How a new account gets active: the second slot of Python's
/// `signup` tuple.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignupActivation {
    /// Born active (`AUTH_AUTO_ACTIVATE`): Python's `None`.
    Active,
    /// An activation token was issued.
    Token(ActivationToken),
    /// The link was withheld.
    Withheld(ActivationWithheld),
}
