//! [`SessionAuth`]: login, resolve, rotate and revoke on top of a
//! [`SessionStore`], Python's `tempest_fastapi_sdk.sessions.service`.

use std::fmt;
use std::sync::Arc;

use chrono::{DateTime, TimeDelta, Utc};
use uuid::Uuid;

use super::authenticator::{
    EmptyCredentialError, SessionAuthenticator, StaticCredentialAuthenticator,
};
use super::schemas::{Session, SessionSummarySchema};
use super::store::{SessionStore, UtcClock, utc_clock};
use crate::auth::{
    DEFAULT_OPAQUE_TOKEN_BYTES, PasswordUtils, generate_opaque_token, hash_opaque_token,
};
use crate::core::{BoxError, BoxFuture};
use crate::exceptions::{AppError, NotFoundException, UnauthorizedException};
use crate::python::strip;
use crate::settings::SessionSettings;

/// The account [`SessionUserLoader::find_by_email`] returns: what the
/// password check needs from Python's `BaseUserModel` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionLoginUser {
    /// The user id, written on the session.
    pub id: Uuid,
    /// The bcrypt hash of the password.
    pub hashed_password: String,
    /// An inactive account is refused like a wrong password.
    pub is_active: bool,
}

/// The user table behind [`SessionAuth::authenticate`]: Python's
/// `user_model=`.
///
/// The crate names no user model (D20, D33): implement this over the
/// service's own table.
pub trait SessionUserLoader: Send + Sync {
    /// The account with this e-mail, already stripped and lower-cased;
    /// `None` when there is none.
    fn find_by_email<'a>(
        &'a self,
        email: &'a str,
    ) -> BoxFuture<'a, Result<Option<SessionLoginUser>, AppError>>;

    /// Persist `last_login_at = at` after a successful check: what
    /// Python's `authenticate` writes and commits.
    fn record_login(&self, user_id: Uuid, at: DateTime<Utc>)
    -> BoxFuture<'_, Result<(), AppError>>;
}

/// Mints the plaintext of a new session id. The default is
/// [`generate_opaque_token`] with [`DEFAULT_OPAQUE_TOKEN_BYTES`]; inject a
/// sequence to make ids deterministic in tests.
pub type SessionIdGenerator = Arc<dyn Fn() -> String + Send + Sync>;

/// Client metadata and the cookie a login replaces: the keyword arguments
/// of Python's `login`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoginOptions {
    /// Client IP (see [`get_client_ip_from_scope`](crate::api::get_client_ip_from_scope)).
    pub ip: Option<String>,
    /// Raw `User-Agent` header.
    pub user_agent: Option<String>,
    /// Plaintext cookie the request already carried, revoked first under
    /// `SESSION_ROTATE_ON_LOGIN`: session fixation is closed.
    pub previous_session_id: Option<String>,
}

#[derive(Clone)]
enum Credentials {
    Users {
        users: Arc<dyn SessionUserLoader>,
        passwords: Arc<PasswordUtils>,
    },
    Authenticator(Arc<dyn SessionAuthenticator>),
}

#[derive(Clone)]
struct Inner {
    credentials: Credentials,
    store: Arc<dyn SessionStore>,
    settings: SessionSettings,
    clock: UtcClock,
    generate_id: SessionIdGenerator,
}

/// Server-side session lifecycle: Python's `SessionAuth`.
///
/// One per app, cheap to clone. The cookie carries only an opaque id; the
/// store keeps its SHA-256 hash and the session, so revoking is deleting a
/// row. Built over a user table ([`with_users`](Self::with_users)) or a
/// credential verifier ([`with_authenticator`](Self::with_authenticator),
/// [`from_credentials`](Self::from_credentials)); the type replaces
/// Python's "exactly one of `user_model=` and `authenticator=`" check.
///
/// ```
/// use std::sync::Arc;
/// use tempest_rust_sdk::sessions::{LoginOptions, MemorySessionStore, SessionAuth};
/// use tempest_rust_sdk::settings::{BaseAppSettings, SessionSettings, SettingsSources};
///
/// let settings: SessionSettings = SessionSettings::load_from(SettingsSources::new()).unwrap();
/// let auth: SessionAuth = SessionAuth::from_credentials(
///     "root",
///     "s3cret",
///     Arc::new(MemorySessionStore::new()),
///     settings,
///     None,
/// )
/// .unwrap();
/// let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
/// runtime.block_on(async {
///     let (session, cookie) = auth
///         .login_with_credentials("root", "s3cret", LoginOptions::default())
///         .await
///         .unwrap();
///     let resolved = auth.resolve(&cookie).await.unwrap().unwrap();
///     assert_eq!(resolved.session_id, session.session_id);
///     auth.revoke(&cookie).await.unwrap();
///     assert!(auth.resolve(&cookie).await.unwrap().is_none());
/// });
/// ```
#[derive(Clone)]
pub struct SessionAuth {
    inner: Arc<Inner>,
}

