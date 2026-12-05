//! Route guard for object-level permissions: Python's
//! `make_permission_checker`.
//!
//! The configuration, [`PermissionChecker`], travels as a request extension
//! (D15): a route sets it with `.route_layer(Extension(checker))` and the
//! [`Permitted`] extractor reads it.

use std::fmt;
use std::sync::Arc;

use axum::extract::FromRequestParts;
use axum::http::request::Parts;

use super::permissions::{PermissionFuture, PermissionObject, PermissionRegistry};
use crate::exceptions::AppError;

/// Resolves the current user from the request: Python's `get_user`
/// dependency. `Ok(None)` is an anonymous caller, which the check denies
/// with `403`; an `Err` (the `401` of a strict user extractor) answers as
/// is. `auth::JwtUser::getter` and `auth::JwtUser::soft_getter` build one.
pub type UserGetter<U> = Arc<
    dyn for<'a> Fn(&'a mut Parts) -> PermissionFuture<'a, Result<Option<U>, AppError>>
        + Send
        + Sync,
>;

/// Loads the target object from the request: Python's `get_object`
/// dependency. `Ok(None)` makes the check model-level, as Python's `None`
/// object does; an `Err` (a `404`) answers as is.
pub type ObjectGetter = Arc<
    dyn for<'a> Fn(
            &'a mut Parts,
        ) -> PermissionFuture<'a, Result<Option<Box<PermissionObject>>, AppError>>
        + Send
        + Sync,
>;

/// Build a [`UserGetter`] from a closure, so the compiler infers its
/// higher-ranked signature (a closure stored straight into the `Arc` does
/// not get one).
pub fn user_getter<U, F>(get_user: F) -> UserGetter<U>
where
    F: for<'a> Fn(&'a mut Parts) -> PermissionFuture<'a, Result<Option<U>, AppError>>
        + Send
        + Sync
        + 'static,
{
    Arc::new(get_user)
}

/// Build an [`ObjectGetter`] from a closure; see [`user_getter`].
pub fn object_getter<F>(get_object: F) -> ObjectGetter
where
    F: for<'a> Fn(
            &'a mut Parts,
        ) -> PermissionFuture<'a, Result<Option<Box<PermissionObject>>, AppError>>
        + Send
        + Sync
        + 'static,
{
    Arc::new(get_object)
}

/// The optional keyword arguments of Python's `make_permission_checker`.
#[derive(Clone, Default)]
pub struct PermissionCheckerOptions {
    /// Loader of the target object. `None` makes the guard model-level.
    pub get_object: Option<ObjectGetter>,
    /// `detail` of the `403`. `None` (or empty) answers
    /// `"Permission denied: <permission>"`.
    pub forbidden_message: Option<String>,
}

impl fmt::Debug for PermissionCheckerOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PermissionCheckerOptions")
            .field("get_object", &self.get_object.is_some())
            .field("forbidden_message", &self.forbidden_message)
            .finish()
    }
}

struct CheckerInner<U> {
    permission: String,
    get_user: UserGetter<U>,
    registry: Arc<PermissionRegistry<U>>,
    options: PermissionCheckerOptions,
}

