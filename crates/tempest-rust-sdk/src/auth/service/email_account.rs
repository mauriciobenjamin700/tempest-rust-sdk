//! The e-mail flows of a known account: change while logged in, and
//! re-verification of the current address. The port of
//! `request_email_change`, `confirm_email_change`,
//! `request_email_verification`, `confirm_email_verification`,
//! `_maybe_send_email_change_email`,
//! `_maybe_send_email_verification_email` and
//! `_maybe_send_email_changed_notice`.

use sea_orm::Value;
use serde_json::{Map, Value as Json};
use uuid::Uuid;

use super::mail::LinkEmail;
use super::record::{user_email, user_id};
use super::session::AuthSession;
use super::single_use::IssuedToken;
use super::{AuthUserModel, UserAuthService};
use crate::auth::exceptions::AuthExceptionArgs;
use crate::auth::locale::auth_email_message;
use crate::auth::schemas::{EmailChangeToken, EmailVerificationToken};
use crate::db::UserTokenPurposeEnum;
use crate::db::user_token_model::Model as TokenModel;
use crate::exceptions::{AppError, Details, ValidationException};
use crate::settings::AuthLocale;

impl<U: AuthUserModel> UserAuthService<U> {
    /// Refuse a move to the address the account already has.
    pub(super) fn require_new_address(user: &U::Model, normalized: &str) -> Result<(), AppError> {
        if normalized == user_email::<U>(user) {
            return Err(ValidationException {
                message: Some("new email is the same as the current one".to_owned()),
                ..ValidationException::default()
            }
            .into());
        }
        Ok(())
    }

    /// Refuse a target address another account already uses.
    pub(super) async fn require_free_address(
        &self,
        session: &mut AuthSession,
        normalized: &str,
        user_id: Uuid,
    ) -> Result<(), AppError> {
        if !self.email_taken(session, normalized, Some(user_id)).await? {
            return Ok(());
        }
        let mut details: Details = Details::new();
        details.insert("email".to_owned(), Json::from(normalized));
        Err((self.exceptions().email_taken)(AuthExceptionArgs {
            message: Some("email already in use".to_owned()),
            details,
            ..AuthExceptionArgs::default()
        }))
    }

    /// Issue the `email_change` token of a move to `normalized`, mail its
    /// link to the new address, and return it when surfaced: the tail
    /// shared by `request_email_change` and `request_email_recovery`.
    pub(super) async fn stage_email_change(
        &self,
        session: &mut AuthSession,
        user: &U::Model,
        normalized: String,
    ) -> Result<Option<EmailChangeToken>, AppError> {
        let id: Uuid = user_id::<U>(user);
        let settings = self.auth_settings();
        let issued: IssuedToken = self
            .issue_token(
                session,
                id,
                UserTokenPurposeEnum::EmailChange,
                settings.auth_email_change_ttl_seconds,
                &settings.auth_email_change_url_template,
                Some(normalized.clone()),
            )
            .await?;
        self.send_email_change_email(user, &normalized, &issued)
            .await?;
        if settings.auth_return_token_in_response || self.email().is_none() {
            return Ok(Some(EmailChangeToken {
                user_id: id,
                new_email: normalized,
                token: issued.token,
                url: issued.url,
                expires_at: issued.expires_at,
            }));
        }
        Ok(None)
    }

    /// Mail the confirmation link to the **new** address: Python's
    /// `_maybe_send_email_change_email`.
    ///
    /// # Errors
    ///
    /// A render failure, or the mailer's error for a send made now.
    pub async fn send_email_change_email(
        &self,
        user: &U::Model,
        new_email: &str,
        issued: &IssuedToken,
    ) -> Result<(), AppError> {
        let mut context: Map<String, Json> = Map::new();
        context.insert("new_email".to_owned(), Json::from(new_email));
        self.send_link_email(
            user,
            issued,
            LinkEmail {
                kind: "email_change",
                template: &self.auth_settings().auth_email_change_template,
                url_key: "confirm_url",
                to: new_email,
                context,
            },
        )
        .await
    }

