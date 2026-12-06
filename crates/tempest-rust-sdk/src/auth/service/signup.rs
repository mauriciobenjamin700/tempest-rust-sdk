//! Creating accounts, activating them and logging in: the port of
//! `signup`, `admin_create_user`, `admin_set_password`, `_insert_user`,
//! `signup_column_names`, `signup_protected_fields`,
//! `_check_signup_fields`, `_signup_integrity_error`, `activate`,
//! `request_activation`, `login` and `_record_email_proof`.

use std::collections::BTreeSet;

use sea_orm::{ActiveModelTrait, ColumnTrait, DbErr, IdenStatic, Iterable, Value};
use serde_json::{Map, Value as Json};
use uuid::Uuid;

use super::integrity::{IntegrityFailure, Violation, parse_integrity_error};
use super::record::{column_named, user_email, user_hashed_password, user_id, user_is_active};
use super::session::AuthSession;
use super::single_use::IssuedToken;
use super::{AuthUserModel, UserAuthService};
use crate::auth::exceptions::AuthExceptionArgs;
use crate::auth::schemas::{ActivationToken, ActivationWithheld, SignupActivation};
use crate::db::UserTokenPurposeEnum;
use crate::db::user_token_model::Model as TokenModel;
use crate::db::values::bind;
use crate::exceptions::{AppError, ConflictException, Details};

/// User columns `signup(fields)` refuses to set: Python's
/// `SIGNUP_PROTECTED_FIELDS`.
pub const SIGNUP_PROTECTED_FIELDS: &[&str] = &[
    "id",
    "email",
    "hashed_password",
    "is_active",
    "is_admin",
    "email_verified_at",
    "totp_secret",
    "totp_enabled_at",
    "totp_last_step",
    "last_login_at",
    "created_at",
    "updated_at",
    "deleted_at",
    "created_by",
    "updated_by",
];

/// What `_insert_user` takes beyond the session.
pub(super) struct NewUser<'a> {
    pub(super) email: &'a str,
    pub(super) password: &'a str,
    pub(super) name: Option<&'a str>,
    pub(super) fields: &'a Map<String, Json>,
    pub(super) is_active: bool,
    pub(super) is_admin: bool,
    /// Stamp `email_verified_at` at insert: the provider of a social login
    /// stated it verified the address.
    pub(super) email_verified: bool,
}

/// A programming error Python raises as `ValueError`: logged, `500`.
pub(super) fn misuse(message: &str) -> AppError {
    tracing::error!("{message}");
    AppError::default()
}

impl<U: AuthUserModel> UserAuthService<U> {
    /// The user columns a signup may fill: every column of `U` but the
    /// protected ones. Python's `signup_column_names`.
    #[must_use]
    pub fn signup_column_names(&self) -> BTreeSet<String> {
        let protected: BTreeSet<String> = self.signup_protected_fields();
        U::Column::iter()
            .map(|column| column.as_str().to_owned())
            .filter(|name| !protected.contains(name))
            .collect()
    }

    /// [`SIGNUP_PROTECTED_FIELDS`] plus the model's secret columns:
    /// Python's `signup_protected_fields`.
    #[must_use]
    pub fn signup_protected_fields(&self) -> BTreeSet<String> {
        SIGNUP_PROTECTED_FIELDS
            .iter()
            .chain(U::SECRET_COLUMNS)
            .map(|name| (*name).to_owned())
            .collect()
    }

