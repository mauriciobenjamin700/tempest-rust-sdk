//! `UserAuthService`: signup, activation, login and the session tokens.
//!
//! Port of the account half of `tempest_fastapi_sdk.auth.service`. The
//! service is generic over the user entity (any `#[model(..., user)]`), and
//! stores single-use links and opaque refresh tokens in the SDK's
//! [`user_token_model`](crate::db::user_token_model) and
//! [`user_refresh_token_model`](crate::db::user_refresh_token_model)
//! tables.
//!
//! Every flow method takes an [`AuthSession`], the request's unit of work:
//! the caller commits, as Python's `AsyncSession`. Methods are grouped by
//! theme in the submodules (password reset and change, e-mail change,
//! verification and recovery, the second factor in `mfa`); a later flow
//! adds an `impl` block in a module of its own, over the same
//! primitives ([`UserAuthService::issue_token`],
//! [`UserAuthService::consume_token`], [`UserAuthService::send_email`],
//! [`UserAuthService::revoke_user_sessions`]).

mod email_account;
mod integrity;
mod mail;
mod mfa;
#[cfg(feature = "http")]
mod oauth;
mod password;
mod record;
mod recovery;
mod session;
mod signup;
mod single_use;
mod tokens;
mod users;

use std::fmt;
use std::marker::PhantomData;
use std::sync::{Arc, PoisonError, RwLock};

use chrono::{DateTime, Utc};
use sea_orm::DatabaseConnection;
use serde_json::Value;
use uuid::Uuid;

use super::exceptions::AuthExceptions;
use super::jwt::{JwtUtils, UnsupportedAlgorithmError};
use super::opaque_token::generate_opaque_token;
use super::password::PasswordUtils;
use crate::core::BoxFuture;
use crate::db::{BaseUserModel, utc_now};

/// A user entity the service can run over: any `#[model(..., user)]`.
///
/// Implemented for every [`BaseUserModel`] whose rows can cross threads.
pub trait AuthUserModel: BaseUserModel<Model: Sync, ActiveModel: Send> + Send + Sync {}

impl<T> AuthUserModel for T where T: BaseUserModel<Model: Sync, ActiveModel: Send> + Send + Sync {}
use crate::exceptions::AppError;
use crate::settings::{AuthSettings, JwtSettings};

pub use mail::{BackgroundEmails, email_domain};
pub use mfa::{
    ChangePasswordWithMfaOptions, MFA_PENDING_PURPOSE, MfaConfirmOptions, MfaResetOptions,
    MfaSecondFactor, MfaVerifyOptions, RECOVERY_CODE_BYTES, ReauthenticateOptions,
};
#[cfg(feature = "http")]
pub use oauth::OAuthLoginOptions;
pub use record::{user_email, user_id, user_is_active, user_is_admin, user_text_column};
pub use recovery::{EmailRecoveryOptions, SecondFactor};
pub use session::AuthSession;
pub use signup::SIGNUP_PROTECTED_FIELDS;
pub use single_use::{IssuedToken, OPAQUE_TOKEN_BYTES};
pub use tokens::revoke_user_refresh_tokens;
pub use users::CurrentUserOptions;

/// The service clock: Python's `utcnow`, injectable so a test pins time.
pub type AuthClock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

/// Draws the id of each new row and refresh family: Python's `uuid4`.
pub type UuidFactory = Arc<dyn Fn() -> Uuid + Send + Sync>;

/// Mints `(plaintext, digest)` of `nbytes` random bytes: Python's
/// `generate_opaque_token`.
pub type OpaqueTokenFactory = Arc<dyn Fn(usize) -> (String, String) + Send + Sync>;

/// Draws the base32 secret of each MFA enrollment: `pyotp.random_base32`.
#[cfg(feature = "mfa")]
pub type TotpSecretFactory = Arc<dyn Fn() -> String + Send + Sync>;

/// Ends every session of a user kept outside the refresh table and returns
/// how many it ended: Python's `Callable[[UUID], Awaitable[int]]`.
pub type SessionRevoker =
    Arc<dyn Fn(Uuid) -> BoxFuture<'static, Result<u64, AppError>> + Send + Sync>;

/// Decides, per account, whether the e-mailed link flows are closed to it:
/// Python's `refuses_email_link`. `true` means refused.
pub type EmailLinkPredicate<M> = Arc<dyn Fn(&M) -> bool + Send + Sync>;