/// The configuration [`Permitted`] reads from the request extensions: the
/// permission, how to load the user and the object, and the registry.
/// Cheap to clone.
///
/// ```
/// use std::sync::Arc;
/// use axum::extract::{FromRequestParts, Path};
/// use axum::{Extension, Router, routing::delete};
/// use tempest_rust_sdk::NotFoundException;
/// use tempest_rust_sdk::authz::{
///     AuthUser, PermissionChecker, PermissionCheckerOptions, PermissionRegistry, Permitted,
///     object_getter, user_getter,
/// };
///
/// struct User { id: u32 }
/// struct Order { owner_id: u32 }
///
/// impl AuthUser for User {
///     fn is_active(&self) -> bool { true }
///     fn is_admin(&self) -> bool { false }
/// }
///
/// let mut registry: PermissionRegistry<User> = PermissionRegistry::new();
/// registry.register("order.delete", |user: &User, order| {
///     order.and_then(|order| order.downcast_ref::<Order>()).is_some_and(|order| order.owner_id == user.id)
/// });
/// let get_user = user_getter(|_parts| Box::pin(async { Ok(Some(User { id: 7 })) }));
/// let get_order = object_getter(|parts| {
///     Box::pin(async move {
///         let Path(id): Path<u32> = Path::from_request_parts(parts, &())
///             .await
///             .map_err(|_| NotFoundException::default())?;
///         Ok(Some(Box::new(Order { owner_id: id }) as Box<_>))
///     })
/// });
/// let checker: PermissionChecker<User> = PermissionChecker::new(
///     "order.delete",
///     get_user,
///     Arc::new(registry),
///     PermissionCheckerOptions { get_object: Some(get_order), ..Default::default() },
/// );
///
/// async fn delete_order(Permitted(user): Permitted<User>) -> String {
///     user.id.to_string()
/// }
///
/// let app: Router = Router::new()
///     .route("/orders/{id}", delete(delete_order).route_layer(Extension(checker)));
/// ```
pub struct PermissionChecker<U> {
    inner: Arc<CheckerInner<U>>,
}

impl<U> Clone for PermissionChecker<U> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<U> fmt::Debug for PermissionChecker<U> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PermissionChecker")
            .field("permission", &self.inner.permission)
            .field("registry", &self.inner.registry)
            .field("options", &self.inner.options)
            .finish_non_exhaustive()
    }
}

impl<U: Send + Sync + 'static> PermissionChecker<U> {
    /// Enforce `permission`, loading the user with `get_user` and asking
    /// `registry`.
    #[must_use]
    pub fn new(
        permission: impl Into<String>,
        get_user: UserGetter<U>,
        registry: Arc<PermissionRegistry<U>>,
        options: PermissionCheckerOptions,
    ) -> Self {
        Self {
            inner: Arc::new(CheckerInner {
                permission: permission.into(),
                get_user,
                registry,
                options,
            }),
        }
    }

    /// The permission enforced.
    #[must_use]
    pub fn permission(&self) -> &str {
        &self.inner.permission
    }

    /// Load the user, then the object, then check: the order Python
    /// resolves the dependencies in.
    ///
    /// # Errors
    ///
    /// Whatever the getters answer (`401`, `404`), then `403 FORBIDDEN`
    /// when the permission is denied, an anonymous caller included.
    pub async fn check(&self, parts: &mut Parts) -> Result<Option<U>, AppError> {
        let inner: &CheckerInner<U> = &self.inner;
        let user: Option<U> = (inner.get_user)(parts).await?;
        let object: Option<Box<PermissionObject>> = match &inner.options.get_object {
            Some(get_object) => get_object(parts).await?,
            None => None,
        };
        inner
            .registry
            .check_permission(
                user.as_ref(),
                &inner.permission,
                object.as_deref(),
                inner.options.forbidden_message.as_deref(),
            )
            .await?;
        Ok(user)
    }
}

/// The user of a request that passed a [`PermissionChecker`]: Python's
/// `Depends(make_permission_checker(...))`, which also hands over the user.
///
/// Reads the `PermissionChecker<U>` extension and rejects as
/// [`PermissionChecker::check`]. Without the extension the request fails
/// with `500`. The registry denies an anonymous caller, so a request that
/// passes always has its user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Permitted<U>(pub U);

impl<S: Send + Sync, U: Send + Sync + 'static> FromRequestParts<S> for Permitted<U> {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let checker: PermissionChecker<U> = parts
            .extensions
            .get::<PermissionChecker<U>>()
            .cloned()
            .ok_or_else(|| crate::exceptions::missing_extension("PermissionChecker"))?;
        checker
            .check(parts)
            .await?
            .map(Self)
            .ok_or_else(AppError::default)
    }
}