    fn check_signup_fields(&self, fields: &Map<String, Json>) -> Result<(), AppError> {
        let protected: Vec<&str> = {
            let protected_fields: BTreeSet<String> = self.signup_protected_fields();
            let mut names: Vec<&str> = fields
                .keys()
                .filter(|key| protected_fields.contains(*key))
                .map(String::as_str)
                .collect();
            names.sort_unstable();
            names
        };
        if !protected.is_empty() {
            return Err(misuse(&format!(
                "signup(fields=...) cannot set protected columns: {protected:?}"
            )));
        }
        let columns: BTreeSet<String> = self.signup_column_names();
        let mut unknown: Vec<&str> = fields
            .keys()
            .filter(|key| !columns.contains(*key))
            .map(String::as_str)
            .collect();
        unknown.sort_unstable();
        if !unknown.is_empty() {
            return Err(misuse(&format!(
                "signup(fields=...) keys are not columns of {}: {unknown:?}",
                U::MODEL_NAME
            )));
        }
        Ok(())
    }

    fn signup_integrity_error(&self, error: DbErr) -> AppError {
        let Some(failure) = parse_integrity_error(&error) else {
            return error.into();
        };
        let IntegrityFailure {
            kind,
            ref columns,
            ref constraint,
        } = failure;
        let column: Option<String> = failure.column().map(str::to_owned);
        if kind == Violation::NotNull {
            return misuse(&format!(
                "signup could not insert {}: column {:?} is NOT NULL and got no value; pass it in signup(fields=...) or give the column a default",
                U::MODEL_NAME,
                column.as_deref().unwrap_or("None")
            ));
        }
        let mut details: Details = Details::new();
        details.insert("columns".to_owned(), Json::from(columns.clone()));
        details.insert(
            "constraint".to_owned(),
            constraint.clone().map_or(Json::Null, Json::from),
        );
        let message: String = column.as_ref().map_or_else(
            || "account already exists".to_owned(),
            |column| format!("{column} already in use"),
        );
        let args: AuthExceptionArgs = AuthExceptionArgs {
            message: Some(message),
            details,
            field: column.clone(),
            ..AuthExceptionArgs::default()
        };
        if column.as_deref() == Some("email") {
            return (self.exceptions().email_taken)(args);
        }
        args.apply(ConflictException::default().into())
    }

    pub(super) async fn insert_user(
        &self,
        session: &mut AuthSession,
        new: NewUser<'_>,
    ) -> Result<U::Model, AppError> {
        self.check_signup_fields(new.fields)?;
        self.enforce_password_policy(new.password)?;
        let normalized: String = new.email.trim().to_lowercase();
        if self
            .find_user_by_email(session, &normalized)
            .await?
            .is_some()
        {
            let mut details: Details = Details::new();
            details.insert("email".to_owned(), Json::from(normalized.as_str()));
            return Err((self.exceptions().email_taken)(AuthExceptionArgs {
                message: Some("email already in use".to_owned()),
                details,
                ..AuthExceptionArgs::default()
            }));
        }
        let hashed: String = self
            .passwords()
            .hash(new.password)
            .map_err(|violation| misuse(&violation.message))?;
        let id: Uuid = self.new_id();
        let now = self.now();
        let mut active: U::ActiveModel = <U::ActiveModel as ActiveModelTrait>::default();
        active.set(U::id_column(), id.into());
        active.set(U::email_column(), normalized.into());
        active.set(U::is_active_column(), new.is_active.into());
        active.set(U::is_admin_column(), new.is_admin.into());
        active.set(U::hashed_password_column(), hashed.into());
        active.set(U::created_at_column(), now.into());
        active.set(U::updated_at_column(), now.into());
        if new.email_verified {
            active.set(U::email_verified_at_column(), now.into());
        }
        if let (Some(name), Some(column)) = (new.name, column_named::<U>("name")) {
            active.set(column, name.into());
        }
        for (key, value) in new.fields {
            let Some(column) = column_named::<U>(key) else {
                continue;
            };
            if value.is_null() {
                continue;
            }
            let bound: Value = bind(column.def().get_column_type(), key, value)?;
            active.set(column, bound);
        }
        if let Err(error) = U::insert(active)
            .exec_without_returning(session.transaction().await?)
            .await
        {
            return Err(self.signup_integrity_error(error));
        }
        self.get_user(session, id).await
    }

