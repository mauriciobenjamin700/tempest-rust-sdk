//! Imperative guards for an already-loaded user: Python's
//! `tempest_fastapi_sdk.auth.guards`.
//!
//! They run inside a handler, a service or a controller, where the domain
//! user is at hand. Each guard takes `Option<U>` (the soft user of
//! `Option<JwtUser<U>>`), answers an [`AppError`] on refusal (`401` without
//! a user, `403` without the attribute, by default) and returns the user,
//! no longer optional, on success. Guards compose with `?`:
//!
//! ```
//! use tempest_rust_sdk::AppError;
//! use tempest_rust_sdk::auth::{GuardOptions, require_active, require_admin};
//! use tempest_rust_sdk::authz::AuthUser;
//!
//! struct User { active: bool, admin: bool }
//!
//! impl AuthUser for User {
//!     fn is_active(&self) -> bool { self.active }
//!     fn is_admin(&self) -> bool { self.admin }
//! }
//!
//! fn close_month(user: Option<User>) -> Result<User, AppError> {
//!     let user: User = require_active(user, GuardOptions::default())?;
//!     require_admin(Some(user), GuardOptions::default())
//! }
//!
//! assert_eq!(close_month(None).err().unwrap().status_code, 401);
//! assert_eq!(close_month(Some(User { active: true, admin: false })).err().unwrap().code, "FORBIDDEN");
//! assert!(close_month(Some(User { active: true, admin: true })).is_ok());
//! ```
//!
//! The refusal is a parameter because the SDK treats `code` as the
//! contract: a service that declared `USER_IS_NOT_ADMIN` keeps its code by
//! passing its own [`GuardException`].

use std::sync::Arc;

use crate::authz::AuthUser;
use crate::exceptions::{AppError, ForbiddenException, UnauthorizedException};

/// Factory of a guard's refusal: Python's `GuardException`. A plain
/// function pointer, so a non-capturing closure
/// (`|| UserIsNotAdminError.into()`) fits.
pub type GuardException = fn() -> AppError;

/// A guard built by [`make_flag_guard`] or [`make_value_guard`]: Python's
/// `FlagGuard`. Call it with the optional user.
pub type FlagGuard<U> = Arc<dyn Fn(Option<U>) -> Result<U, AppError> + Send + Sync>;

/// The keyword arguments of Python's `require_active` / `require_admin`.
#[derive(Debug, Clone, Copy, Default)]
pub struct GuardOptions {
    /// Refusal when the attribute is false. `None`: `403 FORBIDDEN` with
    /// the SDK's English message.
    pub exception: Option<GuardException>,
    /// Refusal when there is no user. `None`: the default of
    /// [`require_authenticated`].
    pub unauthenticated: Option<GuardException>,
}

/// Assert that a subject is present: Python's `require_authenticated`.
///
/// The subject is any type, user model or not: the guard only rejects
/// `None`.
///
/// # Errors
///
/// When `user` is `None`: `exception()`, or `401 UNAUTHORIZED`
/// `"Authentication required"`.
pub fn require_authenticated<S>(
    user: Option<S>,
    exception: Option<GuardException>,
) -> Result<S, AppError> {
    user.ok_or_else(|| {
        exception.map_or_else(
            || {
                UnauthorizedException {
                    message: Some("Authentication required".to_owned()),
                    ..UnauthorizedException::default()
                }
                .into()
            },
            |exception| exception(),
        )
    })
}

/// The `403 FORBIDDEN` with `message`, unless `exception` overrides it.
fn forbidden(exception: Option<GuardException>, message: &str) -> AppError {
    exception.map_or_else(
        || {
            ForbiddenException {
                message: Some(message.to_owned()),
                ..ForbiddenException::default()
            }
            .into()
        },
        |exception| exception(),
    )
}

/// Assert that a user is present **and** active: Python's
/// `require_active`.
///
/// # Errors
///
/// No user: as [`require_authenticated`] with
/// [`GuardOptions::unauthenticated`]. Inactive: [`GuardOptions::exception`],
/// or `403 FORBIDDEN` `"User account is inactive"`.
pub fn require_active<U: AuthUser>(user: Option<U>, options: GuardOptions) -> Result<U, AppError> {
    let user: U = require_authenticated(user, options.unauthenticated)?;
    if user.is_active() {
        Ok(user)
    } else {
        Err(forbidden(options.exception, "User account is inactive"))
    }
}

/// Assert that a user is present **and** an administrator: Python's
/// `require_admin`.
///
/// # Errors
///
/// No user: as [`require_authenticated`] with
/// [`GuardOptions::unauthenticated`]. Not an admin:
/// [`GuardOptions::exception`], or `403 FORBIDDEN`
/// `"Admin privileges required"`.
pub fn require_admin<U: AuthUser>(user: Option<U>, options: GuardOptions) -> Result<U, AppError> {
    let user: U = require_authenticated(user, options.unauthenticated)?;
    if user.is_admin() {
        Ok(user)
    } else {
        Err(forbidden(options.exception, "Admin privileges required"))
    }
}

/// Build a guard asserting a boolean attribute the SDK does not model
/// (`is_staff`, `is_producer`): Python's `make_flag_guard`.
///
/// Python names the attribute (`"is_staff"`); here `flag` reads it, so a
/// typo is a compile error instead of a refusal.
///
/// ```
/// use tempest_rust_sdk::{AppError, AppException, ForbiddenException};
/// use tempest_rust_sdk::auth::{FlagGuard, make_flag_guard};
///
/// #[derive(Debug, AppException)]
/// #[app_exception(parent = ForbiddenException, code = "USER_IS_NOT_STAFF", message = "Only staff")]
/// struct UserIsNotStaffError;
///
/// struct User { is_staff: bool }
///
/// let require_staff: FlagGuard<User> =
///     make_flag_guard(|user: &User| user.is_staff, || UserIsNotStaffError.into(), None);
/// assert_eq!(require_staff(Some(User { is_staff: false })).err().unwrap().code, "USER_IS_NOT_STAFF");
/// assert!(require_staff(Some(User { is_staff: true })).is_ok());
/// ```
pub fn make_flag_guard<U, F>(
    flag: F,
    exception: GuardException,
    unauthenticated: Option<GuardException>,
) -> FlagGuard<U>
where
    F: Fn(&U) -> bool + Send + Sync + 'static,
{
    Arc::new(move |user: Option<U>| {
        let user: U = require_authenticated(user, unauthenticated)?;
        if flag(&user) {
            Ok(user)
        } else {
            Err(exception())
        }
    })
}

/// Build a guard asserting that a column of the user holds one of
/// `allowed` (`role == Role::Staff`, a plan, a tier): Python's
/// `make_value_guard`.
///
/// `column` reads the value; `None` (Python's missing attribute or `NULL`)
/// is refused like a value outside `allowed`. `allowed` is copied when the
/// guard is built.
pub fn make_value_guard<U, V, F>(
    column: F,
    allowed: impl IntoIterator<Item = V>,
    exception: GuardException,
    unauthenticated: Option<GuardException>,
) -> FlagGuard<U>
where
    V: PartialEq + Send + Sync + 'static,
    F: Fn(&U) -> Option<V> + Send + Sync + 'static,
{
    let permitted: Vec<V> = allowed.into_iter().collect();
    Arc::new(move |user: Option<U>| {
        let user: U = require_authenticated(user, unauthenticated)?;
        if column(&user).is_some_and(|value| permitted.contains(&value)) {
            Ok(user)
        } else {
            Err(exception())
        }
    })
}
