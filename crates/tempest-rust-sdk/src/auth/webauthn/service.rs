//! [`WebAuthnService`]: the four ceremony halves and the credential list,
//! the port of Python's `WebAuthnService` with `fido2`'s `Fido2Server`
//! inlined.

use std::fmt;
use std::sync::Arc;

use sea_orm::{
    ActiveModelTrait, ActiveValue, ColumnTrait, EntityTrait, IntoActiveModel, ModelTrait,
    QueryFilter, QueryOrder,
};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::cose::{self, SUPPORTED_ALGORITHMS};
use super::data::{
    Assertion, AttestedCredential, AuthenticatorData, ClientData, FLAG_BACKUP_STATE,
    FLAG_USER_PRESENT, FLAG_USER_VERIFIED, Invalid, Registration, sha256, websafe_decode,
    websafe_encode,
};
use super::rpid::OriginPolicy;
use super::store::{CeremonyState, MemoryWebAuthnChallengeStore, WebAuthnChallengeStore};
use crate::auth::opaque_token::generate_opaque_token;
use crate::auth::service::{
    AuthSession, AuthUserModel, UserAuthService, user_email, user_id, user_is_active,
    user_text_column,
};
use crate::db::user_webauthn_credential_model::{
    ActiveModel as CredentialActive, Column as CredentialColumn, Entity as Credential,
    Model as CredentialModel,
};
use crate::exceptions::{AppError, NotFoundException, UnauthorizedException, ValidationException};
use crate::python::{compare_digest, str_value, strip};
use crate::settings::{AuthSettings, WebAuthnRequirement};

/// Entropy of the handle naming a ceremony in the challenge store, in
/// bytes: Python's `CHALLENGE_ID_BYTES`.
pub const CHALLENGE_ID_BYTES: usize = 16;

/// Size of a fresh challenge, in bytes: `fido2`'s `os.urandom(32)`.
pub const CHALLENGE_BYTES: usize = 32;

/// Draws the challenge of each ceremony: `fido2`'s `os.urandom(32)`.
pub type ChallengeFactory = Arc<dyn Fn() -> Vec<u8> + Send + Sync>;

/// Draws the handle of each ceremony: Python's
/// `secrets.token_urlsafe(CHALLENGE_ID_BYTES)`.
pub type ChallengeIdFactory = Arc<dyn Fn() -> String + Send + Sync>;

/// The optional keyword arguments of [`WebAuthnService::new`].
pub struct WebAuthnServiceOptions {
    /// Where ceremony state waits between the two requests. `None`: a
    /// [`MemoryWebAuthnChallengeStore`], right for a single worker only.
    pub challenge_store: Option<Arc<dyn WebAuthnChallengeStore>>,
    /// The challenge of each ceremony. Default: 32 random bytes.
    pub challenge_factory: ChallengeFactory,
    /// The handle of each ceremony. Default: 16 random bytes, base64url.
    pub challenge_id_factory: ChallengeIdFactory,
}

fn random_bytes(nbytes: usize) -> Vec<u8> {
    let mut bytes: Vec<u8> = vec![0; nbytes];
    getrandom::fill(&mut bytes).expect("the OS random source is available");
    bytes
}

impl Default for WebAuthnServiceOptions {
    fn default() -> Self {
        Self {
            challenge_store: None,
            challenge_factory: Arc::new(|| random_bytes(CHALLENGE_BYTES)),
            challenge_id_factory: Arc::new(|| generate_opaque_token(CHALLENGE_ID_BYTES).0),
        }
    }
}

impl fmt::Debug for WebAuthnServiceOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WebAuthnServiceOptions")
            .field("challenge_store", &self.challenge_store.is_some())
            .finish_non_exhaustive()
    }
}

/// `AUTH_WEBAUTHN_RP_ID` is empty: Python's `ValueError` at construction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WebAuthnConfigError;

impl fmt::Display for WebAuthnConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(
            "AUTH_WEBAUTHN_RP_ID must be set — it is the domain the credential is bound to, and \
             the whole phishing resistance rests on it.",
        )
    }
}

impl std::error::Error for WebAuthnConfigError {}

/// Registration and passwordless login: Python's `WebAuthnService`.
///
/// Both ceremonies are two requests: *begin* returns the options for
/// `navigator.credentials` and a `challenge_id`; *complete* verifies what
/// the authenticator produced. The state behind the handle is popped on
/// the first *complete*, so a response is good once. Credentials live in
/// [`user_webauthn_credential_model`](crate::db::user_webauthn_credential_model);
/// the users, the clock and the ids are the [`UserAuthService`]'s.
pub struct WebAuthnService<U: AuthUserModel> {
    service: UserAuthService<U>,
    store: Arc<dyn WebAuthnChallengeStore>,
    origins: OriginPolicy,
    challenge_factory: ChallengeFactory,
    challenge_id_factory: ChallengeIdFactory,
}

