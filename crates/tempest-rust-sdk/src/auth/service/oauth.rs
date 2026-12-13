//! Social login: the port of `login_with_oauth`, `authenticate_oauth`,
//! `list_oauth_accounts`, `unlink_oauth_account` and their helpers
//! (`_oauth_creation_allowed`, `_load_linked_user`, `_resolve_oauth_user`,
//! `_create_oauth_user`, `_sync_oauth_account`).
//!
//! An identity is the `(provider, subject)` pair of an
//! [`OAuthUser`](crate::api::oauth::OAuthUser), linked to a user in
//! [`user_oauth_account_model`](crate::db::user_oauth_account_model). The
//! service must be built with `oauth_accounts: true`.

use sea_orm::{
    ActiveModelTrait, ActiveValue, ColumnTrait, EntityTrait, IntoActiveModel, QueryFilter,
    QueryOrder,
};
use serde_json::Map;
use uuid::Uuid;

use super::record::{column_named, user_datetime, user_id, user_is_active};
use super::session::AuthSession;
use super::signup::{NewUser, misuse};
use super::{AuthUserModel, UserAuthService};
use crate::api::oauth::OAuthUser;
use crate::auth::locale::default_display_name;
use crate::auth::password::{PasswordPolicy, generate_password};
use crate::auth::token_types::AMR_EXTERNAL;
use crate::db::user_oauth_account_model::{
    ActiveModel as AccountActive, Column as AccountColumn, Entity as Account, Model as AccountModel,
};
use crate::exceptions::{
    AppError, OAuthAccountInactiveException, OAuthAccountNotLinkedException,
    OAuthEmailMissingException, OAuthEmailTakenException, OAuthEmailUnverifiedException,
    OAuthRegistrationDisabledException,
};
use crate::python::strip;
use crate::settings::AuthLocale;

/// The keyword overrides of `login_with_oauth` / `authenticate_oauth`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OAuthLoginOptions {
    /// Overrides `AUTH_OAUTH_LINK_BY_VERIFIED_EMAIL`. `None` reads it.
    pub link_by_verified_email: Option<bool>,
    /// Overrides `AUTH_OAUTH_ALLOW_ACCOUNT_CREATION`, which falls back to
    /// `AUTH_SIGNUP_ENABLED`. `None` walks that chain.
    pub allow_account_creation: Option<bool>,
}

impl<U: AuthUserModel> UserAuthService<U> {
    /// Whether the service links social identities: Python's
    /// `oauth_account_model is not None`.
    #[must_use]
    pub fn oauth_accounts_enabled(&self) -> bool {
        self.inner.oauth_accounts
    }

    /// Whether the user table has a column called `name`: Python's
    /// `hasattr(user_model, "name")`.
    pub(crate) fn has_user_column(name: &str) -> bool {
        column_named::<U>(name).is_some()
    }

    fn require_oauth_accounts(&self, method: &str) -> Result<(), AppError> {
        if self.oauth_accounts_enabled() {
            return Ok(());
        }
        Err(misuse(&format!(
            "{method} requires UserAuthServiceOptions {{ oauth_accounts: true }} and the user_oauth_accounts table"
        )))
    }

    /// Resolve a provider identity to a local user and log them in:
    /// Python's `login_with_oauth`.
    ///
    /// [`authenticate_oauth`](Self::authenticate_oauth), then the pair of
    /// [`issue_token_pair`](Self::issue_token_pair) with `amr = ["ext"]`:
    /// the same session an e-mail login gets. Always issues the pair, MFA
    /// or not; the bundled router asks an enrolled account for the second
    /// factor instead.
    ///
    /// # Errors
    ///
    /// As [`authenticate_oauth`](Self::authenticate_oauth).
    pub async fn login_with_oauth(
        &self,
        session: &mut AuthSession,
        profile: &OAuthUser,
        locale: AuthLocale,
        options: OAuthLoginOptions,
    ) -> Result<(U::Model, String, String), AppError> {
        let user: U::Model = self
            .authenticate_oauth(session, profile, locale, options)
            .await?;
        let (access, refresh): (String, String) = self
            .issue_token_pair(session, &user, None, Some(&[AMR_EXTERNAL.to_owned()]))
            .await?;
        Ok((user, access, refresh))
    }

