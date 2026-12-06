//! Loading users, the authenticated-user extractor, the password policy
//! and the per-account link refusal: the port of `get_user`, `load_user`,
//! `current_user_dependency`, `inactive_account_error`,
//! `_enforce_password_policy`, `_email_taken`, `email_link_refused` and
//! `_refuse_email_link`.

use std::sync::Arc;

use chrono::{DateTime, Utc};
use sea_orm::sea_query::{Expr, SimpleExpr};
use sea_orm::{ColumnTrait, ConnectionTrait, IdenStatic, QueryFilter, QuerySelect, Value};
use serde_json::Value as Json;
use uuid::Uuid;

use super::record::{user_datetime, user_email, user_id, user_is_active, user_is_admin};
use super::session::AuthSession;
use super::{AuthUserModel, UserAuthService};
use crate::auth::exceptions::AuthExceptionArgs;
use crate::auth::password::{PasswordPolicy, PasswordViolationCode, check_password_policy};
use crate::auth::schemas::AuthUserSchema;
use crate::auth::user::{JwtUserAuth, JwtUserOptions};
use crate::exceptions::{AppError, MISSING_TOKEN_MESSAGE, MessageParams, NotFoundException};

/// The keyword arguments of Python's `current_user_dependency`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurrentUserOptions {
    /// Cookie the access token may come in. `None`: the
    /// `AUTH_ACCESS_COOKIE_NAME` when the delivery sets cookies.
    pub cookie_name: Option<String>,
    /// Query parameter the token may come in.
    pub query_param: Option<String>,
    /// Refuse a token without `typ`.
    pub strict: bool,
    /// Legacy boolean claims accepted in place of `typ`.
    pub legacy_claims: Vec<String>,
    /// Refuse an inactive account (`403`). `false` loads it as is.
    pub require_active: bool,
    /// `Option<JwtUser<_>>` semantics: an inactive account reads as no
    /// user instead of `403`.
    pub soft: bool,
    /// Message of the `401`.
    pub unauthorized_message: String,
}

impl Default for CurrentUserOptions {
    fn default() -> Self {
        Self {
            cookie_name: None,
            query_param: None,
            strict: false,
            legacy_claims: Vec::new(),
            require_active: true,
            soft: false,
            unauthorized_message: MISSING_TOKEN_MESSAGE.to_owned(),
        }
    }
}

fn not_found(message: &str) -> AppError {
    NotFoundException {
        message: Some(message.to_owned()),
        ..NotFoundException::default()
    }
    .into()
}

/// The subject of a token as a user id, when it is one.
fn subject_id(subject: &Json) -> Option<Uuid> {
    subject.as_str().and_then(|text| Uuid::parse_str(text).ok())
}

impl<U: AuthUserModel> UserAuthService<U> {
    /// The row with `id`, if any.
    pub(super) async fn find_user<C: ConnectionTrait>(
        &self,
        connection: &C,
        id: Uuid,
    ) -> Result<Option<U::Model>, AppError> {
        Ok(U::find()
            .filter(U::id_column().eq(id))
            .one(connection)
            .await?)
    }

    /// The row whose e-mail is `email` (already normalized), if any.
    pub(super) async fn find_user_by_email(
        &self,
        session: &mut AuthSession,
        email: &str,
    ) -> Result<Option<U::Model>, AppError> {
        Ok(U::find()
            .filter(U::email_column().eq(email))
            .one(session.transaction().await?)
            .await?)
    }

    /// The user with `id`: Python's `get_user`.
    ///
    /// # Errors
    ///
    /// `404 NOT_FOUND` `"User not found"`.
    pub async fn get_user(
        &self,
        session: &mut AuthSession,
        id: Uuid,
    ) -> Result<U::Model, AppError> {
        self.find_user(session.transaction().await?, id)
            .await?
            .ok_or_else(|| not_found("User not found"))
    }

