//! Enter the application as one of its users, from the admin: the port
//! of `tempest_fastapi_sdk.admin.impersonation`.
//!
//! The admin does not know how the service signs its users in, so the
//! flow is split: the service hands
//! [`AdminRouterOptions::impersonate`](super::AdminRouterOptions::impersonate)
//! a handler per admin slug that turns the operator and the row into the
//! URL that opens the app as that row, and the admin owns everything
//! around it: the `Impersonate` permission, the confirmation page, the
//! refusal of a target that is itself an admin account, the single-use
//! form and the redirect.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use chrono::TimeDelta;
use serde_json::{Map, Value, json};

use super::entity::AdminRow;
use super::value::AdminValue;
use crate::auth::{ACCESS_TOKEN_TYPE, ACT_CLAIM, JwtUtils};
use crate::core::BoxFuture;
use crate::exceptions::AppError;

/// Default lifetime of the token [`make_jwt_impersonation_handler`] signs:
/// 15 minutes.
pub const ADMIN_IMPERSONATION_TTL: TimeDelta = TimeDelta::minutes(15);

/// Event name of the audit entry an impersonation writes.
pub const ADMIN_IMPERSONATION_EVENT: &str = "admin.impersonate";

/// Event name of the entry written when the handler fails after the
/// attempt.
pub const ADMIN_IMPERSONATION_FAILED_EVENT: &str = "admin.impersonate.failed";

/// Marker [`make_jwt_impersonation_handler`] replaces with the token.
pub const IMPERSONATION_TOKEN_PLACEHOLDER: &str = "{token}";

/// What an impersonation handler gets: the signed-in operator, its id as
/// the session stores it, and the row the operator asked to enter as,
/// already checked not to be an admin account.
#[derive(Clone, Debug)]
pub struct AdminImpersonation<P> {
    /// The signed-in admin principal.
    pub operator: P,
    /// [`AdminAuthBackend::principal_id`](super::AdminAuthBackend::principal_id)
    /// of the operator.
    pub operator_id: String,
    /// The row, every column of it.
    pub account: AdminRow,
}

/// `(operator, account) -> url`: where the browser goes to act as the
/// account; Python's `AdminImpersonateHandler`.
///
/// An `Err` re-renders the confirmation with its `message` (`400`). The
/// URL usually carries a credential, so the admin never logs it; an empty
/// URL is a programming error and answers `500`.
pub type AdminImpersonateHandler<P> = Arc<
    dyn Fn(AdminImpersonation<P>) -> BoxFuture<'static, Result<String, AppError>> + Send + Sync,
>;

/// The impersonation handlers by admin slug.
pub type AdminImpersonateHandlers<P> = BTreeMap<String, AdminImpersonateHandler<P>>;

/// A [`make_jwt_impersonation_handler`] call refused: Python's
/// `ValueError`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdminImpersonationError(pub String);

impl fmt::Display for AdminImpersonationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for AdminImpersonationError {}

/// Build an impersonation handler that signs a short access token.
///
/// The token carries `sub` (the row's `id`), `typ` set to
/// [`ACCESS_TOKEN_TYPE`], the row's `email` when it has one, and
/// `act = {"sub": <operator id>}`, the RFC 8693 actor claim, so the app can
/// tell an impersonated session from the user's own; `iat` and `exp` come
/// from [`JwtUtils::encode`] with `ttl`. The token replaces
/// [`IMPERSONATION_TOKEN_PLACEHOLDER`] in `redirect_url`; a fragment
/// (`#token={token}`) keeps it out of the app server's access log and the
/// `Referer`.
///
/// ```
/// use std::sync::Arc;
///
/// use tempest_rust_sdk::admin::{
///     ADMIN_IMPERSONATION_TTL, AdminImpersonation, AdminRow, AdminValue,
///     make_jwt_impersonation_handler,
/// };
/// use tempest_rust_sdk::auth::{JwtOptions, JwtUtils};
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let jwt = Arc::new(JwtUtils::new(
///     "an-app-secret-of-32-bytes-or-more!",
///     JwtOptions::default(),
/// ));
/// let handler = make_jwt_impersonation_handler::<String>(
///     Arc::clone(&jwt),
///     "https://app.example.com/enter#token={token}",
///     ADMIN_IMPERSONATION_TTL,
/// )
/// .unwrap();
/// let mut account = AdminRow::new();
/// account.insert("id".to_owned(), AdminValue::Text("7".to_owned()));
/// let url: String = handler(AdminImpersonation {
///     operator: "ana".to_owned(),
///     operator_id: "1".to_owned(),
///     account,
/// })
/// .await
/// .unwrap();
/// let token = url.rsplit("token=").next().unwrap();
/// let claims = jwt.decode(token).unwrap();
/// assert_eq!(claims["sub"], "7");
/// assert_eq!(claims["act"]["sub"], "1");
/// # }
/// ```
///
/// # Errors
///
/// [`AdminImpersonationError`] when `redirect_url` has no `{token}`
/// placeholder, or `ttl` is not positive.
pub fn make_jwt_impersonation_handler<P: Send + 'static>(
    jwt: Arc<JwtUtils>,
    redirect_url: impl Into<String>,
    ttl: TimeDelta,
) -> Result<AdminImpersonateHandler<P>, AdminImpersonationError> {
    let redirect_url: String = redirect_url.into();
    if !redirect_url.contains(IMPERSONATION_TOKEN_PLACEHOLDER) {
        return Err(AdminImpersonationError(format!(
            "make_jwt_impersonation_handler `redirect_url` must contain \
             {IMPERSONATION_TOKEN_PLACEHOLDER} where the token goes"
        )));
    }
    if ttl <= TimeDelta::zero() {
        return Err(AdminImpersonationError(
            "make_jwt_impersonation_handler `ttl` must be positive".to_owned(),
        ));
    }
    Ok(Arc::new(move |request: AdminImpersonation<P>| {
        let mut claims: Map<String, Value> = Map::new();
        let id: String = request
            .account
            .get("id")
            .map(AdminValue::python_str)
            .unwrap_or_default();
        claims.insert("sub".to_owned(), Value::from(id));
        claims.insert("typ".to_owned(), Value::from(ACCESS_TOKEN_TYPE));
        claims.insert(ACT_CLAIM.to_owned(), json!({"sub": request.operator_id}));
        if let Some(email) = request
            .account
            .get("email")
            .filter(|email| email.is_truthy())
        {
            claims.insert("email".to_owned(), Value::from(email.python_str()));
        }
        let token: String = jwt.encode(&claims, Some(ttl));
        let url: String = redirect_url.replace(IMPERSONATION_TOKEN_PLACEHOLDER, &token);
        Box::pin(async move { Ok(url) })
    }))
}