/// What the service needs from a mailer: Python's `EmailUtils` as the
/// service uses it.
///
/// `EmailUtils` implements it with the `email` feature. A test double
/// records the sends and renders with
/// [`EmailTemplates`](crate::email::EmailTemplates).
pub trait AuthMailer: Send + Sync {
    /// `false` for a mailer built with `EMAIL_ENABLED=false`: every flow
    /// that would mail a link answers `503 INTEGRATION_DISABLED`.
    fn enabled(&self) -> bool {
        true
    }

    /// Send one message with a plain-text body and an HTML alternative.
    ///
    /// # Errors
    ///
    /// The `503 EMAIL_UNAVAILABLE` of a refused send.
    fn send<'a>(
        &'a self,
        to: &'a str,
        subject: &'a str,
        body: &'a str,
        html: &'a str,
    ) -> BoxFuture<'a, Result<(), AppError>>;

    /// Render a template (`activation.html`) in `locale`, with `context`.
    ///
    /// # Errors
    ///
    /// A `500` when the template is missing or fails.
    fn render_template(
        &self,
        template_name: &str,
        context: &Value,
        locale: Option<&str>,
    ) -> Result<String, AppError>;
}

#[cfg(feature = "email")]
impl AuthMailer for crate::email::EmailUtils {
    fn enabled(&self) -> bool {
        Self::enabled(self)
    }

    fn send<'a>(
        &'a self,
        to: &'a str,
        subject: &'a str,
        body: &'a str,
        html: &'a str,
    ) -> BoxFuture<'a, Result<(), AppError>> {
        Box::pin(async move {
            Self::send(
                self,
                [to],
                subject,
                body,
                crate::email::SendOptions {
                    html: Some(html.to_owned()),
                    ..crate::email::SendOptions::default()
                },
            )
            .await
        })
    }

    fn render_template(
        &self,
        template_name: &str,
        context: &Value,
        locale: Option<&str>,
    ) -> Result<String, AppError> {
        Self::render_template(self, template_name, context, locale).map_err(|error| {
            tracing::error!(error = %error, template = template_name, "e-mail template failed");
            AppError::default()
        })
    }
}

/// The optional keyword arguments of [`UserAuthService::new`].
pub struct UserAuthServiceOptions<M> {
    /// The mailer. `None` returns links in the response instead, except
    /// outside `development`/`test`, where every flow carrying a link
    /// answers `503 INTEGRATION_DISABLED`.
    pub email: Option<Arc<dyn AuthMailer>>,
    /// The password hasher. Default: cost 12.
    pub passwords: PasswordUtils,
    /// Signs and verifies the JWTs. Default: built from `JwtSettings`.
    pub jwt: Option<Arc<JwtUtils>>,
    /// The pool [`UserAuthService::load_user`] opens its reads on.
    pub db: Option<DatabaseConnection>,
    /// Opt-in DB-backed refresh tokens (Python's `refresh_token_model`):
    /// opaque, single use, rotated by family, revocable. `false` keeps the
    /// stateless refresh JWT.
    pub refresh_tokens: bool,
    /// The error raised at each refusal.
    pub exceptions: AuthExceptions,
    /// Accounts whose e-mailed links are refused.
    pub refuses_email_link: Option<EmailLinkPredicate<M>>,
    /// The `ENV` the production link guard reads. `None` reads the `ENV`
    /// environment variable; neither set counts as production.
    pub environment: Option<String>,
    /// The clock. Default: [`utc_now`].
    pub clock: AuthClock,
    /// Id of new rows and refresh families. Default: `Uuid::new_v4`.
    pub uuid_factory: UuidFactory,
    /// Plaintext and digest of new tokens and recovery codes. Default:
    /// [`generate_opaque_token`].
    pub token_factory: OpaqueTokenFactory,
    /// The secret of each MFA enrollment. Default:
    /// [`TotpHelper::generate_secret`](crate::auth::TotpHelper::generate_secret).
    #[cfg(feature = "mfa")]
    pub totp_secret_factory: TotpSecretFactory,
    /// Opt-in social login (Python's `oauth_account_model`): link
    /// identities in [`user_oauth_account_model`](crate::db::user_oauth_account_model).
    /// Required by the `/auth/oauth/*` routes.
    #[cfg(feature = "http")]
    pub oauth_accounts: bool,
    /// Passkeys live in
    /// [`user_webauthn_credential_model`](crate::db::user_webauthn_credential_model)
    /// (Python's `webauthn_credential_model`), so
    /// [`UserAuthService::revoke_user_passkeys`] deletes them. Building a
    /// [`WebAuthnService`](crate::auth::webauthn::WebAuthnService) over the
    /// service turns it on.
    #[cfg(feature = "webauthn")]
    pub webauthn_credentials: bool,
}