impl<U: AuthUserModel> Clone for WebAuthnService<U> {
    fn clone(&self) -> Self {
        Self {
            service: self.service.clone(),
            store: Arc::clone(&self.store),
            origins: self.origins.clone(),
            challenge_factory: Arc::clone(&self.challenge_factory),
            challenge_id_factory: Arc::clone(&self.challenge_id_factory),
        }
    }
}

impl<U: AuthUserModel> fmt::Debug for WebAuthnService<U> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WebAuthnService")
            .field("rp_id", &self.auth_settings().auth_webauthn_rp_id)
            .finish_non_exhaustive()
    }
}

fn unauthorized(message: &str) -> AppError {
    UnauthorizedException {
        message: Some(message.to_owned()),
        ..UnauthorizedException::default()
    }
    .into()
}

fn store_failure(error: &crate::core::BoxError) -> AppError {
    tracing::error!(error = %error, "WebAuthn challenge store");
    AppError::default()
}

fn descriptor(credential_id: &[u8]) -> Value {
    json!({"type": "public-key", "id": websafe_encode(credential_id)})
}

impl<U: AuthUserModel> WebAuthnService<U> {
    /// The service over `service`'s users, configured by its
    /// `AUTH_WEBAUTHN_*` settings.
    ///
    /// Turns on `service`'s
    /// [`webauthn_credentials`](crate::auth::service::UserAuthServiceOptions::webauthn_credentials),
    /// so a password reset or an MFA reset deletes the passkeys.
    ///
    /// # Errors
    ///
    /// [`WebAuthnConfigError`] when `AUTH_WEBAUTHN_RP_ID` is empty: a
    /// relying party with no identity would accept assertions bound to
    /// nothing.
    pub fn new(
        service: UserAuthService<U>,
        options: WebAuthnServiceOptions,
    ) -> Result<Self, WebAuthnConfigError> {
        let settings: &AuthSettings = service.auth_settings();
        if settings.auth_webauthn_rp_id.is_empty() {
            return Err(WebAuthnConfigError);
        }
        let origins: OriginPolicy = OriginPolicy::new(
            &settings.auth_webauthn_rp_id,
            &settings.auth_webauthn_allowed_origins,
        );
        service.enable_webauthn_credentials();
        Ok(Self {
            store: options
                .challenge_store
                .unwrap_or_else(|| Arc::new(MemoryWebAuthnChallengeStore::new())),
            service,
            origins,
            challenge_factory: options.challenge_factory,
            challenge_id_factory: options.challenge_id_factory,
        })
    }

    /// The `AUTH_*` settings the relying party comes from.
    #[must_use]
    pub fn auth_settings(&self) -> &AuthSettings {
        self.service.auth_settings()
    }

    /// Where the ceremony state lives.
    #[must_use]
    pub fn challenge_store(&self) -> &Arc<dyn WebAuthnChallengeStore> {
        &self.store
    }

    fn user_verification(&self) -> WebAuthnRequirement {
        self.auth_settings().auth_webauthn_user_verification
    }