    /// Create an account: Python's `signup`.
    ///
    /// The e-mail is trimmed and lowercased; `fields` fills more columns
    /// of the user table (never a protected one). With
    /// `AUTH_AUTO_ACTIVATE` the account is born active; otherwise an
    /// activation token is issued and mailed, or withheld when
    /// `refuses_email_link` matches. The caller commits.
    ///
    /// # Errors
    ///
    /// `email_taken` (`409`), a password-policy `422`, the
    /// `503 INTEGRATION_DISABLED` of a link with nowhere to go, a `409`
    /// for another unique column, a `500` for a misused `fields`.
    pub async fn signup(
        &self,
        session: &mut AuthSession,
        email: &str,
        password: &str,
        name: Option<&str>,
        fields: &Map<String, Json>,
    ) -> Result<(U::Model, SignupActivation), AppError> {
        let auto_activate: bool = self.auth_settings().auth_auto_activate;
        if !auto_activate {
            self.require_mail_delivery(true)?;
        }
        let user: U::Model = self
            .insert_user(
                session,
                NewUser {
                    email,
                    password,
                    name,
                    fields,
                    is_active: auto_activate,
                    is_admin: false,
                    email_verified: false,
                },
            )
            .await?;
        if auto_activate {
            return Ok((user, SignupActivation::Active));
        }
        let id: Uuid = user_id::<U>(&user);
        if self.email_link_refused(&user) {
            return Ok((
                user,
                SignupActivation::Withheld(ActivationWithheld { user_id: id }),
            ));
        }
        let issued: IssuedToken = self
            .issue_token(
                session,
                id,
                UserTokenPurposeEnum::Activation,
                self.auth_settings().auth_activation_ttl_seconds,
                &self.auth_settings().auth_activation_url_template,
                self.mailed_address(&user),
            )
            .await?;
        self.send_activation_email(&user, &issued).await?;
        Ok((
            user,
            SignupActivation::Token(ActivationToken {
                user_id: id,
                token: issued.token,
                url: issued.url,
                expires_at: issued.expires_at,
            }),
        ))
    }

    /// Create an active account from an operator's tool, no mail sent:
    /// Python's `admin_create_user`.
    ///
    /// # Errors
    ///
    /// As [`signup`](Self::signup), without the delivery guard.
    pub async fn admin_create_user(
        &self,
        session: &mut AuthSession,
        email: &str,
        password: &str,
        name: Option<&str>,
        fields: &Map<String, Json>,
        is_admin: bool,
    ) -> Result<U::Model, AppError> {
        self.insert_user(
            session,
            NewUser {
                email,
                password,
                name,
                fields,
                is_active: true,
                is_admin,
                email_verified: false,
            },
        )
        .await
    }

    /// Replace a user's password out of band and, by default, end every
    /// session and passkey: Python's `admin_set_password`.
    ///
    /// # Errors
    ///
    /// A password-policy `422`, `404` for an unknown user.
    pub async fn admin_set_password(
        &self,
        session: &mut AuthSession,
        user_id: Uuid,
        new_password: &str,
        revoke_sessions: bool,
        revoke_passkeys: bool,
    ) -> Result<U::Model, AppError> {
        self.enforce_password_policy(new_password)?;
        self.get_user(session, user_id).await?;
        let user: U::Model = self.set_password(session, user_id, new_password).await?;
        if revoke_passkeys {
            self.revoke_user_passkeys(session, user_id).await?;
        }
        if revoke_sessions {
            self.revoke_user_sessions(session, user_id).await?;
        }
        Ok(user)
    }

