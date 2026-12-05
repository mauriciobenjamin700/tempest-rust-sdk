//! Route gates on JWT claims: Python's `make_role_dependency` and
//! `make_permission_dependency`.
//!
//! Same shape as the bearer extractor (D15): [`RoleAuth`] /
//! [`PermissionAuth`] travel as request extensions and [`RoleToken`] /
//! [`PermissionToken`] read them. Each has its own extension type, so one
//! route can require a role and a permission at once.

use std::collections::HashSet;
use std::sync::Arc;

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use serde_json::{Map, Value};

use super::bearer::{BearerTokenAuth, BearerTokenOptions};
use super::jwt::JwtUtils;
use crate::exceptions::{AppError, ForbiddenException, MISSING_TOKEN_MESSAGE, missing_extension};
use crate::python::str_value;

/// The keyword arguments of Python's `make_role_dependency`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleOptions {
    /// The claim carrying the roles: a string or a list. Defaults to
    /// `"roles"`.
    pub roles_claim: String,
    /// Require every listed role instead of any. Defaults to `false`.
    pub require_all: bool,
    /// `detail` of the `401 UNAUTHORIZED` for a missing token or a refused
    /// type.
    pub unauthorized_message: String,
    /// `detail` of the `403 FORBIDDEN` when the roles do not satisfy the
    /// gate.
    pub forbidden_message: String,
}

impl Default for RoleOptions {
    fn default() -> Self {
        Self {
            roles_claim: "roles".to_owned(),
            require_all: false,
            unauthorized_message: MISSING_TOKEN_MESSAGE.to_owned(),
            forbidden_message: "Insufficient role for this operation".to_owned(),
        }
    }
}

#[derive(Debug)]
struct RoleInner {
    bearer: BearerTokenAuth,
    required: HashSet<String>,
    roles_claim: String,
    require_all: bool,
    forbidden_message: String,
}

/// The configuration [`RoleToken`] reads from the request extensions.
/// Cheap to clone.
///
/// ```
/// use std::sync::Arc;
/// use axum::{Extension, Router, routing::get};
/// use tempest_rust_sdk::auth::{JwtOptions, JwtUtils, RoleAuth, RoleOptions, RoleToken};
///
/// async fn reports(_: RoleToken) -> &'static str {
///     "ok"
/// }
///
/// let tokens = Arc::new(JwtUtils::new("s3cret-key-with-at-least-32-bytes!!", JwtOptions::default()));
/// let staff = RoleAuth::new(tokens, ["admin", "staff"], RoleOptions::default());
/// let app: Router = Router::new().route("/reports", get(reports)).layer(Extension(staff));
/// ```
#[derive(Debug, Clone)]
pub struct RoleAuth {
    inner: Arc<RoleInner>,
}

impl RoleAuth {
    /// Gate on `required_roles`, read from the access token.
    #[must_use]
    pub fn new<I, R>(tokens: Arc<JwtUtils>, required_roles: I, options: RoleOptions) -> Self
    where
        I: IntoIterator<Item = R>,
        R: Into<String>,
    {
        let bearer: BearerTokenAuth = BearerTokenAuth::new(
            tokens,
            BearerTokenOptions {
                error_message: options.unauthorized_message,
                ..BearerTokenOptions::default()
            },
        );
        Self {
            inner: Arc::new(RoleInner {
                bearer,
                required: required_roles.into_iter().map(Into::into).collect(),
                roles_claim: options.roles_claim,
                require_all: options.require_all,
                forbidden_message: options.forbidden_message,
            }),
        }
    }

    /// The claims of a token that satisfies the gate.
    ///
    /// # Errors
    ///
    /// As [`BearerTokenAuth::verify`], with
    /// [`RoleOptions::unauthorized_message`]; then `403 FORBIDDEN` with
    /// [`RoleOptions::forbidden_message`]. With no required role, "any"
    /// always refuses and "all" always passes, as in Python.
    pub fn verify(&self, parts: &Parts) -> Result<Map<String, Value>, AppError> {
        let inner: &RoleInner = &self.inner;
        let claims: Map<String, Value> = inner.bearer.verify(parts)?;
        let held: HashSet<String> = held_values(claims.get(&inner.roles_claim));
        let authorized: bool = if inner.require_all {
            inner.required.is_subset(&held)
        } else {
            !inner.required.is_disjoint(&held)
        };
        if authorized {
            Ok(claims)
        } else {
            Err(ForbiddenException {
                message: Some(inner.forbidden_message.clone()),
                ..ForbiddenException::default()
            }
            .into())
        }
    }
}

