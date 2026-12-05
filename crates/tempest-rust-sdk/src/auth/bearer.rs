//! Bearer-token extractors: Python's `make_bearer_token_dependency` and
//! `make_mfa_required_dependency`.
//!
//! The configuration ([`BearerTokenAuth`], [`MfaRequiredAuth`]) travels as a
//! request extension, so a router sets it once with
//! `.layer(Extension(auth))` and a route that takes another kind of token
//! overrides it with `.route_layer(Extension(other))`. The extractors
//! ([`BearerToken`], `Option<BearerToken>`, [`MfaToken`]) read it from
//! there. See D15 in `docs/internal/decisions.md`.

use std::sync::Arc;

use axum::extract::{FromRequestParts, OptionalFromRequestParts};
use axum::http::HeaderValue;
use axum::http::header::{AUTHORIZATION, COOKIE};
use axum::http::request::Parts;
use serde_json::{Map, Value};

use super::jwt::JwtUtils;
use super::token_types::{
    ACCESS_TOKEN_TYPE, MFA_AMR_METHODS, TokenTypeOptions, token_amr, token_type_allowed,
};
use crate::exceptions::{
    AppError, AppException, MISSING_TOKEN_MESSAGE, MfaRequiredException, UnauthorizedException,
};
use crate::python::strip;
use crate::schemas::input::query_pairs;

/// The keyword arguments of Python's `make_bearer_token_dependency`.
///
/// `soft` is not a field: extract `Option<BearerToken>` instead of
/// `BearerToken`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BearerTokenOptions {
    /// Cookie read when the `Authorization` header carries no bearer token.
    pub cookie_name: Option<String>,
    /// Query-string parameter read when the header and the cookie are both
    /// absent. Only for short-lived tokens: a query string leaks into access
    /// logs, the browser history and `Referer`.
    pub query_param: Option<String>,
    /// Token types accepted, matched against `typ`. Defaults to
    /// [`ACCESS_TOKEN_TYPE`]: a refresh or MFA-pending token is refused.
    pub accepted_typ: Vec<String>,
    /// Refuse a token with no recognizable type marker. See
    /// [`token_type_allowed`].
    pub strict: bool,
    /// Extra claim names to read the type from when `typ` is absent.
    pub legacy_claims: Vec<String>,
    /// `detail` of the `401 UNAUTHORIZED` for a missing token or a refused
    /// type.
    pub error_message: String,
}

impl Default for BearerTokenOptions {
    fn default() -> Self {
        Self {
            cookie_name: None,
            query_param: None,
            accepted_typ: vec![ACCESS_TOKEN_TYPE.to_owned()],
            strict: false,
            legacy_claims: Vec::new(),
            error_message: MISSING_TOKEN_MESSAGE.to_owned(),
        }
    }
}

#[derive(Debug)]
struct BearerInner {
    tokens: Arc<JwtUtils>,
    options: BearerTokenOptions,
}

/// The configuration [`BearerToken`] reads from the request extensions:
/// the JWT helper plus [`BearerTokenOptions`]. Cheap to clone.
///
/// ```
/// use std::sync::Arc;
/// use axum::{Extension, Json, Router, routing::get};
/// use serde_json::{Map, Value};
/// use tempest_rust_sdk::auth::{BearerToken, BearerTokenAuth, BearerTokenOptions, JwtOptions, JwtUtils};
///
/// async fn me(BearerToken(claims): BearerToken) -> Json<Map<String, Value>> {
///     Json(claims)
/// }
///
/// let tokens = Arc::new(JwtUtils::new("s3cret-key-with-at-least-32-bytes!!", JwtOptions::default()));
/// let auth = BearerTokenAuth::new(tokens, BearerTokenOptions::default());
/// let app: Router = Router::new().route("/me", get(me)).layer(Extension(auth));
/// ```
#[derive(Debug, Clone)]
pub struct BearerTokenAuth {
    inner: Arc<BearerInner>,
}

impl BearerTokenAuth {
    /// Verify tokens with `tokens`, configured by `options`.
    #[must_use]
    pub fn new(tokens: Arc<JwtUtils>, options: BearerTokenOptions) -> Self {
        Self {
            inner: Arc::new(BearerInner { tokens, options }),
        }
    }

    /// The JWT helper.
    #[must_use]
    pub fn tokens(&self) -> &JwtUtils {
        &self.inner.tokens
    }

    /// The options in use.
    #[must_use]
    pub fn options(&self) -> &BearerTokenOptions {
        &self.inner.options
    }

    /// The raw token: the `Authorization: Bearer` header, then the cookie,
    /// then the query parameter, first hit wins.
    fn raw_token(&self, parts: &Parts) -> Option<String> {
        let options: &BearerTokenOptions = &self.inner.options;
        bearer_credentials(parts)
            .or_else(|| {
                options
                    .cookie_name
                    .as_deref()
                    .and_then(|name| cookie(parts, name))
            })
            .or_else(|| {
                let name: &str = options.query_param.as_deref()?;
                query_pairs(parts.uri.query()?)
                    .into_iter()
                    .rev()
                    .find_map(|(key, value)| (key == name).then_some(value))
            })
    }

