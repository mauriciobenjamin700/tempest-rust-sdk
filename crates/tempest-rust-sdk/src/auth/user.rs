//! The authenticated-user extractor: Python's `make_jwt_user_dependency`.
//!
//! [`JwtUserAuth`] (the bearer configuration plus a user loader) travels as
//! a request extension, as in D15; [`JwtUser`] and `Option<JwtUser<U>>`
//! read it. The loader is the single seam where a service maps the subject
//! claim to its user, so the crate never names a user model (D20).

use std::fmt;
use std::future::Future;
use std::sync::Arc;

use axum::extract::{FromRequestParts, OptionalFromRequestParts};
use axum::http::request::Parts;
use serde_json::{Map, Value};

use super::bearer::{
    BearerTokenAuth, BearerTokenOptions, INVALID_TOKEN_CHALLENGE, with_www_authenticate,
};
use super::jwt::JwtUtils;
use super::token_types::{ACCESS_TOKEN_TYPE, DEFAULT_LEGACY_TYPE_CLAIMS};
use crate::authz::{PermissionFuture, UserGetter, user_getter};
use crate::exceptions::{
    AppError, MISSING_TOKEN_MESSAGE, UnauthorizedException, missing_extension,
};

/// Maps a subject claim to the user: Python's `user_loader`.
///
/// Receives the claim value (any JSON but `null`). `Ok(None)` declines the
/// subject: `401` for [`JwtUser`], `None` for `Option<JwtUser<U>>`. An
/// `Err` answers as is in both, as a raising loader does in Python.
pub type UserLoader<U> =
    Arc<dyn Fn(Value) -> PermissionFuture<'static, Result<Option<U>, AppError>> + Send + Sync>;

/// The keyword arguments of Python's `make_jwt_user_dependency`.
///
/// `soft` is not a field: extract `Option<JwtUser<U>>`. `bearer_scheme`
/// and `session_dependency` are not ported (see the auth page).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JwtUserOptions {
    /// As [`BearerTokenOptions::cookie_name`].
    pub cookie_name: Option<String>,
    /// As [`BearerTokenOptions::query_param`].
    pub query_param: Option<String>,
    /// As [`BearerTokenOptions::accepted_typ`].
    pub accepted_typ: Vec<String>,
    /// As [`BearerTokenOptions::strict`].
    pub strict: bool,
    /// As [`BearerTokenOptions::legacy_claims`].
    pub legacy_claims: Vec<String>,
    /// The claim carrying the user id. Defaults to `"sub"`.
    pub subject_claim: String,
    /// `detail` of every `401 UNAUTHORIZED`: no token, refused type, no
    /// subject, subject declined by the loader.
    pub error_message: String,
}

impl Default for JwtUserOptions {
    fn default() -> Self {
        Self {
            cookie_name: None,
            query_param: None,
            accepted_typ: vec![ACCESS_TOKEN_TYPE.to_owned()],
            strict: false,
            legacy_claims: DEFAULT_LEGACY_TYPE_CLAIMS
                .iter()
                .map(|claim| (*claim).to_owned())
                .collect(),
            subject_claim: "sub".to_owned(),
            error_message: MISSING_TOKEN_MESSAGE.to_owned(),
        }
    }
}

struct UserInner<U> {
    bearer: BearerTokenAuth,
    user_loader: UserLoader<U>,
    subject_claim: String,
}

/// The configuration [`JwtUser`] reads from the request extensions.
/// Cheap to clone.
///
/// ```
/// use std::collections::HashMap;
/// use std::sync::Arc;
/// use axum::{Extension, Router, routing::get};
/// use tempest_rust_sdk::auth::{JwtOptions, JwtUser, JwtUserAuth, JwtUserOptions, JwtUtils};
///
/// #[derive(Clone)]
/// struct User { id: String }
///
/// let users: Arc<HashMap<String, User>> =
///     Arc::new(HashMap::from([("42".to_owned(), User { id: "42".to_owned() })]));
/// let tokens = Arc::new(JwtUtils::new("s3cret-key-with-at-least-32-bytes!!", JwtOptions::default()));
/// let auth: JwtUserAuth<User> = JwtUserAuth::new(
///     tokens,
///     move |subject| {
///         let users = Arc::clone(&users);
///         async move { Ok(subject.as_str().and_then(|id| users.get(id)).cloned()) }
///     },
///     JwtUserOptions::default(),
/// );
///
/// async fn me(JwtUser(user): JwtUser<User>) -> String {
///     user.id
/// }
///
/// let app: Router = Router::new().route("/me", get(me)).layer(Extension(auth));
/// ```
pub struct JwtUserAuth<U> {
    inner: Arc<UserInner<U>>,
}

impl<U> Clone for JwtUserAuth<U> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<U> fmt::Debug for JwtUserAuth<U> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("JwtUserAuth")
            .field("bearer", &self.inner.bearer)
            .field("subject_claim", &self.inner.subject_claim)
            .finish_non_exhaustive()
    }
}