    /// Mail the re-verification link to the current address: Python's
    /// `_maybe_send_email_verification_email`.
    ///
    /// # Errors
    ///
    /// A render failure, or the mailer's error for a send made now.
    pub async fn send_email_verification_email(
        &self,
        user: &U::Model,
        issued: &IssuedToken,
    ) -> Result<(), AppError> {
        let to: String = user_email::<U>(user);
        self.send_link_email(
            user,
            issued,
            LinkEmail {
                kind: "email_verification",
                template: &self.auth_settings().auth_email_verification_template,
                url_key: "verify_url",
                to: &to,
                context: Map::new(),
            },
        )
        .await
    }

    /// Alert the **old** address once a change is confirmed: Python's
    /// `_maybe_send_email_changed_notice`.
    ///
    /// Skipped without a mailer or with `AUTH_EMAIL_CHANGE_NOTIFY_OLD`
    /// off. Not gated by `AUTH_RETURN_TOKEN_IN_RESPONSE`: the notice
    /// carries no link.
    ///
    /// # Errors
    ///
    /// A render failure, or the mailer's error for a send made now.
    pub async fn send_email_changed_notice(
        &self,
        user: &U::Model,
        old_email: &str,
        new_email: &str,
    ) -> Result<(), AppError> {
        if self.email().is_none() || !self.auth_settings().auth_email_change_notify_old {
            return Ok(());
        }
        let locale: AuthLocale = self.user_locale(user);
        let mut context: Map<String, Json> = Map::new();
        context.insert("user".to_owned(), self.user_context(user));
        context.insert("old_email".to_owned(), Json::from(old_email));
        context.insert("new_email".to_owned(), Json::from(new_email));
        let html: String = self.render_email(
            &self.auth_settings().auth_email_changed_notice_template,
            context,
            locale,
        )?;
        let subject: &str =
            auth_email_message(locale, "email_changed_notice_subject").unwrap_or_default();
        let body: String = auth_email_message(locale, "email_changed_notice_body")
            .unwrap_or_default()
            .replace("{new_email}", new_email);
        self.send_email("email_changed_notice", old_email, subject, &body, &html)
            .await
    }

    /// Stage a move to `new_email` for an authenticated user: Python's
    /// `request_email_change`.
    ///
    /// The `email_change` token carries the new address; the account keeps
    /// its address until [`confirm_email_change`](Self::confirm_email_change)
    /// spends it. The link goes to the new address.
    ///
    /// # Errors
    ///
    /// The `503 INTEGRATION_DISABLED` of a link with nowhere to go;
    /// `401` `"current password is incorrect"`; `422` for the current
    /// address; `email_taken` (`409`); the mailer's `503 EMAIL_UNAVAILABLE`
    /// (the token row is written but not committed: the router's rollback
    /// drops it).
    pub async fn request_email_change(
        &self,
        session: &mut AuthSession,
        user: &U::Model,
        current_password: &str,
        new_email: &str,
    ) -> Result<Option<EmailChangeToken>, AppError> {
        self.require_mail_delivery(true)?;
        self.verify_current_password(user, current_password)?;
        let normalized: String = new_email.trim().to_lowercase();
        Self::require_new_address(user, &normalized)?;
        self.require_free_address(session, &normalized, user_id::<U>(user))
            .await?;
        self.stage_email_change(session, user, normalized).await
    }

