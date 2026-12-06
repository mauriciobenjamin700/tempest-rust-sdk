//! The opaque refresh-token table: the port of
//! `BaseUserRefreshTokenModel` as `make_user_refresh_token_model` builds it
//! (`user_refresh_tokens`).

use sea_orm::entity::prelude::*;

/// One opaque refresh token, stored as its SHA-256 digest.
///
/// Tokens of one login share a `family_id`: rotation adds a child to the
/// family, and replaying a spent token revokes all of it. The foreign key
/// to the user table belongs to the migration, as in
/// [`user_token_model`](super::user_token_model).
#[crate::db::model(name = "UserRefreshTokenModel", secret_columns = ["token_hash"])]
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "user_refresh_tokens")]
pub struct Model {
    /// The user the token belongs to.
    #[sea_orm(indexed)]
    pub user_id: Uuid,
    /// SHA-256 hex digest of the plaintext token.
    #[sea_orm(unique, indexed)]
    pub token_hash: String,
    /// The rotation lineage: reuse detection and logout act on it.
    #[sea_orm(indexed)]
    pub family_id: Uuid,
    /// When the token stops working.
    pub expires_at: ChronoDateTimeUtc,
    /// When the token was rotated (single use).
    pub used_at: Option<ChronoDateTimeUtc>,
    /// When the token was revoked (logout, reuse).
    pub revoked_at: Option<ChronoDateTimeUtc>,
    /// The RFC 8176 methods the family was opened with, space separated.
    pub amr: Option<String>,
}

/// No relation: see [`Model`].
#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}
