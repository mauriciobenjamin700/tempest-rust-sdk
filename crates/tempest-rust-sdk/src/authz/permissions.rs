//! Object-level permissions: Python's `tempest_fastapi_sdk.authz.permissions`.
//!
//! A static role or permission claim answers "does this token carry
//! `orders:write`?". It cannot answer "may **this** user edit **this**
//! order?": that depends on the row. [`PermissionRegistry`] adds the object
//! level. Register a predicate per permission and ask the registry.
//!
//! Resolution order of [`PermissionRegistry::has_perm`]:
//!
//! 1. no user: denied;
//! 2. the superuser predicate (default: [`AuthUser::is_admin`]): granted;
//! 3. rules registered for the permission:
//!    * with an object, granted when **any** rule grants, denied otherwise
//!      (rules are authoritative for the object level);
//!    * without an object, granted when any rule (called with `None`)
//!      grants **or** the static permission set holds the permission;
//! 4. no rule: the static permission set (default:
//!    [`AuthUser::permissions`]).
//!
//! A rule key matches by exact string, by a trailing `.*` (`"order.*"`
//! covers `"order.delete"`) or by the global `"*"`.

use std::any::Any;
use std::collections::HashSet;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use crate::exceptions::{AppError, ForbiddenException};

/// A boxed, `Send` future borrowing for `'a`: the return type of the async
/// predicates the registry stores.
pub type PermissionFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The object of an object-level check. Rules downcast it to the type they
/// know with [`downcast_ref`](https://doc.rust-lang.org/std/any/trait.Any.html).
pub type PermissionObject = dyn Any + Send + Sync;

/// A rule deciding one permission for a `(user, object)` pair: Python's
/// `PermissionCheck`. The object is `None` for a model-level check.
pub type PermissionCheck<U> = Arc<
    dyn for<'a> Fn(&'a U, Option<&'a PermissionObject>) -> PermissionFuture<'a, bool> + Send + Sync,
>;

/// Resolves the static, object-independent permission set of a user:
/// Python's `PermissionResolver`.
pub type PermissionResolver<U> =
    Arc<dyn for<'a> Fn(&'a U) -> PermissionFuture<'a, HashSet<String>> + Send + Sync>;

/// Decides whether a user bypasses every check: Python's
/// `SuperuserPredicate`. Always synchronous, as in Python.
pub type SuperuserPredicate<U> = Arc<dyn Fn(&U) -> bool + Send + Sync>;

/// The attributes of Python's `BaseUserModel` that authorization reads.
///
/// [`PermissionRegistry::new`] reads [`is_admin`](Self::is_admin) as the
/// superuser bypass and [`permissions`](Self::permissions) as the static
/// set; the guards of `auth` read [`is_active`](Self::is_active) and
/// `is_admin`.
pub trait AuthUser {
    /// Whether the account is active.
    fn is_active(&self) -> bool;

    /// Whether the user is an administrator.
    fn is_admin(&self) -> bool;

    /// The static permission strings the user holds. Defaults to none, as
    /// Python's default resolver does for a user without `permissions`.
    fn permissions(&self) -> HashSet<String> {
        HashSet::new()
    }
}

/// A registry of object-level permission rules: Python's
/// `PermissionRegistry`.
///
/// There is no process-wide default registry: build one at startup, wrap it
/// in an [`Arc`] and share it (an `Extension`, the state, a
/// [`PermissionChecker`](crate::authz::PermissionChecker)).
///
/// ```
/// use std::collections::HashSet;
/// use tempest_rust_sdk::authz::{AuthUser, PermissionRegistry};
///
/// struct User { id: u32, admin: bool }
/// struct Order { owner_id: u32 }
///
/// impl AuthUser for User {
///     fn is_active(&self) -> bool { true }
///     fn is_admin(&self) -> bool { self.admin }
/// }
///
/// let mut registry: PermissionRegistry<User> = PermissionRegistry::new();
/// registry.register("order.delete", |user: &User, order| {
///     order
///         .and_then(|order| order.downcast_ref::<Order>())
///         .is_some_and(|order| order.owner_id == user.id)
/// });
///
/// let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
/// let owner = User { id: 7, admin: false };
/// let order = Order { owner_id: 7 };
/// assert!(runtime.block_on(registry.has_perm(Some(&owner), "order.delete", Some(&order))));
/// assert!(!runtime.block_on(registry.has_perm(Some(&User { id: 8, admin: false }), "order.delete", Some(&order))));
/// ```
pub struct PermissionRegistry<U> {
    is_superuser: SuperuserPredicate<U>,
    permission_resolver: PermissionResolver<U>,
    rules: Vec<(String, Vec<PermissionCheck<U>>)>,
}

impl<U> fmt::Debug for PermissionRegistry<U> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PermissionRegistry")
            .field(
                "rules",
                &self
                    .rules
                    .iter()
                    .map(|(pattern, checks)| (pattern.as_str(), checks.len()))
                    .collect::<Vec<(&str, usize)>>(),
            )
            .finish_non_exhaustive()
    }
}

impl<U: AuthUser + Send + Sync + 'static> Default for PermissionRegistry<U> {
    fn default() -> Self {
        Self::new()
    }
}