    /// Activate the account of an activation token: Python's `activate`.
    ///
    /// The token is spent first. A mailed link also proves the address
    /// (`email_verified_at`), when the token was bound to the current one.
    ///
    /// # Errors
    ///
    /// The `invalid_token` refusal (`401`); `email_link_forbidden`
    /// (`403`, token burned and committed).
    pub async fn activate(
        &self,
        session: &mut AuthSession,
        token: &str,
    ) -> Result<U::Model, AppError> {
        let record: TokenModel = self
            .consume_token(session, token, UserTokenPurposeEnum::Activation)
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
        let mut changes: Vec<(U::Column, Value)> = vec![(U::is_active_column(), true.into())];
        if self.proves_email(&user, &record) {
            changes.push((U::email_verified_at_column(), self.now().into()));
        }
        self.update_user(session, record.user_id, changes).await
    }

    /// Whether spending `record` proves `user`'s current address: Python's
    /// `_record_email_proof` guard.
    pub(super) fn proves_email(&self, user: &U::Model, record: &TokenModel) -> bool {
        record.payload.as_deref() == Some(user_email::<U>(user).as_str())
            && self.links_prove_mailbox()
    }

    /// Mail a fresh activation link to a pending account: Python's
    /// `request_activation`.
    ///
    /// `None` for an unknown, active or refusing account, and for a send
    /// that failed, so the answer does not tell them apart; the token only
    /// when links are surfaced instead of mailed.
    ///
    /// # Errors
    ///
    /// The `503 INTEGRATION_DISABLED` of a link with nowhere to go.
    pub async fn request_activation(
        &self,
        session: &mut AuthSession,
        email: &str,
    ) -> Result<Option<ActivationToken>, AppError> {
        self.require_mail_delivery(true)?;
        let normalized: String = email.trim().to_lowercase();
        let Some(user) = self.find_user_by_email(session, &normalized).await? else {
            return Ok(None);
        };
        if user_is_active::<U>(&user) || self.email_link_refused(&user) {
            return Ok(None);
        }
        let payload: Option<String> = self.mailed_address(&user);
        let settings = self.auth_settings();
        let issued: Option<IssuedToken> = self
            .issue_token_after_mail(
                session,
                &user,
                UserTokenPurposeEnum::Activation,
                settings.auth_activation_ttl_seconds,
                &settings.auth_activation_url_template,
                |user: &U::Model, issued: IssuedToken| {
                    Box::pin(async move { self.send_activation_email(user, &issued).await })
                },
                payload,
            )
            .await?;
        let Some(issued) = issued else {
            return Ok(None);
        };
        if settings.auth_return_token_in_response || self.email().is_none() {
            return Ok(Some(ActivationToken {
                user_id: user_id::<U>(&user),
                token: issued.token,
                url: issued.url,
                expires_at: issued.expires_at,
            }));
        }
        Ok(None)
    }

    /// Check an e-mail and password and stamp `last_login_at`: Python's
    /// `login`.
    ///
    /// An unknown address still runs a dummy bcrypt, so timing does not
    /// tell it apart. An inactive account answers like a wrong password
    /// unless `AUTH_REVEAL_INACTIVE_ACCOUNT`.
    ///
    /// # Errors
    ///
    /// `invalid_credentials` (`401`), or the inactive-account `403`.
    pub async fn login(
        &self,
        session: &mut AuthSession,
        email: &str,
        password: &str,
    ) -> Result<U::Model, AppError> {
        let normalized: String = email.trim().to_lowercase();
        let invalid = || {
            (self.exceptions().invalid_credentials)(AuthExceptionArgs::message(
                "invalid email or password",
            ))
        };
        let Some(user) = self.find_user_by_email(session, &normalized).await? else {
            let _: bool = self.passwords().dummy_verify(password);
            return Err(invalid());
        };
        if !self
            .passwords()
            .verify(password, &user_hashed_password::<U>(&user))
        {
            return Err(invalid());
        }
        if !user_is_active::<U>(&user) {
            if self.auth_settings().auth_reveal_inactive_account {
                return Err(self.inactive_account_error());
            }
            return Err(invalid());
        }
        self.update_user(
            session,
            user_id::<U>(&user),
            vec![(U::last_login_at_column(), self.now().into())],
        )
        .await
    }
}
