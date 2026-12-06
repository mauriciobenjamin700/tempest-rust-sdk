//! The account tables of the bundled auth flow: the port of
//! `tempest_fastapi_sdk.db.user_model`, `user_token_model`,
//! `user_refresh_token_model`, `user_recovery_code_model`,
//! `user_oauth_account_model` and `user_webauthn_credential_model`.
//!
//! The user table belongs to the service: declare it with
//! `#[model(name = "UserModel", user)]` and add your own columns. The token
//! tables are the shapes `make_user_token_model` and friends build in
//! Python, shipped as entities with the default table names.

pub mod user_oauth_account_model;
pub mod user_recovery_code_model;
pub mod user_refresh_token_model;
pub mod user_token_model;
pub mod user_webauthn_credential_model;

use sea_orm::{ActiveModelTrait, ActiveValue, Value};

use super::model::{TempestModel, stamp};

pub use user_token_model::UserTokenPurposeEnum;

/// An entity with the columns of the Python `BaseUserModel`.
///
/// Implemented by `#[model(..., user)]`, which also adds the columns. The
/// auth service reads and writes the account through these columns, so it
/// works on any user table that declares them, extra columns included.
pub trait BaseUserModel: TempestModel {
    /// `email`: the login identifier, unique and lowercased.
    fn email_column() -> Self::Column;
    /// `hashed_password`: the bcrypt hash.
    fn hashed_password_column() -> Self::Column;
    /// `is_admin`: whether the account reaches the admin site.
    fn is_admin_column() -> Self::Column;
    /// `last_login_at`: the most recent successful login.
    fn last_login_at_column() -> Self::Column;
    /// `email_verified_at`: when ownership of the current `email` was proven.
    fn email_verified_at_column() -> Self::Column;
}

/// [`stamp`] plus the two rules `BaseUserModel` adds.
///
/// On insert, `is_admin` left unset is `false`. On update, a change that
/// sets `email` without setting `email_verified_at` clears the proof, as
/// the Python `before_update` listener does: the timestamp vouches for one
/// mailbox, and once `email` points elsewhere it would vouch for a mailbox
/// nobody read. Use `ActiveValue::set_if_not_equals` (or leave the column
/// untouched) to keep the proof when the address does not move.
#[must_use]
pub fn stamp_user<E, A>(active: A, insert: bool) -> A
where
    E: BaseUserModel,
    A: ActiveModelTrait<Entity = E>,
{
    let mut active: A = stamp::<E, A>(active, insert);
    if insert {
        if active.get(E::is_admin_column()).is_not_set() {
            active.set(E::is_admin_column(), false.into());
        }
    } else if matches!(active.get(E::email_column()), ActiveValue::Set(_))
        && !matches!(
            active.get(E::email_verified_at_column()),
            ActiveValue::Set(_)
        )
    {
        active.set(
            E::email_verified_at_column(),
            Value::ChronoDateTimeUtc(None),
        );
    }
    active
}
