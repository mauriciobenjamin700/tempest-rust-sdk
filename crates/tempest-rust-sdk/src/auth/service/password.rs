//! The password flows: reset by e-mailed link and change while logged in.
//! The port of `request_password_reset`, `confirm_password_reset`,
//! `change_password` and `_maybe_send_password_reset_email`.

use sea_orm::Value;
use uuid::Uuid;

use super::mail::LinkEmail;
use super::record::{user_email, user_hashed_password, user_id};
use super::session::AuthSession;
use super::signup::misuse;
use super::single_use::IssuedToken;
use super::{AuthUserModel, UserAuthService};
use crate::auth::schemas::PasswordResetToken;
use crate::db::UserTokenPurposeEnum;
use crate::db::user_token_model::Model as TokenModel;
use crate::exceptions::{AppError, UnauthorizedException};

impl<U: AuthUserModel> UserAuthService<U> {
    /// Refuse a re-entered password that does not match `user`'s: the
    /// check every flow that re-asks for the password runs first.
    ///
    /// # Errors
    ///
    /// `401 UNAUTHORIZED` `"current password is incorrect"`.
    pub fn verify_current_password(
        &self,
        user: &U::Model,
        current_password: &str,
    ) -> Result<(), AppError> {
        if self
            .passwords()
            .verify(current_password, &user_hashed_password::<U>(user))
        {
            return Ok(());
        }
        Err(UnauthorizedException {
            message: Some("current password is incorrect".to_owned()),
            ..UnauthorizedException::default()
        }
        .into())
    }

    /// Mail the reset link, unless it is returned instead: Python's
    /// `_maybe_send_password_reset_email`.
    ///
    /// # Errors
    ///
    /// A render failure, or the mailer's error for a send made now.
    pub async fn send_password_reset_email(
        &self,
        user: &U::Model,
        issued: &IssuedToken,
    ) -> Result<(), AppError> {
        let to: String = user_email::<U>(user);
        self.send_link_email(
            user,
            issued,
            LinkEmail {
                kind: "password_reset",
                template: &self.auth_settings().auth_password_reset_template,
                url_key: "reset_url",
                to: &to,
                context: serde_json::Map::new(),
            },
        )
        .await
    }

    /// Mail a one-shot reset link for `email`: Python's
    /// `request_password_reset`.
    ///
    /// `None` for an unknown or refusing account and for a send the mail
    /// server refused (no token is stored then, so an earlier link keeps
    /// working): the answer does not tell them apart. The token only when
    /// links are surfaced instead of mailed.
    ///
    /// # Errors
    ///
    /// The `503 INTEGRATION_DISABLED` of a link with nowhere to go, raised
    /// before the lookup.
    pub async fn request_password_reset(
        &self,
        session: &mut AuthSession,
        email: &str,
    ) -> Result<Option<PasswordResetToken>, AppError> {
        self.require_mail_delivery(true)?;
        let normalized: String = email.trim().to_lowercase();
        let Some(user) = self.find_user_by_email(session, &normalized).await? else {
            return Ok(None);
        };
        if self.email_link_refused(&user) {
            return Ok(None);
        }
        let settings = self.auth_settings();
        let issued: Option<IssuedToken> = self
            .issue_token_after_mail(
                session,
                &user,
                UserTokenPurposeEnum::PasswordReset,
                settings.auth_password_reset_ttl_seconds,
                &settings.auth_password_reset_url_template,
                |user: &U::Model, issued: IssuedToken| {
                    Box::pin(async move { self.send_password_reset_email(user, &issued).await })
                },
                None,
            )
            .await?;
        let Some(issued) = issued else {
            return Ok(None);
        };
        if settings.auth_return_token_in_response || self.email().is_none() {
            return Ok(Some(PasswordResetToken {
                user_id: user_id::<U>(&user),
                token: issued.token,
                url: issued.url,
                expires_at: issued.expires_at,
            }));
        }
        Ok(None)
    }

    /// Spend a reset token and replace the password: Python's
    /// `confirm_password_reset`.
    ///
    /// A reset is account recovery, so by default every passkey and every
    /// session of the user ends with it, in the same transaction
    /// ([`revoke_user_passkeys`](Self::revoke_user_passkeys), then
    /// [`revoke_user_sessions`](Self::revoke_user_sessions)). Access tokens
    /// already issued live until their TTL ends. `false` is the explicit
    /// opt-out, for a caller that ends them some other way.
    ///
    /// # Errors
    ///
    /// A password-policy `422` (checked before the token is spent); the
    /// `invalid_token` refusal (`401`), also for a token whose user is
    /// gone; `email_link_forbidden` (`403`, token burned and committed,
    /// password untouched).
    pub async fn confirm_password_reset(
        &self,
        session: &mut AuthSession,
        token: &str,
        new_password: &str,
        revoke_sessions: bool,
        revoke_passkeys: bool,
    ) -> Result<U::Model, AppError> {
        self.enforce_password_policy(new_password)?;
        let record: TokenModel = self
            .consume_token(session, token, UserTokenPurposeEnum::PasswordReset)
            .await?;
        let Some(user) = self
            .find_user(session.transaction().await?, record.user_id)
            .await?
        else {
            return Err(self.invalid_token("token references a missing user"));
        };
        if self.email_link_refused(&user) {
            self.refuse_email_link(session).await?;
        }
        self.set_password(session, record.user_id, new_password)
            .await?;
        if revoke_passkeys {
            self.revoke_user_passkeys(session, record.user_id).await?;
        }
        if revoke_sessions {
            self.revoke_user_sessions(session, record.user_id).await?;
        }
        self.get_user(session, record.user_id).await
    }

    /// Replace an authenticated user's password on proof of the current
    /// one: Python's `change_password`.
    ///
    /// By default every session of the user is revoked in the same
    /// transaction, the caller's own refresh token included; the bundled
    /// `POST /auth/password-change` issues a fresh pair afterwards.
    /// Passkeys are kept: this is not account recovery.
    ///
    /// An account with MFA goes through the router, which asks for the
    /// second factor through
    /// [`SecondFactor`](super::SecondFactor) before calling this; the
    /// service itself checks only the password, as Python's does.
    ///
    /// # Errors
    ///
    /// `401 UNAUTHORIZED` `"current password is incorrect"`, a
    /// password-policy `422`.
    pub async fn change_password(
        &self,
        session: &mut AuthSession,
        user: &U::Model,
        current_password: &str,
        new_password: &str,
        revoke_sessions: bool,
    ) -> Result<U::Model, AppError> {
        self.verify_current_password(user, current_password)?;
        self.enforce_password_policy(new_password)?;
        let id: Uuid = user_id::<U>(user);
        self.set_password(session, id, new_password).await?;
        if revoke_sessions {
            self.revoke_user_sessions(session, id).await?;
        }
        self.get_user(session, id).await
    }

    /// Hash `new_password` and write it to the user `id`.
    pub(super) async fn set_password(
        &self,
        session: &mut AuthSession,
        id: Uuid,
        new_password: &str,
    ) -> Result<U::Model, AppError> {
        let hashed: String = self
            .passwords()
            .hash(new_password)
            .map_err(|violation| misuse(&violation.message))?;
        let changes: Vec<(U::Column, Value)> = vec![(U::hashed_password_column(), hashed.into())];
        self.update_user(session, id, changes).await
    }
}
