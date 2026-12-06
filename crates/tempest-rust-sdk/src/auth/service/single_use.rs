//! Single-use links: activation today, password reset and e-mail change
//! next. The port of `_issue_token`, `_mint_token`, `_store_token`,
//! `_issue_token_after_mail`, `_burn_pending_tokens`, `_consume_token`,
//! `peek_token` and `_lookup_token`.

use chrono::{DateTime, TimeDelta, Utc};
use sea_orm::sea_query::Expr;
use sea_orm::{ActiveModelTrait, ActiveValue, ColumnTrait, EntityTrait, QueryFilter};
use uuid::Uuid;

use super::session::AuthSession;
use super::{AuthUserModel, UserAuthService};
use crate::auth::exceptions::AuthExceptionArgs;
use crate::auth::opaque_token::hash_opaque_token;
use crate::core::BoxFuture;
use crate::db::UserTokenPurposeEnum;
use crate::db::user_token_model::{ActiveModel, Column, Entity, Model};
use crate::exceptions::AppError;

/// Random bytes behind every link and refresh token: Python's
/// `generate_opaque_token(48)`.
pub const OPAQUE_TOKEN_BYTES: usize = 48;

/// A link minted for one user: Python's `(plain, url, expires_at)`.
///
/// The plaintext lives here once; the table stores its digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssuedToken {
    /// The plaintext token.
    pub token: String,
    /// The URL template with the token substituted.
    pub url: String,
    /// When the token stops working.
    pub expires_at: DateTime<Utc>,
}

/// A minted token whose digest is not stored yet.
pub(super) struct MintedToken {
    pub(super) issued: IssuedToken,
    pub(super) digest: String,
}

impl<U: AuthUserModel> UserAuthService<U> {
    /// Draw a token and its URL, without storing anything: Python's
    /// `_mint_token`.
    pub(super) fn mint_token(&self, ttl_seconds: i64, url_template: &str) -> MintedToken {
        let (plain, digest): (String, String) = self.new_opaque_token(OPAQUE_TOKEN_BYTES);
        let expires_at: DateTime<Utc> = self.now() + TimeDelta::seconds(ttl_seconds);
        MintedToken {
            issued: IssuedToken {
                url: url_template.replace("{token}", &plain),
                token: plain,
                expires_at,
            },
            digest,
        }
    }

    /// Mint and store a single-use token for `user_id`: Python's
    /// `_issue_token`.
    ///
    /// `payload` is kept on the row (the mailed address, or the new e-mail
    /// of a change). With `AUTH_SINGLE_ACTIVE_TOKEN`, the user's pending
    /// tokens of the same purpose are burned first.
    ///
    /// # Errors
    ///
    /// A `500` on a database failure.
    pub async fn issue_token(
        &self,
        session: &mut AuthSession,
        user_id: Uuid,
        purpose: UserTokenPurposeEnum,
        ttl_seconds: i64,
        url_template: &str,
        payload: Option<String>,
    ) -> Result<IssuedToken, AppError> {
        let minted: MintedToken = self.mint_token(ttl_seconds, url_template);
        self.store_token(
            session,
            user_id,
            purpose,
            &minted.digest,
            minted.issued.expires_at,
            payload,
        )
        .await?;
        Ok(minted.issued)
    }

    /// Store the digest of a minted token: Python's `_store_token`.
    pub(super) async fn store_token(
        &self,
        session: &mut AuthSession,
        user_id: Uuid,
        purpose: UserTokenPurposeEnum,
        digest: &str,
        expires_at: DateTime<Utc>,
        payload: Option<String>,
    ) -> Result<(), AppError> {
        if self.auth_settings().auth_single_active_token {
            self.burn_pending_tokens(session, user_id, purpose).await?;
        }
        let record: ActiveModel = ActiveModel {
            id: ActiveValue::Set(self.new_id()),
            user_id: ActiveValue::Set(user_id),
            token_hash: ActiveValue::Set(digest.to_owned()),
            purpose: ActiveValue::Set(purpose.value().to_owned()),
            expires_at: ActiveValue::Set(expires_at),
            used_at: ActiveValue::Set(None),
            payload: ActiveValue::Set(payload),
            created_at: ActiveValue::Set(self.now()),
            updated_at: ActiveValue::Set(self.now()),
            ..Default::default()
        };
        record.insert(session.transaction().await?).await?;
        Ok(())
    }