impl<U: Send + Sync + 'static> JwtUserAuth<U> {
    /// Verify tokens with `tokens` and load users with `user_loader`.
    #[must_use]
    pub fn new<F, Fut>(tokens: Arc<JwtUtils>, user_loader: F, options: JwtUserOptions) -> Self
    where
        F: Fn(Value) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Option<U>, AppError>> + Send + 'static,
    {
        let bearer: BearerTokenAuth = BearerTokenAuth::new(
            tokens,
            BearerTokenOptions {
                cookie_name: options.cookie_name,
                query_param: options.query_param,
                accepted_typ: options.accepted_typ,
                strict: options.strict,
                legacy_claims: options.legacy_claims,
                error_message: options.error_message,
            },
        );
        let user_loader: UserLoader<U> = Arc::new(move |subject: Value| {
            let loading: Fut = user_loader(subject);
            Box::pin(loading) as PermissionFuture<'static, Result<Option<U>, AppError>>
        });
        Self {
            inner: Arc::new(UserInner {
                bearer,
                user_loader,
                subject_claim: options.subject_claim,
            }),
        }
    }

    /// The bearer configuration the token is read with.
    #[must_use]
    pub fn bearer(&self) -> &BearerTokenAuth {
        &self.inner.bearer
    }

    fn unauthorized(&self) -> AppError {
        with_www_authenticate(
            UnauthorizedException {
                message: Some(self.inner.bearer.options().error_message.clone()),
                ..UnauthorizedException::default()
            }
            .into(),
            INVALID_TOKEN_CHALLENGE,
        )
    }

    fn subject(&self, claims: &Map<String, Value>) -> Option<Value> {
        claims
            .get(&self.inner.subject_claim)
            .filter(|subject| !subject.is_null())
            .cloned()
    }

    /// The user of the request's token.
    ///
    /// # Errors
    ///
    /// As [`BearerTokenAuth::verify`]; `401 UNAUTHORIZED` with
    /// [`JwtUserOptions::error_message`] when the subject claim is absent or
    /// `null`, or the loader declines it; whatever the loader answers.
    pub async fn authenticate(&self, parts: &Parts) -> Result<U, AppError> {
        let claims: Map<String, Value> = self.inner.bearer.verify(parts)?;
        let subject: Value = self.subject(&claims).ok_or_else(|| self.unauthorized())?;
        (self.inner.user_loader)(subject)
            .await?
            .ok_or_else(|| self.unauthorized())
    }

    /// The user of the request's token, or `None` where
    /// [`authenticate`](Self::authenticate) answers `401`: Python's
    /// `soft=True`.
    ///
    /// # Errors
    ///
    /// Only what the loader answers.
    pub async fn authenticate_soft(&self, parts: &Parts) -> Result<Option<U>, AppError> {
        let Some(claims) = self.inner.bearer.verify_soft(parts) else {
            return Ok(None);
        };
        let Some(subject) = self.subject(&claims) else {
            return Ok(None);
        };
        (self.inner.user_loader)(subject).await
    }
}

/// The `JwtUserAuth<U>` extension of the request.
fn extension<U: Send + Sync + 'static>(parts: &Parts) -> Result<JwtUserAuth<U>, AppError> {
    parts
        .extensions
        .get::<JwtUserAuth<U>>()
        .cloned()
        .ok_or_else(|| missing_extension("JwtUserAuth"))
}

/// The authenticated user: Python's
/// `Depends(make_jwt_user_dependency(...))`.
///
/// Reads the `JwtUserAuth<U>` extension and rejects as
/// [`JwtUserAuth::authenticate`]; extract `Option<JwtUser<U>>` for Python's
/// `soft=True`. Without the extension the request fails with `500`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JwtUser<U>(pub U);

impl<U: Send + Sync + 'static> JwtUser<U> {
    /// A [`UserGetter`] for a `PermissionChecker`: the user of
    /// [`JwtUser`], `401` without one.
    #[must_use]
    pub fn getter() -> UserGetter<U> {
        user_getter(|parts: &mut Parts| {
            Box::pin(async move { extension::<U>(parts)?.authenticate(parts).await.map(Some) })
        })
    }

    /// A [`UserGetter`] for a `PermissionChecker`: the user of
    /// `Option<JwtUser<U>>`, so an anonymous caller is a `403`.
    #[must_use]
    pub fn soft_getter() -> UserGetter<U> {
        user_getter(|parts: &mut Parts| {
            Box::pin(async move { extension::<U>(parts)?.authenticate_soft(parts).await })
        })
    }
}

impl<S: Send + Sync, U: Send + Sync + 'static> FromRequestParts<S> for JwtUser<U> {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        extension::<U>(parts)?.authenticate(parts).await.map(Self)
    }
}

impl<S: Send + Sync, U: Send + Sync + 'static> OptionalFromRequestParts<S> for JwtUser<U> {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        _state: &S,
    ) -> Result<Option<Self>, Self::Rejection> {
        Ok(extension::<U>(parts)?
            .authenticate_soft(parts)
            .await?
            .map(Self))
    }
}