    fn type_allowed(&self, claims: &Map<String, Value>) -> bool {
        let options: &BearerTokenOptions = &self.inner.options;
        token_type_allowed(
            claims,
            &options.accepted_typ,
            TokenTypeOptions {
                strict: options.strict,
                legacy_claims: &options.legacy_claims,
            },
        )
    }

    fn unauthorized(&self) -> AppError {
        UnauthorizedException {
            message: Some(self.inner.options.error_message.clone()),
            ..UnauthorizedException::default()
        }
        .into()
    }

    /// The claims of the request's token.
    ///
    /// # Errors
    ///
    /// `401 UNAUTHORIZED` with [`BearerTokenOptions::error_message`] when no
    /// token is found or its type is refused; `401 INVALID_TOKEN` or
    /// `401 TOKEN_EXPIRED` when it does not verify.
    pub fn verify(&self, parts: &Parts) -> Result<Map<String, Value>, AppError> {
        let raw: String = self.raw_token(parts).ok_or_else(|| self.unauthorized())?;
        let claims: Map<String, Value> = self.inner.tokens.decode(&raw)?;
        if self.type_allowed(&claims) {
            Ok(claims)
        } else {
            Err(self.unauthorized())
        }
    }

    /// The claims of the request's token, or `None` when it is missing,
    /// does not verify or has a refused type: Python's `soft=True`.
    #[must_use]
    pub fn verify_soft(&self, parts: &Parts) -> Option<Map<String, Value>> {
        let raw: String = self.raw_token(parts)?;
        self.inner
            .tokens
            .decode_or_none(&raw)
            .filter(|claims| self.type_allowed(claims))
    }
}

/// A header value as Starlette reads it: Latin-1.
fn latin1(value: &HeaderValue) -> String {
    value.as_bytes().iter().copied().map(char::from).collect()
}

/// The credentials of `Authorization: Bearer <token>`, as FastAPI's
/// `HTTPBearer(auto_error=False)`: the scheme ends at the first space and
/// matches case-insensitively, the credentials are stripped, and an empty
/// part is no token.
fn bearer_credentials(parts: &Parts) -> Option<String> {
    let header: String = latin1(parts.headers.get(AUTHORIZATION)?);
    let (scheme, rest): (&str, &str) = header.split_once(' ').unwrap_or((header.as_str(), ""));
    let credentials: &str = strip(rest);
    if scheme.is_empty() || credentials.is_empty() || scheme.to_lowercase() != "bearer" {
        return None;
    }
    Some(credentials.to_owned())
}

/// The cookie `name`, as Starlette's `request.cookies`: every `Cookie`
/// header split on `;`, the last pair with the name wins, and a quoted
/// value is unquoted as `http.cookies._unquote` does.
fn cookie(parts: &Parts, name: &str) -> Option<String> {
    let mut found: Option<String> = None;
    for header in parts.headers.get_all(COOKIE) {
        for chunk in latin1(header).split(';') {
            let (key, value): (&str, &str) = chunk.split_once('=').unwrap_or(("", chunk));
            let (key, value): (&str, &str) = (strip(key), strip(value));
            if (!key.is_empty() || !value.is_empty()) && key == name {
                found = Some(unquote_cookie(value));
            }
        }
    }
    found
}

/// Python's `http.cookies._unquote`: a value in double quotes loses them,
/// `\ooo` (octal, first digit 0-3) becomes that character and `\c` becomes
/// `c`.
fn unquote_cookie(value: &str) -> String {
    let Some(inner) = value
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
    else {
        return value.to_owned();
    };
    let characters: Vec<char> = inner.chars().collect();
    let mut unquoted: String = String::with_capacity(inner.len());
    let mut index: usize = 0;
    while index < characters.len() {
        let current: char = characters[index];
        if current != '\\' {
            unquoted.push(current);
            index += 1;
            continue;
        }
        let octal: Option<char> = characters
            .get(index + 1..index + 4)
            .filter(|digits| {
                ('0'..='3').contains(&digits[0])
                    && ('0'..='7').contains(&digits[1])
                    && ('0'..='7').contains(&digits[2])
            })
            .and_then(|digits| u32::from_str_radix(&digits.iter().collect::<String>(), 8).ok())
            .and_then(char::from_u32);
        if let Some(decoded) = octal {
            unquoted.push(decoded);
            index += 4;
        } else if let Some(&escaped) = characters.get(index + 1).filter(|next| **next != '\n') {
            unquoted.push(escaped);
            index += 2;
        } else {
            unquoted.push(current);
            index += 1;
        }
    }
    unquoted
}

/// The configuration missing from the extensions: a wiring error, `500`.
fn missing_extension(name: &str) -> AppError {
    tracing::error!(
        extension = name,
        "the extractor needs the extension; add .layer(Extension(...))"
    );
    AppError::default()
}