    /// Mail the link first and store its digest only once the mail went:
    /// Python's `_issue_token_after_mail`.
    ///
    /// A refused send (`503 EMAIL_UNAVAILABLE`) is logged and answers
    /// `None`, so the caller replies as for an unknown address and no
    /// orphan token is left behind.
    ///
    /// # Errors
    ///
    /// Any other failure of `mail`, or of the database.
    #[expect(
        clippy::too_many_arguments,
        reason = "the keyword arguments of Python's _issue_token_after_mail"
    )]
    pub async fn issue_token_after_mail<'a, F>(
        &'a self,
        session: &mut AuthSession,
        user: &'a U::Model,
        purpose: UserTokenPurposeEnum,
        ttl_seconds: i64,
        url_template: &str,
        mail: F,
        payload: Option<String>,
    ) -> Result<Option<IssuedToken>, AppError>
    where
        F: FnOnce(&'a U::Model, IssuedToken) -> BoxFuture<'a, Result<(), AppError>>,
    {
        let minted: MintedToken = self.mint_token(ttl_seconds, url_template);
        if let Err(error) = mail(user, minted.issued.clone()).await {
            if error.code != "EMAIL_UNAVAILABLE" {
                return Err(error);
            }
            tracing::error!(
                auth_flow = purpose.value(),
                "Auth {} link could not be mailed; answered like an unknown address and stored no token",
                purpose.value()
            );
            return Ok(None);
        }
        self.store_token(
            session,
            super::user_id::<U>(user),
            purpose,
            &minted.digest,
            minted.issued.expires_at,
            payload,
        )
        .await?;
        Ok(Some(minted.issued))
    }

    /// Mark the user's pending tokens of `purpose` used: Python's
    /// `_burn_pending_tokens`.
    pub(super) async fn burn_pending_tokens(
        &self,
        session: &mut AuthSession,
        user_id: Uuid,
        purpose: UserTokenPurposeEnum,
    ) -> Result<(), AppError> {
        Entity::update_many()
            .col_expr(Column::UsedAt, Expr::value(self.now()))
            .col_expr(Column::UpdatedAt, Expr::value(self.now()))
            .filter(Column::UserId.eq(user_id))
            .filter(Column::Purpose.eq(purpose.value()))
            .filter(Column::UsedAt.is_null())
            .exec(session.transaction().await?)
            .await?;
        Ok(())
    }

    /// Spend a token in one conditional `UPDATE`, then read back: Python's
    /// `_consume_token`.
    ///
    /// Two concurrent requests with the same token cannot both win. On a
    /// miss the row is looked up to name the refusal.
    ///
    /// # Errors
    ///
    /// The `invalid_token` refusal (`401`): not recognized, already used,
    /// expired, or no longer valid.
    pub async fn consume_token(
        &self,
        session: &mut AuthSession,
        token: &str,
        purpose: UserTokenPurposeEnum,
    ) -> Result<Model, AppError> {
        let now: DateTime<Utc> = self.now();
        let digest: String = hash_opaque_token(token);
        let spent: u64 = Entity::update_many()
            .col_expr(Column::UsedAt, Expr::value(now))
            .col_expr(Column::UpdatedAt, Expr::value(now))
            .filter(Column::TokenHash.eq(digest.as_str()))
            .filter(Column::Purpose.eq(purpose.value()))
            .filter(Column::UsedAt.is_null())
            .filter(Column::ExpiresAt.gt(now))
            .exec(session.transaction().await?)
            .await?
            .rows_affected;
        if spent == 1
            && let Some(record) = Entity::find()
                .filter(Column::TokenHash.eq(digest.as_str()))
                .one(session.transaction().await?)
                .await?
        {
            return Ok(record);
        }
        self.lookup_token(session, token, purpose).await?;
        Err(self.invalid_token("token is no longer valid"))
    }

    /// The token row and its user, without spending it: Python's
    /// `peek_token`, for a page that shows a form before the submit.
    ///
    /// # Errors
    ///
    /// The `invalid_token` refusal, or `404` when the user is gone.
    pub async fn peek_token(
        &self,
        session: &mut AuthSession,
        token: &str,
        purpose: UserTokenPurposeEnum,
    ) -> Result<(Model, U::Model), AppError> {
        let record: Model = self.lookup_token(session, token, purpose).await?;
        let user: U::Model = self
            .find_user(session.transaction().await?, record.user_id)
            .await?
            .ok_or_else(|| {
                AppError::from(crate::exceptions::NotFoundException {
                    message: Some("user not found".to_owned()),
                    ..crate::exceptions::NotFoundException::default()
                })
            })?;
        Ok((record, user))
    }

    /// The live row of `token`, or the refusal that names why not:
    /// Python's `_lookup_token`.
    pub(super) async fn lookup_token(
        &self,
        session: &mut AuthSession,
        token: &str,
        purpose: UserTokenPurposeEnum,
    ) -> Result<Model, AppError> {
        let record: Option<Model> = Entity::find()
            .filter(Column::TokenHash.eq(hash_opaque_token(token)))
            .filter(Column::Purpose.eq(purpose.value()))
            .one(session.transaction().await?)
            .await?;
        let Some(record) = record else {
            return Err(self.invalid_token("token not recognized"));
        };
        if record.used_at.is_some() {
            return Err(self.invalid_token("token already used"));
        }
        if record.expires_at < self.now() {
            return Err(self.invalid_token("token expired"));
        }
        Ok(record)
    }

    /// The configured `invalid_token` refusal with `message`.
    pub(super) fn invalid_token(&self, message: &str) -> AppError {
        (self.exceptions().invalid_token)(AuthExceptionArgs::message(message))
    }
}