    /// Resolve a provider identity to a local user, issuing nothing:
    /// Python's `authenticate_oauth`.
    ///
    /// In order: the linked `(provider, subject)`, the only lookup that
    /// authenticates; then, when linking is allowed, an existing account
    /// with the same e-mail, only if the provider states it verified the
    /// address and the account proved it here (`email_verified_at`); then
    /// a new account, active and verified, when creation is allowed and the
    /// provider verified the address. The link row is refreshed from the
    /// profile on every login, and both `last_login_at` are stamped. The
    /// caller commits.
    ///
    /// # Errors
    ///
    /// `422 OAUTH_EMAIL_MISSING`, `409 OAUTH_EMAIL_TAKEN`,
    /// `409 OAUTH_EMAIL_UNVERIFIED`, `403 OAUTH_REGISTRATION_DISABLED`,
    /// `401 OAUTH_ACCOUNT_INACTIVE`; a `500` without `oauth_accounts`.
    pub async fn authenticate_oauth(
        &self,
        session: &mut AuthSession,
        profile: &OAuthUser,
        locale: AuthLocale,
        options: OAuthLoginOptions,
    ) -> Result<U::Model, AppError> {
        self.require_oauth_accounts("login_with_oauth")?;
        let linked: Option<AccountModel> = Account::find()
            .filter(AccountColumn::Provider.eq(profile.provider.as_str()))
            .filter(AccountColumn::Subject.eq(profile.subject.as_str()))
            .one(session.transaction().await?)
            .await?;
        let (user, account): (U::Model, Option<AccountModel>) = if let Some(account) = linked {
            (
                self.load_linked_user(session, account.user_id).await?,
                Some(account),
            )
        } else {
            let settings = self.auth_settings();
            let link: bool = options
                .link_by_verified_email
                .unwrap_or(settings.auth_oauth_link_by_verified_email);
            let create: bool = self.oauth_creation_allowed(options.allow_account_creation);
            (
                self.resolve_oauth_user(session, profile, locale, link, create)
                    .await?,
                None,
            )
        };
        let id: Uuid = user_id::<U>(&user);
        let now = self.now();
        let sync = |mut active: AccountActive| {
            active.email = ActiveValue::Set(profile.email.clone());
            active.email_verified = ActiveValue::Set(profile.email_verified);
            active.name = ActiveValue::Set(profile.name.clone());
            active.picture = ActiveValue::Set(profile.picture.clone());
            active.last_login_at = ActiveValue::Set(Some(now));
            active
        };
        match account {
            Some(account) => {
                sync(account.into_active_model())
                    .update(session.transaction().await?)
                    .await?;
            }
            None => {
                sync(AccountActive {
                    id: ActiveValue::Set(self.new_id()),
                    is_active: ActiveValue::Set(true),
                    user_id: ActiveValue::Set(id),
                    provider: ActiveValue::Set(profile.provider.clone()),
                    subject: ActiveValue::Set(profile.subject.clone()),
                    ..<AccountActive as Default>::default()
                })
                .insert(session.transaction().await?)
                .await?;
            }
        }
        self.update_user(session, id, vec![(U::last_login_at_column(), now.into())])
            .await
    }

    /// Python's `_oauth_creation_allowed`: the argument, then
    /// `AUTH_OAUTH_ALLOW_ACCOUNT_CREATION`, then `AUTH_SIGNUP_ENABLED`, so
    /// closing the signup door closes the social one with it.
    fn oauth_creation_allowed(&self, explicit: Option<bool>) -> bool {
        let settings = self.auth_settings();
        explicit
            .or(settings.auth_oauth_allow_account_creation)
            .unwrap_or(settings.auth_signup_enabled)
    }

    /// Python's `_load_linked_user`: the user behind a link, refusing a
    /// deleted or deactivated one.
    async fn load_linked_user(
        &self,
        session: &mut AuthSession,
        id: Uuid,
    ) -> Result<U::Model, AppError> {
        match self.find_user(session.transaction().await?, id).await? {
            Some(user) if user_is_active::<U>(&user) => Ok(user),
            _ => Err(OAuthAccountInactiveException {
                user_id: Some(id.to_string()),
                ..OAuthAccountInactiveException::default()
            }
            .into()),
        }
    }

