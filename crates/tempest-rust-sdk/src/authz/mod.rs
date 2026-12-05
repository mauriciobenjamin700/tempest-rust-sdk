//! Object-level authorization: Python's `tempest_fastapi_sdk.authz`.
//!
//! [`PermissionRegistry`] answers "may this user do this to this object?"
//! through registered rules, with a superuser bypass and a static
//! permission set as fallback. With the `api` feature,
//! [`PermissionChecker`] and the [`Permitted`] extractor gate a route on it
//! (Python's `make_permission_checker`).
//!
//! Python's `requires` decorator and its introspection helpers are not
//! ported: in Rust a guard is a function returning `Result`, composed with
//! `?`, and the contract violations `requires` catches at import time do
//! not compile. See D20 in `docs/internal/decisions.md`.

#[cfg(feature = "api")]
mod dependencies;
mod permissions;

#[cfg(feature = "api")]
pub use dependencies::{
    ObjectGetter, PermissionChecker, PermissionCheckerOptions, Permitted, UserGetter,
    object_getter, user_getter,
};
pub use permissions::{
    AuthUser, PermissionCheck, PermissionFuture, PermissionObject, PermissionRegistry,
    PermissionResolver, SuperuserPredicate,
};
