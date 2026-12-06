//! The MFA recovery-code table: the port of `BaseUserRecoveryCodeModel` as
//! `make_user_recovery_code_model` builds it (`user_recovery_codes`).
//!
//! Only the table: the codes are minted and spent by the MFA flow.

use sea_orm::entity::prelude::*;

/// One single-use MFA recovery code, stored as its SHA-256 digest.
#[crate::db::model(name = "UserRecoveryCodeModel", secret_columns = ["code_hash"])]
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "user_recovery_codes")]
pub struct Model {
    /// The user the code belongs to.
    #[sea_orm(indexed)]
    pub user_id: Uuid,
    /// SHA-256 hex digest of the plaintext code.
    #[sea_orm(unique, indexed)]
    pub code_hash: String,
    /// When the code was spent.
    pub used_at: Option<ChronoDateTimeUtc>,
}

/// No relation: see [`Model`].
#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}
