//! The single-use link table: the port of `BaseUserTokenModel` as
//! `make_user_token_model` builds it (`user_tokens`).

use sea_orm::entity::prelude::*;

/// What a single-use token authorizes: the Python
/// `UserTokenPurposeEnum`, stored as its value in `purpose`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UserTokenPurposeEnum {
    /// `activation`: turns `is_active` on.
    Activation,
    /// `password_reset`: replaces the password.
    PasswordReset,
    /// `email_verification`: proves the current address.
    EmailVerification,
    /// `email_change`: moves the account to the address in `payload`.
    EmailChange,
}

impl UserTokenPurposeEnum {
    /// The value stored in the `purpose` column.
    #[must_use]
    pub const fn value(self) -> &'static str {
        match self {
            Self::Activation => "activation",
            Self::PasswordReset => "password_reset",
            Self::EmailVerification => "email_verification",
            Self::EmailChange => "email_change",
        }
    }
}

/// One single-use token, stored as its SHA-256 digest.
///
/// `user_id` references the user table. The foreign key (`ON DELETE
/// CASCADE` in Python) belongs to the migration that creates the table:
/// the entity carries no relation, so it does not depend on the service's
/// user entity.
#[crate::db::model(name = "UserTokenModel")]
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "user_tokens")]
pub struct Model {
    /// The user the token belongs to.
    #[sea_orm(indexed)]
    pub user_id: Uuid,
    /// SHA-256 hex digest of the plaintext token.
    #[sea_orm(unique, indexed)]
    pub token_hash: String,
    /// What the token authorizes: a [`UserTokenPurposeEnum`] value.
    #[sea_orm(indexed)]
    pub purpose: String,
    /// When the token stops working.
    pub expires_at: ChronoDateTimeUtc,
    /// When the token was redeemed, or superseded by a newer one.
    pub used_at: Option<ChronoDateTimeUtc>,
    /// Flow context: the mailed address, or the pending new e-mail.
    pub payload: Option<String>,
}

/// No relation: see [`Model`].
#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}
