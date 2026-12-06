//! The linked social-identity table: the port of
//! `BaseUserOAuthAccountModel` as `make_user_oauth_account_model` builds it
//! (`user_oauth_accounts`).
//!
//! One row per `(provider, subject)` the application has seen: the join
//! between a third-party identity (Google's `sub`, GitHub's `id`) and the
//! local user. A separate table lets the same person carry a Google, a
//! GitHub and a corporate OIDC login at once.

use sea_orm::entity::prelude::*;
use sea_orm::sea_query::{Index, IndexCreateStatement};

/// One third-party identity linked to a local user.
///
/// The two composite unique constraints of the Python model do not fit in
/// the entity (a `SeaORM` column takes one `unique_key`): create them with
/// [`unique_indexes`] next to the table. Without them two rows could claim
/// the same Google account, and a user could hold two links of one
/// provider.
#[crate::db::model(name = "UserOAuthAccountModel")]
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "user_oauth_accounts")]
pub struct Model {
    /// The user the identity is linked to. The foreign key (`ON DELETE
    /// CASCADE`) belongs to the migration, as in
    /// [`user_token_model`](super::user_token_model).
    #[sea_orm(indexed)]
    pub user_id: Uuid,
    /// Provider key as `OAuthUser::provider`
    /// reports it (`google`, `github`, `oidc:auth0`).
    #[sea_orm(indexed, column_type = "String(StringLen::N(64))")]
    pub provider: String,
    /// Stable per-provider user id. Opaque: compare, never parse.
    #[sea_orm(column_type = "String(StringLen::N(255))")]
    pub subject: String,
    /// E-mail the provider reported. Display only; not the login key.
    #[sea_orm(column_type = "String(StringLen::N(320))", nullable)]
    pub email: Option<String>,
    /// Whether the provider stated it verified the e-mail. `None` means it
    /// said nothing, which is not `false`.
    pub email_verified: Option<bool>,
    /// Display name the provider reported.
    #[sea_orm(column_type = "String(StringLen::N(200))", nullable)]
    pub name: Option<String>,
    /// Avatar URL the provider reported.
    #[sea_orm(column_type = "String(StringLen::N(1024))", nullable)]
    pub picture: Option<String>,
    /// Last time this link completed a login.
    pub last_login_at: Option<ChronoDateTimeUtc>,
}

/// No relation: see [`Model`].
#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

/// The two unique constraints of `BaseUserOAuthAccountModel.__table_args__`,
/// named as the Python metadata convention names them:
/// `uq_user_oauth_accounts_provider_subject` (one local user per identity)
/// and `uq_user_oauth_accounts_user_id_provider` (one link per provider per
/// user, which is what lets the unlink route name a single row).
#[must_use]
pub fn unique_indexes() -> Vec<IndexCreateStatement> {
    vec![
        Index::create()
            .name("uq_user_oauth_accounts_provider_subject")
            .table(Entity)
            .col(Column::Provider)
            .col(Column::Subject)
            .unique()
            .to_owned(),
        Index::create()
            .name("uq_user_oauth_accounts_user_id_provider")
            .table(Entity)
            .col(Column::UserId)
            .col(Column::Provider)
            .unique()
            .to_owned(),
    ]
}
