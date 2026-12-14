//! Who may sign in to the panel: the port of
//! `tempest_fastapi_sdk.admin.auth`.

use std::fmt;
use std::marker::PhantomData;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use sea_orm::sea_query::Expr;
use sea_orm::{
    ColumnTrait, Condition, DatabaseConnection, EntityTrait, Iterable, ModelTrait, QueryFilter,
};
use uuid::Uuid;

use super::entity::AdminRow;
use super::value::AdminValue;
use crate::auth::service::{
    AuthUserModel, user_email, user_id, user_is_active, user_is_admin, user_text_column,
};
use crate::auth::{PasswordUtils, TotpHelper, TotpVerifyOptions};
use crate::core::BoxFuture;
use crate::exceptions::AppError;

/// A refused sign-in, with the message the login page shows and its
/// status: Python's `AdminAuthError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminAuthError {
    /// The message shown.
    pub message: String,
    /// The HTTP status of the login page.
    pub status_code: u16,
}

impl AdminAuthError {
    /// A `401` with `message`.
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            status_code: 401,
        }
    }
}

impl fmt::Display for AdminAuthError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for AdminAuthError {}

/// The outcome of [`AdminAuthBackend::authenticate`]: the principal, or
/// the refusal the login page shows.
pub type AuthenticateResult<P> = Result<Result<P, AdminAuthError>, AppError>;

/// Verifies credentials and reloads the principal of a session: Python's
/// `AdminAuthBackend`.
pub trait AdminAuthBackend: Send + Sync + 'static {
    /// What a successful sign-in yields.
    type Principal: Clone + Send + Sync + 'static;

    /// Check `identifier` and `password` at `now`.
    fn authenticate<'a>(
        &'a self,
        db: &'a DatabaseConnection,
        identifier: &'a str,
        password: &'a str,
        now: DateTime<Utc>,
    ) -> BoxFuture<'a, AuthenticateResult<Self::Principal>>;

    /// The principal a session names, `None` when it may no longer sign in.
    fn load_principal<'a>(
        &'a self,
        db: &'a DatabaseConnection,
        principal_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Self::Principal>, AppError>>;

    /// The id stored in the session.
    fn principal_id(&self, principal: &Self::Principal) -> String;

    /// The name the header shows.
    fn display_name(&self, principal: &Self::Principal) -> String;

    /// A value that changes with the credentials, so a password or MFA
    /// change ends older sessions; `None` opts out.
    fn credential_fingerprint(&self, principal: &Self::Principal) -> Option<String> {
        let _ = principal;
        None
    }

    /// Whether the principal owes a second factor.
    fn mfa_enabled(&self, principal: &Self::Principal) -> bool {
        let _ = principal;
        false
    }

    /// Verify `code` and claim its TOTP step so it never verifies twice.
    fn claim_mfa_step<'a>(
        &'a self,
        db: &'a DatabaseConnection,
        principal: &'a Self::Principal,
        code: &'a str,
        now: DateTime<Utc>,
    ) -> BoxFuture<'a, Result<bool, AppError>> {
        let _ = (db, principal, code, now);
        Box::pin(async { Ok(false) })
    }

    /// The `MODEL_NAME` of the entity principals are rows of, so the
    /// detail page can find its admin and name an author only inside that
    /// admin's `row_scope`; `None` (the default) for a principal that is
    /// not a model row (an LDAP entry, an IAM identity).
    fn principal_model_name(&self) -> Option<&'static str> {
        None
    }

    /// Whether `row` is an account that can itself use the admin, so the
    /// impersonation flow refuses it. The default reads a truthy
    /// `is_admin` column, which `BaseUserModel` carries; override it when
    /// admin access is decided by something else (a role column, a group).
    fn is_admin_account(&self, row: &AdminRow) -> bool {
        row.get("is_admin").is_some_and(AdminValue::is_truthy)
    }

    /// Whether `account_id` names an account that can use the admin.
    ///
    /// The impersonation flow asks this about the row's `id` on top of
    /// [`is_admin_account`](Self::is_admin_account), so a model whose rows
    /// share their primary key with the user table cannot hand out an
    /// admin's identity. The default answers whether
    /// [`load_principal`](Self::load_principal) finds a principal; a
    /// backend whose `load_principal` filters (inactive, MFA) should
    /// override it, or such an admin passes.
    fn is_admin_identity<'a>(
        &'a self,
        db: &'a DatabaseConnection,
        account_id: &'a str,
    ) -> BoxFuture<'a, Result<bool, AppError>> {
        Box::pin(async move { Ok(self.load_principal(db, account_id).await?.is_some()) })
    }
}