/// The values of the roles claim as Python reads them: a string is one
/// value, a list is `str()` of each item, an object is its keys, anything
/// else (a number, `null`, absent) is none.
fn held_values(raw: Option<&Value>) -> HashSet<String> {
    match raw {
        Some(Value::String(text)) => HashSet::from([text.clone()]),
        Some(Value::Array(items)) => items.iter().map(str_value).collect(),
        Some(Value::Object(entries)) => entries.keys().cloned().collect(),
        _ => HashSet::new(),
    }
}

/// The keyword arguments of Python's `make_permission_dependency`: the
/// [`RoleOptions`] with permission defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionOptions {
    /// The claim carrying the permissions. Defaults to `"permissions"`.
    pub permissions_claim: String,
    /// Require every listed permission. Defaults to `true`.
    pub require_all: bool,
    /// As [`RoleOptions::unauthorized_message`].
    pub unauthorized_message: String,
    /// As [`RoleOptions::forbidden_message`].
    pub forbidden_message: String,
}

impl Default for PermissionOptions {
    fn default() -> Self {
        Self {
            permissions_claim: "permissions".to_owned(),
            require_all: true,
            unauthorized_message: MISSING_TOKEN_MESSAGE.to_owned(),
            forbidden_message: "Insufficient permissions for this operation".to_owned(),
        }
    }
}

/// The configuration [`PermissionToken`] reads from the request
/// extensions: a [`RoleAuth`] over the permissions claim. Cheap to clone.
#[derive(Debug, Clone)]
pub struct PermissionAuth(RoleAuth);

impl PermissionAuth {
    /// Gate on `required_permissions`, read from the access token.
    #[must_use]
    pub fn new<I, R>(
        tokens: Arc<JwtUtils>,
        required_permissions: I,
        options: PermissionOptions,
    ) -> Self
    where
        I: IntoIterator<Item = R>,
        R: Into<String>,
    {
        Self(RoleAuth::new(
            tokens,
            required_permissions,
            RoleOptions {
                roles_claim: options.permissions_claim,
                require_all: options.require_all,
                unauthorized_message: options.unauthorized_message,
                forbidden_message: options.forbidden_message,
            },
        ))
    }

    /// The claims of a token that satisfies the gate.
    ///
    /// # Errors
    ///
    /// As [`RoleAuth::verify`].
    pub fn verify(&self, parts: &Parts) -> Result<Map<String, Value>, AppError> {
        self.0.verify(parts)
    }
}

/// The claims of a token that passed a [`RoleAuth`]: Python's
/// `Depends(make_role_dependency(...))`.
///
/// Reads the [`RoleAuth`] extension; without it the request fails with
/// `500`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleToken(pub Map<String, Value>);

impl<S: Send + Sync> FromRequestParts<S> for RoleToken {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let auth: RoleAuth = parts
            .extensions
            .get::<RoleAuth>()
            .cloned()
            .ok_or_else(|| missing_extension("RoleAuth"))?;
        auth.verify(parts).map(Self)
    }
}

/// The claims of a token that passed a [`PermissionAuth`]: Python's
/// `Depends(make_permission_dependency(...))`.
///
/// Reads the [`PermissionAuth`] extension; without it the request fails
/// with `500`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionToken(pub Map<String, Value>);

impl<S: Send + Sync> FromRequestParts<S> for PermissionToken {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let auth: PermissionAuth = parts
            .extensions
            .get::<PermissionAuth>()
            .cloned()
            .ok_or_else(|| missing_extension("PermissionAuth"))?;
        auth.verify(parts).map(Self)
    }
}