    /// The user named by a token subject, read on the service pool:
    /// Python's `load_user`.
    ///
    /// # Errors
    ///
    /// `404` for a subject that is not a UUID or names no user; a `500`
    /// when the service has no `db`.
    pub async fn load_user(&self, subject: &str) -> Result<U::Model, AppError> {
        let Some(db) = self.db() else {
            tracing::error!(
                "UserAuthService was created without `db`; pass one to use load_user / current_user_auth"
            );
            return Err(AppError::default());
        };
        let Ok(id) = Uuid::parse_str(subject) else {
            return Err(not_found("User not found"));
        };
        self.find_user(db, id)
            .await?
            .ok_or_else(|| not_found("User not found"))
    }

    /// Write `changes` to the user `id` and return the row: the flush of an
    /// attribute change in Python.
    ///
    /// `updated_at` moves to now; a new `email` without an
    /// `email_verified_at` in the same write clears the proof, as
    /// `BaseUserModel`'s update hook does.
    pub(super) async fn update_user(
        &self,
        session: &mut AuthSession,
        id: Uuid,
        changes: Vec<(U::Column, Value)>,
    ) -> Result<U::Model, AppError> {
        let touches_email: bool = changes
            .iter()
            .any(|(column, _)| column.as_str() == U::email_column().as_str());
        let proves_email: bool = changes
            .iter()
            .any(|(column, _)| column.as_str() == U::email_verified_at_column().as_str());
        let mut update = U::update_many().col_expr(U::updated_at_column(), Expr::value(self.now()));
        if touches_email && !proves_email {
            update = update.col_expr(
                U::email_verified_at_column(),
                Expr::value(Value::ChronoDateTimeUtc(None)),
            );
        }
        for (column, value) in changes {
            update = update.col_expr(column, SimpleExpr::from(Expr::value(value)));
        }
        update
            .filter(U::id_column().eq(id))
            .exec(session.transaction().await?)
            .await?;
        self.get_user(session, id).await
    }

    /// The `403` an inactive account gets: Python's
    /// `inactive_account_error`.
    #[must_use]
    pub fn inactive_account_error(&self) -> AppError {
        (self.exceptions().account_inactive)(AuthExceptionArgs {
            message: Some("account is not active".to_owned()),
            message_key: Some("ACCOUNT_INACTIVE".to_owned()),
            ..AuthExceptionArgs::default()
        })
    }

    /// The account if it is active: Python's `require_active(user,
    /// exception=self.inactive_account_error)`.
    ///
    /// # Errors
    ///
    /// [`inactive_account_error`](Self::inactive_account_error).
    pub fn require_active_user(&self, user: U::Model) -> Result<U::Model, AppError> {
        if user_is_active::<U>(&user) {
            Ok(user)
        } else {
            Err(self.inactive_account_error())
        }
    }

    /// The authenticated-user extractor over this service: Python's
    /// `current_user_dependency`.
    ///
    /// Install the result as a request extension and extract
    /// [`JwtUser<U::Model>`](crate::auth::JwtUser). A subject that names
    /// no account, or is not a UUID, is declined (`401`), never `404`.
    #[must_use]
    pub fn current_user_auth(&self, options: CurrentUserOptions) -> JwtUserAuth<U::Model> {
        let cookie_name: Option<String> = options.cookie_name.or_else(|| {
            let settings = self.auth_settings();
            (settings.auth_token_delivery != crate::settings::TokenDelivery::Bearer)
                .then(|| settings.auth_access_cookie_name.clone())
        });
        let service: Self = self.clone();
        let require_active: bool = options.require_active;
        let soft: bool = options.soft;
        JwtUserAuth::new(
            Arc::clone(self.jwt()),
            move |subject: Json| {
                let service: Self = service.clone();
                async move {
                    let Some(id) = subject_id(&subject) else {
                        return Ok(None);
                    };
                    let Some(db) = service.db() else {
                        return service.load_user("").await.map(Some);
                    };
                    let Some(user) = service.find_user(db, id).await? else {
                        return Ok(None);
                    };
                    if !require_active || user_is_active::<U>(&user) {
                        return Ok(Some(user));
                    }
                    if soft {
                        return Ok(None);
                    }
                    Err(service.inactive_account_error())
                }
            },
            JwtUserOptions {
                cookie_name,
                query_param: options.query_param,
                strict: options.strict,
                legacy_claims: options.legacy_claims,
                error_message: options.unauthorized_message,
                ..JwtUserOptions::default()
            },
        )
    }