/// The backend over a `BaseUserModel` entity: `is_admin` users sign in
/// with their password. Python's `UserModelAuthBackend`.
pub struct UserModelAuthBackend<U: AuthUserModel> {
    /// Issuer of the TOTP codes.
    pub mfa_issuer: String,
    /// TOTP steps accepted either side of now.
    pub mfa_window: i64,
    /// Refuse an admin without MFA enrolled.
    pub require_mfa: bool,
    passwords: Arc<PasswordUtils>,
    user: PhantomData<fn() -> U>,
}

impl<U: AuthUserModel> fmt::Debug for UserModelAuthBackend<U> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("UserModelAuthBackend")
            .field("model", &U::MODEL_NAME)
            .field("mfa_issuer", &self.mfa_issuer)
            .field("require_mfa", &self.require_mfa)
            .finish_non_exhaustive()
    }
}

impl<U: AuthUserModel> Default for UserModelAuthBackend<U> {
    fn default() -> Self {
        Self::new("Admin")
    }
}

fn column<U: EntityTrait>(name: &str) -> Option<U::Column> {
    U::Column::iter().find(|column| sea_orm::IdenStatic::as_str(column) == name)
}

impl<U: AuthUserModel> UserModelAuthBackend<U> {
    /// A backend whose TOTP codes carry `mfa_issuer`, window 1, MFA
    /// optional.
    #[must_use]
    pub fn new(mfa_issuer: impl Into<String>) -> Self {
        Self {
            mfa_issuer: mfa_issuer.into(),
            mfa_window: 1,
            require_mfa: false,
            passwords: Arc::new(PasswordUtils::default()),
            user: PhantomData,
        }
    }

    /// Whether `user` reaches the panel: Python's `is_authorized`.
    #[must_use]
    pub fn is_authorized(&self, user: &U::Model) -> bool {
        user_is_admin::<U>(user)
    }

    fn totp_secret(user: &U::Model) -> Option<String> {
        user_text_column::<U>(user, "totp_secret").filter(|secret| !secret.is_empty())
    }

    async fn by_id(
        db: &DatabaseConnection,
        principal_id: &str,
    ) -> Result<Option<U::Model>, AppError> {
        let Ok(id) = Uuid::parse_str(principal_id) else {
            return Ok(None);
        };
        Ok(U::find().filter(U::id_column().eq(id)).one(db).await?)
    }
}