impl<U: AuthUser + Send + Sync + 'static> PermissionRegistry<U> {
    /// A registry with Python's defaults: [`AuthUser::is_admin`] bypasses,
    /// [`AuthUser::permissions`] is the static set.
    #[must_use]
    pub fn new() -> Self {
        Self::from_predicates(|user: &U| user.is_admin(), static_permissions::<U>)
    }
}

impl<U: Send + Sync + 'static> PermissionRegistry<U> {
    /// A registry with the given superuser predicate and static resolver,
    /// for a user type that does not implement [`AuthUser`]: Python's
    /// `PermissionRegistry(is_superuser=..., permission_resolver=...)`.
    #[must_use]
    pub fn from_predicates<P, R>(is_superuser: P, permission_resolver: R) -> Self
    where
        P: Fn(&U) -> bool + Send + Sync + 'static,
        R: for<'a> Fn(&'a U) -> PermissionFuture<'a, HashSet<String>> + Send + Sync + 'static,
    {
        Self {
            is_superuser: Arc::new(is_superuser),
            permission_resolver: Arc::new(permission_resolver),
            rules: Vec::new(),
        }
    }

    /// Replace the superuser predicate.
    #[must_use]
    pub fn with_superuser<P>(mut self, is_superuser: P) -> Self
    where
        P: Fn(&U) -> bool + Send + Sync + 'static,
    {
        self.is_superuser = Arc::new(is_superuser);
        self
    }

    /// Replace the static permission resolver.
    #[must_use]
    pub fn with_permission_resolver<R>(mut self, permission_resolver: R) -> Self
    where
        R: for<'a> Fn(&'a U) -> PermissionFuture<'a, HashSet<String>> + Send + Sync + 'static,
    {
        self.permission_resolver = Arc::new(permission_resolver);
        self
    }

    /// Register a synchronous rule for `permission` (or a `*` pattern).
    pub fn register<F>(&mut self, permission: impl Into<String>, check: F)
    where
        F: Fn(&U, Option<&PermissionObject>) -> bool + Send + Sync + 'static,
    {
        self.register_async(permission, move |user, object| {
            Box::pin(std::future::ready(check(user, object)))
        });
    }

    /// Register an asynchronous rule for `permission` (or a `*` pattern).
    pub fn register_async<F>(&mut self, permission: impl Into<String>, check: F)
    where
        F: for<'a> Fn(&'a U, Option<&'a PermissionObject>) -> PermissionFuture<'a, bool>
            + Send
            + Sync
            + 'static,
    {
        let permission: String = permission.into();
        let check: PermissionCheck<U> = Arc::new(check);
        if let Some((_, checks)) = self
            .rules
            .iter_mut()
            .find(|(pattern, _)| *pattern == permission)
        {
            checks.push(check);
        } else {
            self.rules.push((permission, vec![check]));
        }
    }

    /// Drop every registered rule.
    pub fn clear(&mut self) {
        self.rules.clear();
    }

    /// Whether `user` holds `permission` on `object` (`None`: model-level).
    /// See the module documentation for the resolution order.
    pub async fn has_perm(
        &self,
        user: Option<&U>,
        permission: &str,
        object: Option<&PermissionObject>,
    ) -> bool {
        let Some(user) = user else {
            return false;
        };
        if (self.is_superuser)(user) {
            return true;
        }
        let rules: Vec<&PermissionCheck<U>> = self
            .rules
            .iter()
            .filter(|(pattern, _)| matches(pattern, permission))
            .flat_map(|(_, checks)| checks)
            .collect();
        if !rules.is_empty() {
            for check in rules {
                if check(user, object).await {
                    return true;
                }
            }
            if object.is_some() {
                return false;
            }
        }
        (self.permission_resolver)(user).await.contains(permission)
    }

    /// `Ok` when the permission holds.
    ///
    /// # Errors
    ///
    /// `403 FORBIDDEN` with `message`, or `"Permission denied:
    /// <permission>"` when `message` is `None` or empty.
    pub async fn check_permission(
        &self,
        user: Option<&U>,
        permission: &str,
        object: Option<&PermissionObject>,
        message: Option<&str>,
    ) -> Result<(), AppError> {
        if self.has_perm(user, permission, object).await {
            return Ok(());
        }
        let message: String = message
            .filter(|message| !message.is_empty())
            .map_or_else(|| format!("Permission denied: {permission}"), str::to_owned);
        Err(ForbiddenException {
            message: Some(message),
            ..ForbiddenException::default()
        }
        .into())
    }
}

/// Python's default resolver: [`AuthUser::permissions`].
fn static_permissions<U: AuthUser>(user: &U) -> PermissionFuture<'_, HashSet<String>> {
    Box::pin(std::future::ready(user.permissions()))
}

/// Whether the rule key `pattern` covers `permission`: `"*"` covers
/// everything, a trailing `".*"` covers the dotted prefix, anything else
/// matches exactly.
fn matches(pattern: &str, permission: &str) -> bool {
    if pattern == "*" || pattern == permission {
        return true;
    }
    pattern
        .strip_suffix('*')
        .filter(|prefix| prefix.ends_with('.'))
        .is_some_and(|prefix| permission.starts_with(prefix))
}