impl<M> Default for UserAuthServiceOptions<M> {
    fn default() -> Self {
        Self {
            email: None,
            passwords: PasswordUtils::default(),
            jwt: None,
            db: None,
            refresh_tokens: false,
            exceptions: AuthExceptions::default(),
            refuses_email_link: None,
            environment: None,
            clock: Arc::new(utc_now),
            uuid_factory: Arc::new(Uuid::new_v4),
            token_factory: Arc::new(generate_opaque_token),
            #[cfg(feature = "mfa")]
            totp_secret_factory: Arc::new(|| crate::auth::TotpHelper::new("").generate_secret()),
            #[cfg(feature = "http")]
            oauth_accounts: false,
            #[cfg(feature = "webauthn")]
            webauthn_credentials: false,
        }
    }
}

impl<M> fmt::Debug for UserAuthServiceOptions<M> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("UserAuthServiceOptions")
            .field("email", &self.email.is_some())
            .field("refresh_tokens", &self.refresh_tokens)
            .field("environment", &self.environment)
            .finish_non_exhaustive()
    }
}

struct Inner<U: AuthUserModel> {
    auth_settings: AuthSettings,
    jwt_settings: JwtSettings,
    email: Option<Arc<dyn AuthMailer>>,
    passwords: PasswordUtils,
    jwt: Arc<JwtUtils>,
    db: Option<DatabaseConnection>,
    refresh_tokens: bool,
    exceptions: AuthExceptions,
    refuses_email_link: Option<EmailLinkPredicate<U::Model>>,
    environment: Option<String>,
    clock: AuthClock,
    uuid_factory: UuidFactory,
    token_factory: OpaqueTokenFactory,
    #[cfg(feature = "mfa")]
    totp_secret_factory: TotpSecretFactory,
    #[cfg(feature = "http")]
    oauth_accounts: bool,
    #[cfg(feature = "webauthn")]
    webauthn_credentials: std::sync::atomic::AtomicBool,
    session_revokers: RwLock<Vec<SessionRevoker>>,
    passkey_revokers: RwLock<Vec<SessionRevoker>>,
    user: PhantomData<U>,
}

/// The account flows over a user entity `U`: Python's `UserAuthService`.
///
/// Cheap to clone: the configuration is shared.
pub struct UserAuthService<U: AuthUserModel> {
    inner: Arc<Inner<U>>,
}

impl<U: AuthUserModel> Clone for UserAuthService<U> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<U: AuthUserModel> fmt::Debug for UserAuthService<U> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("UserAuthService")
            .field("user_model", &U::MODEL_NAME)
            .field("email", &self.inner.email.is_some())
            .field("refresh_tokens", &self.inner.refresh_tokens)
            .finish_non_exhaustive()
    }
}

impl<U: AuthUserModel> UserAuthService<U> {
    /// The service over `U`, configured by the two settings fragments.
    ///
    /// # Errors
    ///
    /// [`UnsupportedAlgorithmError`] when no `jwt` is given and
    /// `JWT_ALGORITHM` is not an HMAC algorithm.
    pub fn new(
        auth_settings: AuthSettings,
        jwt_settings: JwtSettings,
        options: UserAuthServiceOptions<U::Model>,
    ) -> Result<Self, UnsupportedAlgorithmError> {
        let jwt: Arc<JwtUtils> = match options.jwt {
            Some(jwt) => jwt,
            None => Arc::new(JwtUtils::new(
                &jwt_settings.jwt_secret,
                jwt_settings.jwt_options()?,
            )),
        };
        Ok(Self {
            inner: Arc::new(Inner {
                auth_settings,
                jwt_settings,
                email: options.email,
                passwords: options.passwords,
                jwt,
                db: options.db,
                refresh_tokens: options.refresh_tokens,
                exceptions: options.exceptions,
                refuses_email_link: options.refuses_email_link,
                environment: options.environment,
                clock: options.clock,
                uuid_factory: options.uuid_factory,
                token_factory: options.token_factory,
                #[cfg(feature = "mfa")]
                totp_secret_factory: options.totp_secret_factory,
                #[cfg(feature = "http")]
                oauth_accounts: options.oauth_accounts,
                #[cfg(feature = "webauthn")]
                webauthn_credentials: std::sync::atomic::AtomicBool::new(
                    options.webauthn_credentials,
                ),
                session_revokers: RwLock::new(Vec::new()),
                passkey_revokers: RwLock::new(Vec::new()),
                user: PhantomData,
            }),
        })
    }