/// The decoded claims of the request's bearer token: Python's
/// `Depends(make_bearer_token_dependency(...))`.
///
/// Reads the [`BearerTokenAuth`] extension. Rejects as
/// [`BearerTokenAuth::verify`]; extract `Option<BearerToken>` for Python's
/// `soft=True`, which is `None` instead of the `401`. Without the extension
/// the request fails with `500`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BearerToken(pub Map<String, Value>);

impl<S: Send + Sync> FromRequestParts<S> for BearerToken {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let auth: BearerTokenAuth = parts
            .extensions
            .get::<BearerTokenAuth>()
            .cloned()
            .ok_or_else(|| missing_extension("BearerTokenAuth"))?;
        auth.verify(parts).map(Self)
    }
}

impl<S: Send + Sync> OptionalFromRequestParts<S> for BearerToken {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        _state: &S,
    ) -> Result<Option<Self>, Self::Rejection> {
        let auth: BearerTokenAuth = parts
            .extensions
            .get::<BearerTokenAuth>()
            .cloned()
            .ok_or_else(|| missing_extension("BearerTokenAuth"))?;
        Ok(auth.verify_soft(parts).map(Self))
    }
}

/// The keyword arguments of Python's `make_mfa_required_dependency`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MfaRequiredOptions {
    /// `amr` values that count as a second factor. Defaults to
    /// [`MFA_AMR_METHODS`] (`otp`); add `hwk` when a passkey login should
    /// pass.
    pub methods: Vec<String>,
    /// Cookie read when the `Authorization` header carries no bearer token.
    pub cookie_name: Option<String>,
    /// As [`BearerTokenOptions::strict`].
    pub strict: bool,
    /// As [`BearerTokenOptions::legacy_claims`].
    pub legacy_claims: Vec<String>,
    /// `detail` of the `401 UNAUTHORIZED` for a missing token or a refused
    /// type.
    pub unauthorized_message: String,
    /// `detail` of the `403 MFA_REQUIRED` for a valid token without a
    /// second factor.
    pub forbidden_message: String,
}

impl Default for MfaRequiredOptions {
    fn default() -> Self {
        Self {
            methods: MFA_AMR_METHODS
                .iter()
                .map(|method| (*method).to_owned())
                .collect(),
            cookie_name: None,
            strict: false,
            legacy_claims: Vec::new(),
            unauthorized_message: MISSING_TOKEN_MESSAGE.to_owned(),
            forbidden_message: MfaRequiredException::MESSAGE.to_owned(),
        }
    }
}

#[derive(Debug)]
struct MfaInner {
    bearer: BearerTokenAuth,
    methods: Vec<String>,
    forbidden_message: String,
}

/// The configuration [`MfaToken`] reads from the request extensions.
/// Cheap to clone.
#[derive(Debug, Clone)]
pub struct MfaRequiredAuth {
    inner: Arc<MfaInner>,
}

impl MfaRequiredAuth {
    /// Admit only access tokens whose `amr` holds one of
    /// [`MfaRequiredOptions::methods`].
    #[must_use]
    pub fn new(tokens: Arc<JwtUtils>, options: MfaRequiredOptions) -> Self {
        let bearer: BearerTokenAuth = BearerTokenAuth::new(
            tokens,
            BearerTokenOptions {
                cookie_name: options.cookie_name,
                strict: options.strict,
                legacy_claims: options.legacy_claims,
                error_message: options.unauthorized_message,
                ..BearerTokenOptions::default()
            },
        );
        Self {
            inner: Arc::new(MfaInner {
                bearer,
                methods: options.methods,
                forbidden_message: options.forbidden_message,
            }),
        }
    }

    /// The claims of an access token that passed MFA.
    ///
    /// # Errors
    ///
    /// As [`BearerTokenAuth::verify`], with
    /// [`MfaRequiredOptions::unauthorized_message`]; then `403 MFA_REQUIRED`
    /// with [`MfaRequiredOptions::forbidden_message`] when `amr` is absent,
    /// malformed or holds none of the methods.
    pub fn verify(&self, parts: &Parts) -> Result<Map<String, Value>, AppError> {
        let claims: Map<String, Value> = self.inner.bearer.verify(parts)?;
        let passed: bool = token_amr(&claims)
            .is_some_and(|amr| amr.iter().any(|method| self.inner.methods.contains(method)));
        if passed {
            Ok(claims)
        } else {
            Err(MfaRequiredException {
                message: Some(self.inner.forbidden_message.clone()),
                ..MfaRequiredException::default()
            }
            .into())
        }
    }
}

/// The decoded claims of an access token that passed MFA: Python's
/// `Depends(make_mfa_required_dependency(...))`.
///
/// Reads the [`MfaRequiredAuth`] extension and rejects as
/// [`MfaRequiredAuth::verify`]. Without the extension the request fails
/// with `500`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MfaToken(pub Map<String, Value>);

impl<S: Send + Sync> FromRequestParts<S> for MfaToken {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let auth: MfaRequiredAuth = parts
            .extensions
            .get::<MfaRequiredAuth>()
            .cloned()
            .ok_or_else(|| missing_extension("MfaRequiredAuth"))?;
        auth.verify(parts).map(Self)
    }
}