    /// Python's `_resolve_oauth_user`: find or create the user of a
    /// first-time identity.
    async fn resolve_oauth_user(
        &self,
        session: &mut AuthSession,
        profile: &OAuthUser,
        locale: AuthLocale,
        link_by_verified_email: bool,
        allow_account_creation: bool,
    ) -> Result<U::Model, AppError> {
        let provider: String = profile.provider.clone();
        let email: String = strip(profile.email.as_deref().unwrap_or_default()).to_lowercase();
        if email.is_empty() {
            return Err(OAuthEmailMissingException { provider }.into());
        }
        let verified: bool = profile.email_verified == Some(true);
        if let Some(existing) = self.find_user_by_email(session, &email).await? {
            if !link_by_verified_email {
                return Err(OAuthEmailTakenException { email, provider }.into());
            }
            if !verified {
                return Err(OAuthEmailUnverifiedException { email, provider }.into());
            }
            if user_datetime::<U>(&existing, U::email_verified_at_column()).is_none() {
                return Err(OAuthEmailTakenException { email, provider }.into());
            }
            if !user_is_active::<U>(&existing) {
                return Err(OAuthAccountInactiveException {
                    email: Some(email),
                    provider: Some(provider),
                    ..OAuthAccountInactiveException::default()
                }
                .into());
            }
            let existing_link: Option<AccountModel> = Account::find()
                .filter(AccountColumn::UserId.eq(user_id::<U>(&existing)))
                .filter(AccountColumn::Provider.eq(provider.as_str()))
                .one(session.transaction().await?)
                .await?;
            if existing_link.is_some() {
                let mut error: AppError = OAuthEmailTakenException { email, provider }.into();
                "Email already registered to an account linked to another identity of this provider"
                    .clone_into(&mut error.message);
                return Err(error);
            }
            return Ok(existing);
        }
        if !allow_account_creation {
            return Err(OAuthRegistrationDisabledException { provider }.into());
        }
        if !verified {
            return Err(OAuthEmailUnverifiedException { email, provider }.into());
        }
        self.create_oauth_user(session, profile, &email, locale)
            .await
    }

    /// Python's `_create_oauth_user`: an active, verified account with a
    /// generated password nobody sees (the owner reaches one of their own
    /// through the password reset) and the provider's name, or the
    /// localized placeholder.
    async fn create_oauth_user(
        &self,
        session: &mut AuthSession,
        profile: &OAuthUser,
        email: &str,
        locale: AuthLocale,
    ) -> Result<U::Model, AppError> {
        let settings = self.auth_settings();
        let policy: PasswordPolicy = PasswordPolicy {
            min_length: usize::try_from(settings.auth_password_min_length).unwrap_or(0),
            max_bytes: usize::try_from(settings.auth_password_max_bytes).unwrap_or(0),
            require_complexity: settings.auth_password_require_complexity,
        };
        let password: String =
            generate_password(&policy).map_err(|error| misuse(&error.to_string()))?;
        let name: String = profile
            .name
            .as_deref()
            .map(strip)
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| default_display_name(locale))
            .to_owned();
        self.insert_user(
            session,
            NewUser {
                email,
                password: &password,
                name: Some(&name),
                fields: &Map::new(),
                is_active: true,
                is_admin: false,
                email_verified: true,
            },
        )
        .await
    }

    /// Every identity linked to `user`, oldest first: Python's
    /// `list_oauth_accounts`. A user with none signed up with a password:
    /// `[]`, not an error.
    ///
    /// # Errors
    ///
    /// A `500` without `oauth_accounts`, or on a database failure.
    pub async fn list_oauth_accounts(
        &self,
        session: &mut AuthSession,
        user: &U::Model,
    ) -> Result<Vec<AccountModel>, AppError> {
        self.require_oauth_accounts("list_oauth_accounts")?;
        Ok(Account::find()
            .filter(AccountColumn::UserId.eq(user_id::<U>(user)))
            .order_by_asc(AccountColumn::CreatedAt)
            .all(session.transaction().await?)
            .await?)
    }

    /// Detach `provider` from `user`: Python's `unlink_oauth_account`.
    ///
    /// The password and the other links stay, so the account stays
    /// reachable (through the password reset when the password was
    /// generated). The caller commits.
    ///
    /// # Errors
    ///
    /// `404 OAUTH_ACCOUNT_NOT_LINKED` when that provider is not linked to
    /// this user; a `500` without `oauth_accounts`.
    pub async fn unlink_oauth_account(
        &self,
        session: &mut AuthSession,
        user: &U::Model,
        provider: &str,
    ) -> Result<(), AppError> {
        self.require_oauth_accounts("unlink_oauth_account")?;
        let deleted = Account::delete_many()
            .filter(AccountColumn::UserId.eq(user_id::<U>(user)))
            .filter(AccountColumn::Provider.eq(provider))
            .exec(session.transaction().await?)
            .await?;
        if deleted.rows_affected == 0 {
            return Err(OAuthAccountNotLinkedException {
                provider: provider.to_owned(),
            }
            .into());
        }
        Ok(())
    }
}