    /// The `AUTH_*` settings.
    #[must_use]
    pub fn auth_settings(&self) -> &AuthSettings {
        &self.inner.auth_settings
    }

    /// The `JWT_*` settings.
    #[must_use]
    pub fn jwt_settings(&self) -> &JwtSettings {
        &self.inner.jwt_settings
    }

    /// The mailer, when one is wired.
    #[must_use]
    pub fn email(&self) -> Option<&Arc<dyn AuthMailer>> {
        self.inner.email.as_ref()
    }

    /// The password hasher.
    #[must_use]
    pub fn passwords(&self) -> &PasswordUtils {
        &self.inner.passwords
    }

    /// The JWT signer: the same one the bearer extractors verify with.
    #[must_use]
    pub fn jwt(&self) -> &Arc<JwtUtils> {
        &self.inner.jwt
    }

    /// The pool, when given.
    #[must_use]
    pub fn db(&self) -> Option<&DatabaseConnection> {
        self.inner.db.as_ref()
    }

    /// Whether refresh tokens are DB-backed: Python's
    /// `refresh_token_model is not None`.
    #[must_use]
    pub fn refresh_tokens_enabled(&self) -> bool {
        self.inner.refresh_tokens
    }

    /// Whether [`revoke_user_passkeys`](Self::revoke_user_passkeys)
    /// deletes from the credential table: Python's
    /// `webauthn_credential_model is not None`.
    #[cfg(feature = "webauthn")]
    #[must_use]
    pub fn webauthn_credentials_enabled(&self) -> bool {
        self.inner
            .webauthn_credentials
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// Point [`revoke_user_passkeys`](Self::revoke_user_passkeys) at the
    /// credential table, as `make_auth_router(webauthn=...)` assigns
    /// `webauthn_credential_model` in Python.
    #[cfg(feature = "webauthn")]
    pub(crate) fn enable_webauthn_credentials(&self) {
        self.inner
            .webauthn_credentials
            .store(true, std::sync::atomic::Ordering::Release);
    }

    /// The refusal factories.
    #[must_use]
    pub fn exceptions(&self) -> &AuthExceptions {
        &self.inner.exceptions
    }

    /// The current time on the service clock.
    #[must_use]
    pub fn now(&self) -> DateTime<Utc> {
        (self.inner.clock)()
    }

    /// A fresh id from the service's factory.
    #[must_use]
    pub fn new_id(&self) -> Uuid {
        (self.inner.uuid_factory)()
    }

    /// A fresh `(plaintext, digest)` pair from the service's factory.
    #[must_use]
    pub fn new_opaque_token(&self, nbytes: usize) -> (String, String) {
        (self.inner.token_factory)(nbytes)
    }

    /// Register a store of sessions that
    /// [`revoke_user_sessions`](Self::revoke_user_sessions) ends: Python's
    /// `add_session_revoker`. The same `Arc` twice keeps one entry.
    pub fn add_session_revoker(&self, revoker: SessionRevoker) {
        let mut revokers = self
            .inner
            .session_revokers
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if !revokers.iter().any(|known| Arc::ptr_eq(known, &revoker)) {
            revokers.push(revoker);
        }
    }

    /// Register a store of passkeys that
    /// [`revoke_user_passkeys`](Self::revoke_user_passkeys) deletes from:
    /// where the `WebAuthn` flow plugs Python's `webauthn_credential_model`.
    pub fn add_passkey_revoker(&self, revoker: SessionRevoker) {
        let mut revokers = self
            .inner
            .passkey_revokers
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if !revokers.iter().any(|known| Arc::ptr_eq(known, &revoker)) {
            revokers.push(revoker);
        }
    }

    fn session_revokers(&self) -> Vec<SessionRevoker> {
        self.inner
            .session_revokers
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn passkey_revokers(&self) -> Vec<SessionRevoker> {
        self.inner
            .passkey_revokers
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}
