//! The session tokens: the JWT pair, the opaque refresh tokens rotated by
//! family with reuse detection, and revocation. The port of
//! `issue_jwt_pair`, `_encode_access`, `_encode_refresh`,
//! `issue_token_pair`, `refresh_tokens`, `revoke_refresh_token`,
//! `revoke_user_sessions`, `revoke_user_passkeys` and the
//! `_*_refresh_record` / `_revoke_*family` helpers.

use chrono::{DateTime, TimeDelta, Utc};
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ActiveValue, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter,
};
use serde_json::{Map, Value};
use uuid::Uuid;

use super::record::{user_email, user_id};
use super::session::AuthSession;
use super::single_use::OPAQUE_TOKEN_BYTES;
use super::{AuthUserModel, SessionRevoker, UserAuthService};
use crate::auth::exceptions::invalid_token_error;
use crate::auth::opaque_token::hash_opaque_token;
use crate::auth::token_types::{
    ACCESS_TOKEN_TYPE, AMR_CLAIM, PASSWORD_AMR, REFRESH_TOKEN_TYPE, token_amr,
};
use crate::db::user_refresh_token_model::{ActiveModel, Column, Entity, Model};
use crate::exceptions::AppError;

/// Revoke every live refresh token of `user_id` and return how many:
/// Python's module-level `revoke_user_refresh_tokens`.
///
/// Rows already revoked are left alone, so a second call reports `0`. The
/// update runs on `connection` and is not committed: the caller owns the
/// transaction.
///
/// # Errors
///
/// A `500` on a database failure.
pub async fn revoke_user_refresh_tokens<C: ConnectionTrait>(
    connection: &C,
    user_id: Uuid,
    now: DateTime<Utc>,
) -> Result<u64, AppError> {
    let result = Entity::update_many()
        .col_expr(Column::RevokedAt, Expr::value(now))
        .col_expr(Column::UpdatedAt, Expr::value(now))
        .filter(Column::UserId.eq(user_id))
        .filter(Column::RevokedAt.is_null())
        .exec(connection)
        .await?;
    Ok(result.rows_affected)
}

/// Python's truthiness of a JSON claim.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|float| float != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(fields) => !fields.is_empty(),
    }
}

/// The `amr` claim of a pair, `None` for the legacy pair without one.
fn amr_methods(amr: Option<&[String]>) -> Option<Vec<String>> {
    amr.map(<[String]>::to_vec)
}

impl<U: AuthUserModel> UserAuthService<U> {
    fn encode(&self, mut claims: Map<String, Value>, amr: Option<&[String]>, ttl: i64) -> String {
        if let Some(methods) = amr_methods(amr) {
            claims.insert(AMR_CLAIM.to_owned(), Value::from(methods));
        }
        self.jwt()
            .encode_at(&claims, Some(TimeDelta::seconds(ttl)), self.now())
    }

    /// The access JWT of `user`: Python's `_encode_access`.
    #[must_use]
    pub fn encode_access(&self, user: &U::Model, amr: Option<&[String]>) -> String {
        let mut claims: Map<String, Value> = Map::new();
        claims.insert(
            "sub".to_owned(),
            Value::from(user_id::<U>(user).to_string()),
        );
        claims.insert("email".to_owned(), Value::from(user_email::<U>(user)));
        claims.insert("typ".to_owned(), Value::from(ACCESS_TOKEN_TYPE));
        self.encode(claims, amr, self.jwt_settings().jwt_access_ttl_seconds)
    }

    /// The stateless refresh JWT of `user`: Python's `_encode_refresh`.
    #[must_use]
    pub fn encode_refresh(&self, user: &U::Model, amr: Option<&[String]>) -> String {
        let mut claims: Map<String, Value> = Map::new();
        claims.insert(
            "sub".to_owned(),
            Value::from(user_id::<U>(user).to_string()),
        );
        claims.insert("refresh".to_owned(), Value::Bool(true));
        claims.insert("typ".to_owned(), Value::from(REFRESH_TOKEN_TYPE));
        self.encode(claims, amr, self.jwt_settings().jwt_refresh_ttl_seconds)
    }

    /// `(access, refresh)` as two JWTs, nothing stored: Python's
    /// `issue_jwt_pair`.
    #[must_use]
    pub fn issue_jwt_pair(&self, user: &U::Model, amr: Option<&[String]>) -> (String, String) {
        (
            self.encode_access(user, amr),
            self.encode_refresh(user, amr),
        )
    }

    /// The password `amr` of a plain login, `["pwd"]`.
    #[must_use]
    pub fn password_amr() -> Vec<String> {
        PASSWORD_AMR
            .iter()
            .map(|method| (*method).to_owned())
            .collect()
    }

