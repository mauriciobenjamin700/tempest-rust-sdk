//! The passkey table: the port of `BaseWebAuthnCredentialModel` as
//! `make_web_authn_credential_model` builds it (`user_webauthn_credentials`).
//!
//! A `WebAuthn` credential is a public key an authenticator generated for one
//! account on one relying party. The private half never leaves the device,
//! so a full leak of this table grants no login. Only the table: the rows
//! are written by the passkey flow (`auth::webauthn`).

use sea_orm::entity::prelude::*;

/// One registered authenticator of a user.
#[crate::db::model(name = "UserWebAuthnCredentialModel")]
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "user_webauthn_credentials")]
pub struct Model {
    /// Owner of the credential. The foreign key (`ON DELETE CASCADE`)
    /// belongs to the migration, as in
    /// [`user_token_model`](super::user_token_model).
    #[sea_orm(indexed)]
    pub user_id: Uuid,
    /// The authenticator's credential id, raw. Unique: an assertion carries
    /// only this, so it is how a login finds the account without a name.
    #[sea_orm(unique, indexed)]
    pub credential_id: Vec<u8>,
    /// The `AttestedCredentialData` (AAGUID, length, credential id, COSE
    /// public key) exactly as Python's `fido2` writes it, so a row written
    /// by either SDK is read by the other.
    pub credential_data: Vec<u8>,
    /// Signature counter at the last successful assertion.
    pub sign_count: i32,
    /// User-supplied label (`"YubiKey 5"`).
    #[sea_orm(column_type = "String(StringLen::N(120))", nullable)]
    pub name: Option<String>,
    /// Comma-separated transport hints reported at registration.
    #[sea_orm(column_type = "String(StringLen::N(120))", nullable)]
    pub transports: Option<String>,
    /// Authenticator model identifier, hex. Informational only.
    #[sea_orm(column_type = "String(StringLen::N(32))", nullable)]
    pub aaguid: Option<String>,
    /// Whether the authenticator reported the credential as backed up
    /// (a synced passkey).
    pub backed_up: bool,
    /// Last successful assertion; `None` until the first.
    pub last_used_at: Option<ChronoDateTimeUtc>,
}

/// No relation: see [`Model`].
#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}