    /// Spend an `email_change` token and move the account to its address:
    /// Python's `confirm_email_change`.
    ///
    /// `email_verified_at` follows the new address: stamped when links
    /// reach their holder only by mail, cleared otherwise. The address is
    /// where a password reset goes, so by default every session of the
    /// user is revoked in the same transaction. With
    /// `AUTH_EMAIL_CHANGE_NOTIFY_OLD` the old address is told.
    ///
    /// # Errors
    ///
    /// With `AUTH_EMAIL_CHANGE_NOTIFY_OLD`, `503 INTEGRATION_DISABLED`
    /// before the token is spent; the `invalid_token` refusal (`401`), also
    /// for a token without address or whose user is gone; `email_taken`
    /// (`409`) when the address was taken meanwhile; the mailer's
    /// `503 EMAIL_UNAVAILABLE` for the notice, with the change uncommitted.
    pub async fn confirm_email_change(
        &self,
        session: &mut AuthSession,
        token: &str,
        revoke_sessions: bool,
    ) -> Result<U::Model, AppError> {
        if self.auth_settings().auth_email_change_notify_old {
            self.require_mail_delivery(false)?;
        }
        let record: TokenModel = self
            .consume_token(session, token, UserTokenPurposeEnum::EmailChange)
            .await?;
        let new_email: String = record
            .payload
            .as_deref()
            .unwrap_or_default()
            .trim()
            .to_lowercase();
        if new_email.is_empty() {
            return Err(self.invalid_token("email-change token has no target address"));
        }
        let Some(user) = self
            .find_user(session.transaction().await?, record.user_id)
            .await?
        else {
            return Err(self.invalid_token("token references a missing user"));
        };
        self.require_free_address(session, &new_email, record.user_id)
            .await?;
        let old_email: String = user_email::<U>(&user);
        let mut changes: Vec<(U::Column, Value)> =
            vec![(U::email_column(), new_email.as_str().into())];
        if self.links_prove_mailbox() {
            changes.push((U::email_verified_at_column(), self.now().into()));
        }
        self.update_user(session, record.user_id, changes).await?;
        if revoke_sessions {
            self.revoke_user_sessions(session, record.user_id).await?;
        }
        let user: U::Model = self.get_user(session, record.user_id).await?;
        self.send_email_changed_notice(&user, &old_email, &new_email)
            .await?;
        Ok(user)
    }

    /// Mail a link that proves the **current** address: Python's
    /// `request_email_verification`.
    ///
    /// # Errors
    ///
    /// The `503 INTEGRATION_DISABLED` of a link with nowhere to go; the
    /// mailer's `503 EMAIL_UNAVAILABLE`, with the token uncommitted.
    pub async fn request_email_verification(
        &self,
        session: &mut AuthSession,
        user: &U::Model,
    ) -> Result<Option<EmailVerificationToken>, AppError> {
        self.require_mail_delivery(true)?;
        let id: Uuid = user_id::<U>(user);
        let settings = self.auth_settings();
        let issued: IssuedToken = self
            .issue_token(
                session,
                id,
                UserTokenPurposeEnum::EmailVerification,
                settings.auth_email_verification_ttl_seconds,
                &settings.auth_email_verification_url_template,
                self.mailed_address(user),
            )
            .await?;
        self.send_email_verification_email(user, &issued).await?;
        if settings.auth_return_token_in_response || self.email().is_none() {
            return Ok(Some(EmailVerificationToken {
                user_id: id,
                token: issued.token,
                url: issued.url,
                expires_at: issued.expires_at,
            }));
        }
        Ok(None)
    }

    /// Spend an `email_verification` token and mark the account active:
    /// Python's `confirm_email_verification`.
    ///
    /// `email_verified_at` is stamped only when the link was mailed to the
    /// address the account still has, and links still travel only by mail.
    ///
    /// # Errors
    ///
    /// The `invalid_token` refusal (`401`), also for a token whose user is
    /// gone.
    pub async fn confirm_email_verification(
        &self,
        session: &mut AuthSession,
        token: &str,
    ) -> Result<U::Model, AppError> {
        let record: TokenModel = self
            .consume_token(session, token, UserTokenPurposeEnum::EmailVerification)
            .await?;
        let Some(user) = self
            .find_user(session.transaction().await?, record.user_id)
            .await?
        else {
            return Err(self.invalid_token("token references a missing user"));
        };
        let mut changes: Vec<(U::Column, Value)> = vec![(U::is_active_column(), true.into())];
        if self.proves_email(&user, &record) {
            changes.push((U::email_verified_at_column(), self.now().into()));
        }
        self.update_user(session, record.user_id, changes).await
    }
}