    /// `(access, refresh)` for `user`: Python's `issue_token_pair`.
    ///
    /// With DB-backed refresh tokens the refresh is an opaque token stored
    /// as a digest, in `family_id` (a new family when `None`); otherwise a
    /// JWT. `amr` is stamped on both, and kept on the row so a rotation
    /// carries it.
    ///
    /// # Errors
    ///
    /// A `500` on a database failure.
    pub async fn issue_token_pair(
        &self,
        session: &mut AuthSession,
        user: &U::Model,
        family_id: Option<Uuid>,
        amr: Option<&[String]>,
    ) -> Result<(String, String), AppError> {
        let access: String = self.encode_access(user, amr);
        if !self.refresh_tokens_enabled() {
            return Ok((access, self.encode_refresh(user, amr)));
        }
        let refresh: String = self
            .issue_refresh_record(session, user_id::<U>(user), family_id, amr)
            .await?;
        Ok((access, refresh))
    }

    async fn issue_refresh_record(
        &self,
        session: &mut AuthSession,
        user_id: Uuid,
        family_id: Option<Uuid>,
        amr: Option<&[String]>,
    ) -> Result<String, AppError> {
        let (plain, digest): (String, String) = self.new_opaque_token(OPAQUE_TOKEN_BYTES);
        let family_id: Uuid = family_id.unwrap_or_else(|| self.new_id());
        let expires_at: DateTime<Utc> =
            self.now() + TimeDelta::seconds(self.jwt_settings().jwt_refresh_ttl_seconds);
        let joined: Option<String> = amr
            .filter(|methods| !methods.is_empty())
            .map(|methods| methods.join(" "));
        let record: ActiveModel = ActiveModel {
            id: ActiveValue::Set(self.new_id()),
            user_id: ActiveValue::Set(user_id),
            token_hash: ActiveValue::Set(digest),
            family_id: ActiveValue::Set(family_id),
            expires_at: ActiveValue::Set(expires_at),
            used_at: ActiveValue::Set(None),
            revoked_at: ActiveValue::Set(None),
            amr: ActiveValue::Set(joined),
            created_at: ActiveValue::Set(self.now()),
            updated_at: ActiveValue::Set(self.now()),
            ..Default::default()
        };
        record.insert(session.transaction().await?).await?;
        Ok(plain)
    }

    /// Exchange a refresh token for a new pair: Python's `refresh_tokens`.
    ///
    /// Stateless: the JWT is verified and must be a refresh token. DB-backed:
    /// the row is spent in one conditional update and the new token joins
    /// its family; presenting a spent token revokes the whole family
    /// (committed before the `401`), the rotation's theft signal.
    ///
    /// # Errors
    ///
    /// `401 INVALID_TOKEN` with the reason, `404` for a gone user, the
    /// inactive-account `403`.
    pub async fn refresh_tokens(
        &self,
        session: &mut AuthSession,
        refresh_token: &str,
    ) -> Result<(U::Model, String, String), AppError> {
        if !self.refresh_tokens_enabled() {
            let claims: Map<String, Value> = self.jwt().decode(refresh_token)?;
            let is_refresh: bool = claims.get("refresh") == Some(&Value::Bool(true))
                || claims.get("typ").and_then(Value::as_str) == Some(REFRESH_TOKEN_TYPE);
            if !is_refresh {
                return Err(invalid_token_error("not a refresh token"));
            }
            let Some(subject) = claims.get("sub").filter(|subject| truthy(subject)) else {
                return Err(invalid_token_error("refresh token missing subject"));
            };
            let subject: String = subject
                .as_str()
                .map_or_else(|| subject.to_string(), str::to_owned);
            let Ok(id) = Uuid::parse_str(&subject) else {
                return Err(crate::exceptions::NotFoundException {
                    message: Some("User not found".to_owned()),
                    ..crate::exceptions::NotFoundException::default()
                }
                .into());
            };
            let user: U::Model = self.get_user(session, id).await?;
            let user: U::Model = self.require_active_user(user)?;
            let amr: Option<Vec<String>> = token_amr(&claims);
            let (access, refresh): (String, String) = self.issue_jwt_pair(&user, amr.as_deref());
            return Ok((user, access, refresh));
        }
        let record: Model = self.spend_refresh_record(session, refresh_token).await?;
        let family_amr: Option<Vec<String>> = record
            .amr
            .as_deref()
            .filter(|amr| !amr.is_empty())
            .map(|amr| amr.split_whitespace().map(str::to_owned).collect());
        let user: U::Model = self.get_user(session, record.user_id).await?;
        let user: U::Model = self.require_active_user(user)?;
        let (access, refresh): (String, String) = self
            .issue_token_pair(
                session,
                &user,
                Some(record.family_id),
                family_amr.as_deref(),
            )
            .await?;
        Ok((user, access, refresh))
    }

    async fn spend_refresh_record(
        &self,
        session: &mut AuthSession,
        token: &str,
    ) -> Result<Model, AppError> {
        let now: DateTime<Utc> = self.now();
        let digest: String = hash_opaque_token(token);
        let spent: u64 = Entity::update_many()
            .col_expr(Column::UsedAt, Expr::value(now))
            .col_expr(Column::UpdatedAt, Expr::value(now))
            .filter(Column::TokenHash.eq(digest.as_str()))
            .filter(Column::UsedAt.is_null())
            .filter(Column::RevokedAt.is_null())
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
        let live: Model = self.lookup_refresh_record(session, token).await?;
        self.revoke_reused_family(session, live.family_id).await?;
        Err(invalid_token_error("refresh token reuse detected"))
    }