    /// Refuse a password the configured policy rejects: Python's
    /// `_enforce_password_policy`.
    ///
    /// # Errors
    ///
    /// `password_too_short`, `password_too_long` or `password_too_weak`
    /// (`422` by default), with the violation's message, details and code.
    pub fn enforce_password_policy(&self, password: &str) -> Result<(), AppError> {
        let settings = self.auth_settings();
        let policy: PasswordPolicy = PasswordPolicy {
            min_length: usize::try_from(settings.auth_password_min_length).unwrap_or(0),
            max_bytes: usize::try_from(settings.auth_password_max_bytes).unwrap_or(0),
            require_complexity: settings.auth_password_require_complexity,
        };
        let Some(violation) = check_password_policy(password, &policy) else {
            return Ok(());
        };
        let exceptions = self.exceptions();
        let factory = match violation.code {
            PasswordViolationCode::PasswordTooShort => exceptions.password_too_short,
            PasswordViolationCode::PasswordTooLong => exceptions.password_too_long,
            PasswordViolationCode::PasswordTooWeak => exceptions.password_too_weak,
        };
        let params: MessageParams = violation
            .details
            .iter()
            .map(|(key, value)| {
                let text: String = value
                    .as_str()
                    .map_or_else(|| value.to_string(), str::to_owned);
                (key.clone(), text)
            })
            .collect();
        Err(factory(AuthExceptionArgs {
            message: Some(violation.message),
            details: violation.details,
            field: None,
            message_key: Some(violation.code.as_str().to_owned()),
            message_params: params,
        }))
    }

    /// Whether another account already uses `email`: Python's
    /// `_email_taken`.
    ///
    /// # Errors
    ///
    /// A `500` on a database failure.
    pub async fn email_taken(
        &self,
        session: &mut AuthSession,
        email: &str,
        exclude_user_id: Option<Uuid>,
    ) -> Result<bool, AppError> {
        let mut query = U::find()
            .select_only()
            .column(U::id_column())
            .filter(U::email_column().eq(email));
        if let Some(excluded) = exclude_user_id {
            query = query.filter(U::id_column().ne(excluded));
        }
        Ok(query
            .into_tuple::<Uuid>()
            .one(session.transaction().await?)
            .await?
            .is_some())
    }

    /// Whether the e-mailed link flows are closed to `user`: Python's
    /// `email_link_refused`.
    #[must_use]
    pub fn email_link_refused(&self, user: &U::Model) -> bool {
        self.inner
            .refuses_email_link
            .as_ref()
            .is_some_and(|predicate| predicate(user))
    }

    /// Commit the spent token, then refuse: Python's `_refuse_email_link`.
    ///
    /// The commit is the point: the link is burned even though the flow
    /// stops, so it cannot be replayed once the predicate flips back.
    ///
    /// # Errors
    ///
    /// Always: the `email_link_forbidden` refusal (`403`), or the `500` of
    /// a failed commit.
    pub async fn refuse_email_link(&self, session: &mut AuthSession) -> Result<(), AppError> {
        session.commit().await?;
        Err((self.exceptions().email_link_forbidden)(
            AuthExceptionArgs {
                message_key: Some("EMAIL_LINK_FORBIDDEN".to_owned()),
                ..AuthExceptionArgs::default()
            },
        ))
    }

    /// The account as `GET /auth/me` returns it.
    #[must_use]
    pub fn user_schema(&self, user: &U::Model) -> AuthUserSchema {
        let epoch: DateTime<Utc> = DateTime::<Utc>::UNIX_EPOCH;
        AuthUserSchema {
            id: user_id::<U>(user),
            is_active: user_is_active::<U>(user),
            created_at: user_datetime::<U>(user, U::created_at_column()).unwrap_or(epoch),
            updated_at: user_datetime::<U>(user, U::updated_at_column()).unwrap_or(epoch),
            email: user_email::<U>(user),
            is_admin: user_is_admin::<U>(user),
            last_login_at: user_datetime::<U>(user, U::last_login_at_column()),
            email_verified_at: user_datetime::<U>(user, U::email_verified_at_column()),
        }
    }
}