    /// Start registering an authenticator for `user`: Python's
    /// `register_begin`.
    ///
    /// The account's credentials go out as `excludeCredentials`, so the
    /// authenticator refuses to register the same key twice. Returns the
    /// options for `navigator.credentials.create()` (`{"publicKey": ...}`)
    /// and the `challenge_id` to echo back.
    ///
    /// # Errors
    ///
    /// A `500` on a database or challenge-store failure.
    pub async fn register_begin(
        &self,
        session: &mut AuthSession,
        user: &U::Model,
    ) -> Result<(Value, String), AppError> {
        let existing: Vec<CredentialModel> =
            self.credentials_for(session, user_id::<U>(user)).await?;
        let mut excluded: Vec<Value> = Vec::with_capacity(existing.len());
        for record in &existing {
            excluded.push(descriptor(&stored_credential(record)?.credential_id));
        }
        let email: String = user_email::<U>(user);
        let display_name: String = user_text_column::<U>(user, "name")
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| email.clone());
        let settings: &AuthSettings = self.auth_settings();
        let challenge: Vec<u8> = (self.challenge_factory)();
        let resident_key: WebAuthnRequirement = settings.auth_webauthn_resident_key;
        let options: Value = json!({"publicKey": {
            "rp": {"name": settings.auth_webauthn_rp_name, "id": settings.auth_webauthn_rp_id},
            "user": {
                "name": email,
                "id": websafe_encode(user_id::<U>(user).as_bytes()),
                "displayName": display_name,
            },
            "challenge": websafe_encode(&challenge),
            "pubKeyCredParams": SUPPORTED_ALGORITHMS
                .iter()
                .map(|alg| json!({"type": "public-key", "alg": alg}))
                .collect::<Vec<Value>>(),
            "excludeCredentials": excluded,
            "authenticatorSelection": {
                "residentKey": resident_key.as_str(),
                "userVerification": self.user_verification().as_str(),
                "requireResidentKey": resident_key == WebAuthnRequirement::Required,
            },
        }});
        let challenge_id: String = self.store_state(&challenge).await?;
        Ok((options, challenge_id))
    }

    /// Verify the attestation and store the credential: Python's
    /// `register_complete`.
    ///
    /// The attestation statement is not checked (`fido2`'s default,
    /// `attestation=None`); the client data, the relying-party hash and
    /// the flags are.
    ///
    /// # Errors
    ///
    /// `401` for an unknown or expired `challenge_id` or a registration
    /// that does not verify; `422` `"this authenticator is already
    /// registered"`; a `500` on a database failure.
    pub async fn register_complete(
        &self,
        session: &mut AuthSession,
        user: &U::Model,
        challenge_id: &str,
        response: &Map<String, Value>,
        name: Option<&str>,
    ) -> Result<CredentialModel, AppError> {
        let state: CeremonyState = self.pop_state(challenge_id).await?;
        let (auth_data, credential): (AuthenticatorData, AttestedCredential) = self
            .verify_registration(&state, response)
            .map_err(|Invalid| unauthorized("invalid WebAuthn registration"))?;
        let duplicate: Option<CredentialModel> = Credential::find()
            .filter(CredentialColumn::CredentialId.eq(credential.credential_id.clone()))
            .one(session.transaction().await?)
            .await?;
        if duplicate.is_some() {
            return Err(ValidationException {
                message: Some("this authenticator is already registered".to_owned()),
                ..ValidationException::default()
            }
            .into());
        }
        let now = self.service.now();
        let record: CredentialModel = CredentialActive {
            id: ActiveValue::Set(self.service.new_id()),
            is_active: ActiveValue::Set(true),
            created_at: ActiveValue::Set(now),
            updated_at: ActiveValue::Set(now),
            user_id: ActiveValue::Set(user_id::<U>(user)),
            credential_id: ActiveValue::Set(credential.credential_id.clone()),
            credential_data: ActiveValue::Set(credential.to_bytes()),
            sign_count: ActiveValue::Set(i32::try_from(auth_data.counter).unwrap_or(i32::MAX)),
            name: ActiveValue::Set(name.map(str::to_owned)),
            transports: ActiveValue::Set(transports_of(response)),
            aaguid: ActiveValue::Set(Some(hex(&credential.aaguid))),
            backed_up: ActiveValue::Set(auth_data.flags & FLAG_BACKUP_STATE != 0),
            last_used_at: ActiveValue::Set(None),
        }
        .insert(session.transaction().await?)
        .await?;
        Ok(record)
    }

    /// Start a login: Python's `authenticate_begin`.
    ///
    /// Without `email` the ceremony is discoverable (an empty
    /// `allowCredentials`): the authenticator picks the account. With one,
    /// the list narrows to that account's keys; an unknown address gets the
    /// same empty list, so the route cannot enumerate accounts.
    ///
    /// # Errors
    ///
    /// A `500` on a database or challenge-store failure.
    pub async fn authenticate_begin(
        &self,
        session: &mut AuthSession,
        email: Option<&str>,
    ) -> Result<(Value, String), AppError> {
        let mut allowed: Vec<Value> = Vec::new();
        if let Some(email) = email.filter(|email| !email.is_empty()) {
            let normalized: String = strip(email).to_lowercase();
            if let Some(user) = self
                .service
                .find_user_by_email(session, &normalized)
                .await?
            {
                for record in self.credentials_for(session, user_id::<U>(&user)).await? {
                    allowed.push(descriptor(&stored_credential(&record)?.credential_id));
                }
            }
        }
        let challenge: Vec<u8> = (self.challenge_factory)();
        let options: Value = json!({"publicKey": {
            "challenge": websafe_encode(&challenge),
            "rpId": self.auth_settings().auth_webauthn_rp_id,
            "allowCredentials": allowed,
            "userVerification": self.user_verification().as_str(),
        }});
        let challenge_id: String = self.store_state(&challenge).await?;
        Ok((options, challenge_id))
    }

    /// Verify an assertion and return the user: Python's
    /// `authenticate_complete`.
    ///
    /// A signature counter that did not advance is the cloned-authenticator
    /// signal; authenticators that always report `0` are exempt. On success
    /// the counter, the credential's `last_used_at` and the user's
    /// `last_login_at` move; the caller commits.
    ///
    /// # Errors
    ///
    /// `401` for an unknown or expired `challenge_id`, an assertion that
    /// does not verify, an unknown credential, a signature counter that did
    /// not advance or an inactive account; a `500` on a database failure.
    pub async fn authenticate_complete(
        &self,
        session: &mut AuthSession,
        challenge_id: &str,
        response: &Map<String, Value>,
    ) -> Result<U::Model, AppError> {
        let state: CeremonyState = self.pop_state(challenge_id).await?;
        let assertion: Assertion = Assertion::parse(response)
            .map_err(|Invalid| unauthorized("invalid WebAuthn assertion"))?;
        let Some(record) = Credential::find()
            .filter(CredentialColumn::CredentialId.eq(assertion.raw_id.clone()))
            .one(session.transaction().await?)
            .await?
        else {
            return Err(unauthorized("unknown credential"));
        };
        self.verify_assertion(&state, &record, &assertion)
            .map_err(|Invalid| unauthorized("invalid WebAuthn assertion"))?;
        let counter: u32 = assertion.auth_data.counter;
        if counter != 0 && i64::from(counter) <= i64::from(record.sign_count) {
            return Err(unauthorized(
                "authenticator signature counter did not advance",
            ));
        }
        let owner: Uuid = record.user_id;
        let user: Option<U::Model> = self
            .service
            .find_user(session.transaction().await?, owner)
            .await?;
        if !user.as_ref().is_some_and(user_is_active::<U>) {
            return Err(unauthorized("account is not active"));
        }
        let now = self.service.now();
        let mut active: CredentialActive = record.into_active_model();
        active.sign_count = ActiveValue::Set(i32::try_from(counter).unwrap_or(i32::MAX));
        active.last_used_at = ActiveValue::Set(Some(now));
        active.updated_at = ActiveValue::Set(now);
        active.update(session.transaction().await?).await?;
        self.service
            .update_user(
                session,
                owner,
                vec![(U::last_login_at_column(), now.into())],
            )
            .await
    }

    /// Every credential `user` registered, oldest first: Python's
    /// `list_credentials`. Empty when there are none.
    ///
    /// # Errors
    ///
    /// A `500` on a database failure.
    pub async fn list_credentials(
        &self,
        session: &mut AuthSession,
        user: &U::Model,
    ) -> Result<Vec<CredentialModel>, AppError> {
        self.credentials_for(session, user_id::<U>(user)).await
    }

    /// Remove one of `user`'s credentials: Python's `delete_credential`.
    ///
    /// # Errors
    ///
    /// `404` `"credential not found"` when the account holds no such
    /// credential, whoever else does; a `500` on a database failure.
    pub async fn delete_credential(
        &self,
        session: &mut AuthSession,
        user: &U::Model,
        credential_id: &[u8],
    ) -> Result<(), AppError> {
        let record: Option<CredentialModel> = Credential::find()
            .filter(CredentialColumn::UserId.eq(user_id::<U>(user)))
            .filter(CredentialColumn::CredentialId.eq(credential_id.to_vec()))
            .one(session.transaction().await?)
            .await?;
        let Some(record) = record else {
            return Err(NotFoundException {
                message: Some("credential not found".to_owned()),
                ..NotFoundException::default()
            }
            .into());
        };
        record.delete(session.transaction().await?).await?;
        Ok(())
    }

    async fn store_state(&self, challenge: &[u8]) -> Result<String, AppError> {
        let challenge_id: String = (self.challenge_id_factory)();
        let mut state: CeremonyState = Map::new();
        state.insert(
            "challenge".to_owned(),
            Value::from(websafe_encode(challenge)),
        );
        state.insert(
            "user_verification".to_owned(),
            Value::from(self.user_verification().as_str()),
        );
        self.store
            .put(
                &challenge_id,
                state,
                self.auth_settings().auth_webauthn_challenge_ttl_seconds,
            )
            .await
            .map_err(|error| store_failure(&error))?;
        Ok(challenge_id)
    }

    async fn pop_state(&self, challenge_id: &str) -> Result<CeremonyState, AppError> {
        self.store
            .pop(challenge_id)
            .await
            .map_err(|error| store_failure(&error))?
            .ok_or_else(|| unauthorized("WebAuthn challenge is unknown or expired"))
    }

    async fn credentials_for(
        &self,
        session: &mut AuthSession,
        owner: Uuid,
    ) -> Result<Vec<CredentialModel>, AppError> {
        Ok(Credential::find()
            .filter(CredentialColumn::UserId.eq(owner))
            .order_by_asc(CredentialColumn::CreatedAt)
            .all(session.transaction().await?)
            .await?)
    }

    /// The checks `Fido2Server` runs on both ceremonies: type, origin,
    /// challenge, relying-party hash, user presence and, when the state
    /// requires it, user verification.
    fn verify_client(
        &self,
        state: &CeremonyState,
        kind: &str,
        client_data: &ClientData,
        auth_data: &AuthenticatorData,
    ) -> Result<(), Invalid> {
        if client_data.kind != kind || !self.origins.allows(&client_data.origin) {
            return Err(Invalid);
        }
        let Some(Value::String(expected)) = state.get("challenge") else {
            return Err(Invalid);
        };
        if !compare_digest(&websafe_decode(expected)?, &client_data.challenge) {
            return Err(Invalid);
        }
        let rp_id_hash: [u8; 32] = sha256(self.auth_settings().auth_webauthn_rp_id.as_bytes());
        if !compare_digest(&rp_id_hash, &auth_data.rp_id_hash)
            || auth_data.flags & FLAG_USER_PRESENT == 0
        {
            return Err(Invalid);
        }
        let required: bool = state.get("user_verification")
            == Some(&Value::from(WebAuthnRequirement::Required.as_str()));
        if required && auth_data.flags & FLAG_USER_VERIFIED == 0 {
            return Err(Invalid);
        }
        Ok(())
    }

    /// `Fido2Server.register_complete`, plus the one check `fido2` leaves to
    /// the login: a key whose algorithm this crate cannot verify is refused
    /// now (D11).
    fn verify_registration(
        &self,
        state: &CeremonyState,
        response: &Map<String, Value>,
    ) -> Result<(AuthenticatorData, AttestedCredential), Invalid> {
        let registration: Registration = Registration::parse(response)?;
        self.verify_client(
            state,
            "webauthn.create",
            &registration.client_data,
            &registration.auth_data,
        )?;
        let credential: AttestedCredential =
            registration.auth_data.credential.clone().ok_or(Invalid)?;
        if !matches!(cose::algorithm(&credential.public_key), Ok(Some(_))) {
            return Err(Invalid);
        }
        Ok((registration.auth_data, credential))
    }

    /// `Fido2Server.authenticate_complete` against the stored credential.
    ///
    /// The record was found by its `credential_id` column, but the key is
    /// read from the `credential_data` blob: `fido2` still refuses
    /// (`Unknown credential ID.`) when the id inside the blob is not the
    /// assertion's raw id, so a row whose column and blob disagree never
    /// authenticates.
    fn verify_assertion(
        &self,
        state: &CeremonyState,
        record: &CredentialModel,
        assertion: &Assertion,
    ) -> Result<(), Invalid> {
        let credential: AttestedCredential = AttestedCredential::parse(&record.credential_data)?;
        self.verify_client(
            state,
            "webauthn.get",
            &assertion.client_data,
            &assertion.auth_data,
        )?;
        if credential.credential_id != assertion.raw_id {
            return Err(Invalid);
        }
        let mut message: Vec<u8> = assertion.auth_data.raw.clone();
        message.extend_from_slice(&assertion.client_data.hash);
        if cose::verify(&credential.public_key, &message, &assertion.signature) {
            Ok(())
        } else {
            Err(Invalid)
        }
    }
}

/// The parsed blob of a stored credential; a row that does not parse is a
/// `500`, as the uncaught `ValueError` is in Python.
fn stored_credential(record: &CredentialModel) -> Result<AttestedCredential, AppError> {
    AttestedCredential::parse(&record.credential_data).map_err(|Invalid| {
        tracing::error!(credential = %record.id, "stored WebAuthn credential does not parse");
        AppError::default()
    })
}

/// Python's `_transports_of`: the hints the browser reported, joined by
/// commas, `None` when there are none.
fn transports_of(response: &Map<String, Value>) -> Option<String> {
    let Some(Value::Object(inner)) = response.get("response") else {
        return None;
    };
    let Some(Value::Array(transports)) = inner.get("transports") else {
        return None;
    };
    if transports.is_empty() {
        return None;
    }
    Some(
        transports
            .iter()
            .map(str_value)
            .collect::<Vec<String>>()
            .join(","),
    )
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}