    async fn lookup_refresh_record(
        &self,
        session: &mut AuthSession,
        token: &str,
    ) -> Result<Model, AppError> {
        let record: Option<Model> = Entity::find()
            .filter(Column::TokenHash.eq(hash_opaque_token(token)))
            .one(session.transaction().await?)
            .await?;
        let Some(record) = record else {
            return Err(invalid_token_error("refresh token not recognized"));
        };
        if record.revoked_at.is_some() {
            return Err(invalid_token_error("refresh token revoked"));
        }
        if record.used_at.is_some() {
            self.revoke_reused_family(session, record.family_id).await?;
            return Err(invalid_token_error("refresh token reuse detected"));
        }
        if record.expires_at < self.now() {
            return Err(invalid_token_error("refresh token expired"));
        }
        Ok(record)
    }

    async fn revoke_reused_family(
        &self,
        session: &mut AuthSession,
        family_id: Uuid,
    ) -> Result<(), AppError> {
        session.rollback().await?;
        self.revoke_family(session, family_id).await?;
        session.commit().await
    }

    async fn revoke_family(
        &self,
        session: &mut AuthSession,
        family_id: Uuid,
    ) -> Result<(), AppError> {
        Entity::update_many()
            .col_expr(Column::RevokedAt, Expr::value(self.now()))
            .col_expr(Column::UpdatedAt, Expr::value(self.now()))
            .filter(Column::FamilyId.eq(family_id))
            .filter(Column::RevokedAt.is_null())
            .exec(session.transaction().await?)
            .await?;
        Ok(())
    }

    /// Revoke the family of `refresh_token`, or every session of its user:
    /// Python's `revoke_refresh_token`, behind `POST /auth/logout`.
    ///
    /// A no-op for stateless refresh tokens and for an unknown token.
    ///
    /// # Errors
    ///
    /// A `500` on a database failure.
    pub async fn revoke_refresh_token(
        &self,
        session: &mut AuthSession,
        refresh_token: &str,
        all_sessions: bool,
    ) -> Result<(), AppError> {
        if !self.refresh_tokens_enabled() {
            return Ok(());
        }
        let record: Option<Model> = Entity::find()
            .filter(Column::TokenHash.eq(hash_opaque_token(refresh_token)))
            .one(session.transaction().await?)
            .await?;
        let Some(record) = record else {
            return Ok(());
        };
        if all_sessions {
            revoke_user_refresh_tokens(session.transaction().await?, record.user_id, self.now())
                .await?;
        } else {
            self.revoke_family(session, record.family_id).await?;
        }
        Ok(())
    }

    /// End every session of `user_id`: the refresh rows, then each
    /// registered revoker. Python's `revoke_user_sessions`.
    ///
    /// # Errors
    ///
    /// A `500` on a database failure, or a revoker's error.
    pub async fn revoke_user_sessions(
        &self,
        session: &mut AuthSession,
        user_id: Uuid,
    ) -> Result<u64, AppError> {
        let mut revoked: u64 = if self.refresh_tokens_enabled() {
            revoke_user_refresh_tokens(session.transaction().await?, user_id, self.now()).await?
        } else {
            0
        };
        let revokers: Vec<SessionRevoker> = self.session_revokers();
        for revoker in revokers {
            revoked += revoker(user_id).await?;
        }
        Ok(revoked)
    }

    /// Delete every passkey of `user_id`: the credential rows, then each
    /// registered revoker. Python's `revoke_user_passkeys`.
    ///
    /// The rows go in `session`, so a rollback brings them back; `0` from
    /// the table until
    /// [`webauthn_credentials`](super::UserAuthServiceOptions) is on.
    ///
    /// # Errors
    ///
    /// A `500` on a database failure, or a revoker's error.
    pub async fn revoke_user_passkeys(
        &self,
        session: &mut AuthSession,
        user_id: Uuid,
    ) -> Result<u64, AppError> {
        #[cfg(feature = "webauthn")]
        let mut revoked: u64 = if self.webauthn_credentials_enabled() {
            use crate::db::user_webauthn_credential_model::{
                Column as CredentialColumn, Entity as Credential,
            };
            Credential::delete_many()
                .filter(CredentialColumn::UserId.eq(user_id))
                .exec(session.transaction().await?)
                .await?
                .rows_affected
        } else {
            0
        };
        #[cfg(not(feature = "webauthn"))]
        let mut revoked: u64 = {
            let _ = &session;
            0
        };
        let revokers: Vec<SessionRevoker> = self.passkey_revokers();
        for revoker in revokers {
            revoked += revoker(user_id).await?;
        }
        Ok(revoked)
    }
}