impl fmt::Debug for SessionAuth {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SessionAuth")
            .field("settings", &self.inner.settings)
            .field("user_table", &self.has_user_table())
            .finish_non_exhaustive()
    }
}

fn default_id_generator() -> SessionIdGenerator {
    Arc::new(|| generate_opaque_token(DEFAULT_OPAQUE_TOKEN_BYTES).0)
}

fn store_failed(error: &BoxError) -> AppError {
    tracing::error!(error = %error, "session store operation failed");
    AppError::default()
}

fn wrong_mode(message: &str) -> AppError {
    tracing::error!("{message}");
    AppError::default()
}

fn unauthorized(message: &str) -> AppError {
    UnauthorizedException {
        message: Some(message.to_owned()),
        ..Default::default()
    }
    .into()
}

impl SessionAuth {
    fn build(
        credentials: Credentials,
        store: Arc<dyn SessionStore>,
        settings: SessionSettings,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                credentials,
                store,
                settings,
                clock: utc_clock(),
                generate_id: default_id_generator(),
            }),
        }
    }

    fn with_inner(self, update: impl FnOnce(&mut Inner)) -> Self {
        let mut inner: Inner = Arc::unwrap_or_clone(self.inner);
        update(&mut inner);
        Self {
            inner: Arc::new(inner),
        }
    }

    /// Check e-mail and password against a user table: Python's
    /// `SessionAuth(user_model=...)`. Passwords are verified with
    /// `PasswordUtils::default()`; see [`with_passwords`](Self::with_passwords).
    #[must_use]
    pub fn with_users(
        users: Arc<dyn SessionUserLoader>,
        store: Arc<dyn SessionStore>,
        settings: SessionSettings,
    ) -> Self {
        Self::build(
            Credentials::Users {
                users,
                passwords: Arc::new(PasswordUtils::default()),
            },
            store,
            settings,
        )
    }

    /// Check username and password with `authenticator`: Python's
    /// `SessionAuth(authenticator=...)`.
    #[must_use]
    pub fn with_authenticator(
        authenticator: Arc<dyn SessionAuthenticator>,
        store: Arc<dyn SessionStore>,
        settings: SessionSettings,
    ) -> Self {
        Self::build(Credentials::Authenticator(authenticator), store, settings)
    }

    /// Accept one fixed username / password pair, through
    /// [`StaticCredentialAuthenticator`]: Python's `from_credentials`.
    ///
    /// # Errors
    ///
    /// [`EmptyCredentialError`] when `username` or `password` is empty.
    pub fn from_credentials(
        username: &str,
        password: &str,
        store: Arc<dyn SessionStore>,
        settings: SessionSettings,
        user_id: Option<Uuid>,
    ) -> Result<Self, EmptyCredentialError> {
        let authenticator: StaticCredentialAuthenticator =
            StaticCredentialAuthenticator::new(username, password, user_id)?;
        Ok(Self::with_authenticator(
            Arc::new(authenticator),
            store,
            settings,
        ))
    }

    /// Verify hashes with `passwords` (Python's `passwords=`). No effect on
    /// a service built over an authenticator.
    #[must_use]
    pub fn with_passwords(self, passwords: PasswordUtils) -> Self {
        self.with_inner(|inner| {
            if let Credentials::Users {
                passwords: slot, ..
            } = &mut inner.credentials
            {
                *slot = Arc::new(passwords);
            }
        })
    }

    /// Read the time from `clock` instead of the system clock.
    #[must_use]
    pub fn with_clock(self, clock: UtcClock) -> Self {
        self.with_inner(|inner| inner.clock = clock)
    }

    /// Mint session ids with `generate_id`.
    #[must_use]
    pub fn with_id_generator(self, generate_id: SessionIdGenerator) -> Self {
        self.with_inner(|inner| inner.generate_id = generate_id)
    }

    /// The TTL, cookie and rotation settings.
    #[must_use]
    pub fn settings(&self) -> &SessionSettings {
        &self.inner.settings
    }

    /// The store the sessions live in.
    #[must_use]
    pub fn store(&self) -> &Arc<dyn SessionStore> {
        &self.inner.store
    }

    /// Whether the service checks a user table (Python's `user_model` is
    /// set) rather than an authenticator.
    #[must_use]
    pub fn has_user_table(&self) -> bool {
        matches!(self.inner.credentials, Credentials::Users { .. })
    }

    fn now(&self) -> DateTime<Utc> {
        (self.inner.clock)()
    }

    fn ttl(&self) -> TimeDelta {
        TimeDelta::seconds(self.inner.settings.session_ttl_seconds)
    }

    /// Check e-mail and password against the user table and return the
    /// account; on success `last_login_at` is recorded.
    ///
    /// Every refusal costs one bcrypt check: an unknown address is checked
    /// against a throwaway hash and an inactive account's password is
    /// verified before `is_active`, so no branch answers faster.
    ///
    /// # Errors
    ///
    /// `401 invalid email or password` for any failure; `500` when the
    /// service was built over an authenticator (Python's `RuntimeError`),
    /// or the loader's own error.
    pub async fn authenticate(
        &self,
        email: &str,
        password: &str,
    ) -> Result<SessionLoginUser, AppError> {
        let Credentials::Users { users, passwords } = &self.inner.credentials else {
            return Err(wrong_mode(
                "SessionAuth was built with authenticator=; call authenticate_credentials() instead",
            ));
        };
        let normalized: String = strip(email).to_lowercase();
        let found: Option<SessionLoginUser> = users.find_by_email(&normalized).await?;
        let passwords: Arc<PasswordUtils> = Arc::clone(passwords);
        let password: String = password.to_owned();
        let hashed: Option<String> = found.as_ref().map(|user| user.hashed_password.clone());
        let matches: bool = tokio::task::spawn_blocking(move || match hashed {
            Some(hashed) => passwords.verify(&password, &hashed),
            None => passwords.dummy_verify(&password),
        })
        .await
        .unwrap_or(false);
        let Some(user) = found.filter(|user| matches && user.is_active) else {
            return Err(unauthorized("invalid email or password"));
        };
        users.record_login(user.id, self.now()).await?;
        Ok(user)
    }

    /// Check `username` / `password` with the configured authenticator.
    ///
    /// # Errors
    ///
    /// The authenticator's `401`; `500` when the service was built over a
    /// user table (Python's `RuntimeError`).
    pub async fn authenticate_credentials(
        &self,
        username: &str,
        password: &str,
    ) -> Result<Uuid, AppError> {
        let Credentials::Authenticator(authenticator) = &self.inner.credentials else {
            return Err(wrong_mode(
                "SessionAuth was built with user_model=; call authenticate(email, password) instead",
            ));
        };
        authenticator.authenticate(username, password).await
    }

    /// [`authenticate_credentials`](Self::authenticate_credentials), then
    /// [`login`](Self::login): the login step of a form handler. On a
    /// refusal no session is created and the previous one is left alone.
    ///
    /// # Errors
    ///
    /// As both steps.
    pub async fn login_with_credentials(
        &self,
        username: &str,
        password: &str,
        options: LoginOptions,
    ) -> Result<(Session, String), AppError> {
        let user_id: Uuid = self.authenticate_credentials(username, password).await?;
        self.login(user_id, options).await
    }

    /// Open a session for `user_id`: the persisted row and the plaintext
    /// id for `Set-Cookie`, which is not stored anywhere.
    ///
    /// # Errors
    ///
    /// `500` when the store fails.
    pub async fn login(
        &self,
        user_id: Uuid,
        options: LoginOptions,
    ) -> Result<(Session, String), AppError> {
        if self.inner.settings.session_rotate_on_login
            && let Some(previous) = options.previous_session_id.as_deref()
        {
            self.revoke(previous).await?;
        }
        let plaintext: String = (self.inner.generate_id)();
        let now: DateTime<Utc> = self.now();
        let session: Session = Session {
            session_id: hash_opaque_token(&plaintext),
            user_id,
            created_at: now,
            expires_at: now + self.ttl(),
            last_seen_at: now,
            ip: options.ip,
            user_agent: options.user_agent,
            data: serde_json::Map::new(),
            amr: Vec::new(),
        };
        self.inner
            .store
            .set(&session)
            .await
            .map_err(|error| store_failed(&error))?;
        Ok((session, plaintext))
    }

    /// The live session behind a cookie value, refreshed: `last_seen_at`
    /// and, under `SESSION_SLIDING`, `expires_at`. The refresh goes through
    /// [`SessionStore::touch`], so a revoke that lands between the read and
    /// the write wins and the answer is `None`.
    ///
    /// # Errors
    ///
    /// `500` when the store fails.
    pub async fn resolve(&self, session_id_plaintext: &str) -> Result<Option<Session>, AppError> {
        let store: &Arc<dyn SessionStore> = &self.inner.store;
        let Some(mut session) = store
            .get(&hash_opaque_token(session_id_plaintext))
            .await
            .map_err(|error| store_failed(&error))?
        else {
            return Ok(None);
        };
        let now: DateTime<Utc> = self.now();
        session.last_seen_at = now;
        if self.inner.settings.session_sliding {
            session.expires_at = now + self.ttl();
        }
        let touched: bool = store
            .touch(&session)
            .await
            .map_err(|error| store_failed(&error))?;
        Ok(touched.then_some(session))
    }

    /// Revoke one session by its plaintext id. Idempotent.
    ///
    /// # Errors
    ///
    /// `500` when the store fails.
    pub async fn revoke(&self, session_id_plaintext: &str) -> Result<(), AppError> {
        self.inner
            .store
            .delete(&hash_opaque_token(session_id_plaintext))
            .await
            .map_err(|error| store_failed(&error))
    }

    /// Revoke every session of `user_id` (global logout, password change);
    /// how many the store removed.
    ///
    /// # Errors
    ///
    /// `500` when the store fails.
    pub async fn revoke_all(&self, user_id: Uuid) -> Result<usize, AppError> {
        self.inner
            .store
            .delete_by_user(user_id)
            .await
            .map_err(|error| store_failed(&error))
    }

    /// Public summaries of `user_id`'s live sessions, oldest first;
    /// `is_current` marks the one whose plaintext is given.
    ///
    /// # Errors
    ///
    /// `500` when the store fails.
    pub async fn list_sessions(
        &self,
        user_id: Uuid,
        current_session_id_plaintext: Option<&str>,
    ) -> Result<Vec<SessionSummarySchema>, AppError> {
        let current: Option<String> = current_session_id_plaintext.map(hash_opaque_token);
        let sessions: Vec<Session> = self
            .inner
            .store
            .list_by_user(user_id)
            .await
            .map_err(|error| store_failed(&error))?;
        Ok(sessions
            .into_iter()
            .map(|session| SessionSummarySchema {
                id: session.session_id.chars().take(32).collect(),
                is_current: current.as_deref() == Some(session.session_id.as_str()),
                created_at: session.created_at,
                expires_at: session.expires_at,
                last_seen_at: session.last_seen_at,
                ip: session.ip,
                user_agent: session.user_agent,
            })
            .collect())
    }

    /// Revoke the oldest live session of `user_id` whose hash starts with
    /// `public_id` (the 32-character id of [`SessionSummarySchema`]).
    ///
    /// # Errors
    ///
    /// `404 session not found` when none matches; `500` when the store
    /// fails.
    pub async fn revoke_by_public_id(
        &self,
        user_id: Uuid,
        public_id: &str,
    ) -> Result<(), AppError> {
        let store: &Arc<dyn SessionStore> = &self.inner.store;
        let sessions: Vec<Session> = store
            .list_by_user(user_id)
            .await
            .map_err(|error| store_failed(&error))?;
        let Some(session) = sessions
            .iter()
            .find(|session| session.session_id.starts_with(public_id))
        else {
            return Err(NotFoundException {
                message: Some("session not found".to_owned()),
                ..Default::default()
            }
            .into());
        };
        store
            .delete(&session.session_id)
            .await
            .map_err(|error| store_failed(&error))
    }
}