impl<U: AuthUserModel + 'static> AdminAuthBackend for UserModelAuthBackend<U>
where
    U::Model: Clone,
{
    type Principal = U::Model;

    fn authenticate<'a>(
        &'a self,
        db: &'a DatabaseConnection,
        identifier: &'a str,
        password: &'a str,
        now: DateTime<Utc>,
    ) -> BoxFuture<'a, AuthenticateResult<U::Model>> {
        Box::pin(async move {
            let normalized: String = crate::python::strip(identifier).to_lowercase();
            let found: Option<U::Model> = U::find()
                .filter(U::email_column().eq(normalized))
                .one(db)
                .await?;
            let Some(user) = found else {
                let _: bool = self.passwords.dummy_verify(password);
                return Ok(Err(AdminAuthError::new("Invalid credentials")));
            };
            let hashed: String =
                user_text_column::<U>(&user, "hashed_password").unwrap_or_default();
            if hashed.is_empty() || !self.passwords.verify(password, &hashed) {
                return Ok(Err(AdminAuthError::new("Invalid credentials")));
            }
            if !user_is_active::<U>(&user) {
                return Ok(Err(AdminAuthError::new("Account disabled")));
            }
            if !self.is_authorized(&user) {
                return Ok(Err(AdminAuthError::new(
                    "This account is not authorized for /admin",
                )));
            }
            if self.require_mfa && !self.mfa_enabled(&user) {
                return Ok(Err(AdminAuthError::new(
                    "MFA enrollment required for /admin",
                )));
            }
            U::update_many()
                .col_expr(U::last_login_at_column(), Expr::value(now))
                .col_expr(U::updated_at_column(), Expr::value(now))
                .filter(U::id_column().eq(user_id::<U>(&user)))
                .exec(db)
                .await?;
            Ok(Ok(U::find()
                .filter(U::id_column().eq(user_id::<U>(&user)))
                .one(db)
                .await?
                .unwrap_or(user)))
        })
    }

    fn principal_model_name(&self) -> Option<&'static str> {
        Some(U::MODEL_NAME)
    }

    fn is_admin_identity<'a>(
        &'a self,
        db: &'a DatabaseConnection,
        account_id: &'a str,
    ) -> BoxFuture<'a, Result<bool, AppError>> {
        Box::pin(async move {
            Ok(Self::by_id(db, account_id)
                .await?
                .is_some_and(|user| self.is_authorized(&user)))
        })
    }

    fn load_principal<'a>(
        &'a self,
        db: &'a DatabaseConnection,
        principal_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<U::Model>, AppError>> {
        Box::pin(async move {
            let user: Option<U::Model> = Self::by_id(db, principal_id).await?;
            Ok(user.filter(|user| {
                user_is_active::<U>(user)
                    && self.is_authorized(user)
                    && (!self.require_mfa || self.mfa_enabled(user))
            }))
        })
    }

    fn principal_id(&self, principal: &U::Model) -> String {
        user_id::<U>(principal).hyphenated().to_string()
    }

    fn display_name(&self, principal: &U::Model) -> String {
        user_email::<U>(principal)
    }

    fn credential_fingerprint(&self, principal: &U::Model) -> Option<String> {
        let hashed: String =
            user_text_column::<U>(principal, "hashed_password").unwrap_or_default();
        let secret: String = user_text_column::<U>(principal, "totp_secret").unwrap_or_default();
        Some(format!("{hashed}\0{secret}"))
    }

    fn mfa_enabled(&self, principal: &U::Model) -> bool {
        Self::totp_secret(principal).is_some()
            && column::<U>("totp_enabled_at").is_some_and(|enabled| {
                !super::entity::admin_value(principal.get(enabled)).is_none()
            })
    }

    fn claim_mfa_step<'a>(
        &'a self,
        db: &'a DatabaseConnection,
        principal: &'a U::Model,
        code: &'a str,
        now: DateTime<Utc>,
    ) -> BoxFuture<'a, Result<bool, AppError>> {
        Box::pin(async move {
            let (Some(secret), Some(last_step)) =
                (Self::totp_secret(principal), column::<U>("totp_last_step"))
            else {
                return Ok(false);
            };
            let instant: i64 = now.timestamp();
            let step: Option<i64> = TotpHelper::new(self.mfa_issuer.clone())
                .with_clock(move || instant)
                .matching_step(
                    &secret,
                    code,
                    TotpVerifyOptions {
                        window: self.mfa_window,
                    },
                )
                .unwrap_or(None);
            let Some(stored) = step.and_then(|step| i32::try_from(step).ok()) else {
                return Ok(false);
            };
            let claimed: u64 = U::update_many()
                .col_expr(last_step, Expr::value(stored))
                .col_expr(U::updated_at_column(), Expr::value(now))
                .filter(U::id_column().eq(user_id::<U>(principal)))
                .filter(
                    Condition::any()
                        .add(last_step.is_null())
                        .add(last_step.lt(stored)),
                )
                .exec(db)
                .await?
                .rows_affected;
            Ok(claimed == 1)
        })
    }
}
