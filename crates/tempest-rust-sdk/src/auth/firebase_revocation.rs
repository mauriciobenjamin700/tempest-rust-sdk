//! `FirebaseAuth(check_revoked=True)`: after the ID token verifies, ask
//! the Identity Toolkit for the user (`accounts:lookup`), as
//! `firebase_admin`'s `_check_jwt_revoked_or_disabled` does.
//!
//! A disabled user is a `403` (the caller proved who they are); a token
//! issued before the user's `validSince` is a `401`. Anything the backend
//! does not answer (no such user, an error status after the retries, a
//! token endpoint that refuses the service account) is a `500`, as the
//! `firebase_admin` exception Python leaves uncaught.

use std::collections::BTreeSet;
use std::num::NonZeroU32;

use axum::body::Bytes;
use axum::http::Method;
use serde_json::{Map, Value, json};

use super::firebase::{FirebaseCredentialError, FirebaseTokenInvalidError};
use super::google_account::{
    FcmCredentials, GoogleSession, MAX_REFRESH_ATTEMPTS, RefreshError, client_header,
};
use crate::core::Clock;
use crate::exceptions::{AppError, ForbiddenException, UnauthorizedException};
use crate::http_client::{
    HttpClient, HttpClientOptions, HttpResponse, RequestBody, RequestContent, RequestOptions,
};
use crate::python::{dumps_ascii, is_truthy, python_int};
use crate::retry::{RetryPolicy, Sleep};

/// The Identity Toolkit API. Ported from `firebase_admin`'s
/// `_user_mgt.UserManager.ID_TOOLKIT_URL`.
pub const IDENTITY_TOOLKIT_URL: &str = "https://identitytoolkit.googleapis.com/v1";

/// 401: the ID token was issued before the user's tokens were revoked.
///
/// Only reachable with `check_revoked`, which costs one call to the
/// Firebase backend per verification.
#[derive(Debug, Clone, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    parent = UnauthorizedException,
    code = "FIREBASE_TOKEN_REVOKED",
    message = "Firebase ID token revoked",
    summary = "Raised when the ID token was revoked upstream."
)]
pub struct FirebaseTokenRevokedError;

/// 403: the token is valid but the Firebase user is disabled.
///
/// The caller proved who they are, so this is not a `401`, and the soft
/// extractors raise it instead of answering anonymous. Only reachable with
/// `check_revoked`.
#[derive(Debug, Clone, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    parent = ForbiddenException,
    code = "FIREBASE_USER_DISABLED",
    message = "Firebase user is disabled",
    summary = "Raised when the token is valid but the Firebase user is disabled."
)]
pub struct FirebaseUserDisabledError;

/// The `500` of a backend answer Python leaves uncaught, logged.
fn internal(reason: &str) -> AppError {
    tracing::error!(reason, "the Firebase revocation check failed");
    AppError::default()
}

/// The revocation check of one project.
pub(crate) struct RevocationCheck {
    session: GoogleSession,
    lookup_url: String,
}

impl RevocationCheck {
    /// A check signing in with the service account `account` (its JSON),
    /// asking `toolkit_url` about users of `project_id`.
    ///
    /// The client retries `500`/`503` four times with a back-off from
    /// 0.5 s, as `firebase_admin`'s `DEFAULT_RETRY_CONFIG`.
    pub(crate) fn new(
        account: &str,
        project_id: &str,
        toolkit_url: &str,
        timeout: f64,
        wall_clock: Clock,
        sleep: Sleep,
    ) -> Result<Self, FirebaseCredentialError> {
        let credentials: FcmCredentials =
            FcmCredentials::from_json(account).map_err(|error| FirebaseCredentialError(error.0))?;
        let client: HttpClient = HttpClient::new(HttpClientOptions {
            timeout,
            retry_policy: RetryPolicy {
                max_attempts: NonZeroU32::new(5).unwrap_or(NonZeroU32::MIN),
                backoff_initial_seconds: 0.5,
                backoff_max_seconds: 120.0,
                retry_statuses: BTreeSet::from([500, 503]),
                retry_on_read_timeout: false,
            },
            failure_threshold: 0,
            propagate_request_id: false,
            sleep,
            ..HttpClientOptions::default()
        })?;
        Ok(Self {
            session: GoogleSession::new(credentials, client, wall_clock),
            lookup_url: format!(
                "{}/projects/{project_id}/accounts:lookup",
                toolkit_url.trim_end_matches('/')
            ),
        })
    }

    async fn lookup(&self, token: &str, body: &[u8]) -> Option<HttpResponse> {
        self.session
            .client()
            .request(
                Method::POST,
                &self.lookup_url,
                RequestOptions {
                    body: Some(RequestBody::Content(RequestContent::Bytes(
                        Bytes::copy_from_slice(body),
                    ))),
                    headers: vec![
                        ("Authorization".to_owned(), format!("Bearer {token}")),
                        ("Content-Type".to_owned(), "application/json".to_owned()),
                        (
                            "X-Client-Version".to_owned(),
                            format!("tempest-rust-sdk/{}", env!("CARGO_PKG_VERSION")),
                        ),
                        client_header(),
                    ],
                    ..RequestOptions::default()
                },
            )
            .await
            .ok()
    }

    /// The user record of `uid`: `AuthorizedSession` refreshes the token
    /// on `401`, at most twice.
    async fn user(&self, uid: &str) -> Result<Value, AppError> {
        let body: Vec<u8> = dumps_ascii(&json!({"localId": [uid]}), false).into_bytes();
        let mut token: String = self
            .session
            .token(false)
            .await
            .map_err(|RefreshError| internal("the token endpoint refused"))?;
        let mut refreshes: u32 = 0;
        let response: HttpResponse = loop {
            let response: HttpResponse = self
                .lookup(&token, &body)
                .await
                .ok_or_else(|| internal("accounts:lookup is unreachable"))?;
            if response.status == 401 && refreshes < MAX_REFRESH_ATTEMPTS {
                refreshes += 1;
                token = self
                    .session
                    .token(true)
                    .await
                    .map_err(|RefreshError| internal("the token endpoint refused"))?;
                continue;
            }
            break response;
        };
        if !response.is_success() {
            return Err(internal("accounts:lookup answered an error"));
        }
        let payload: Value = response
            .json()
            .map_err(|_| AppError::from(FirebaseTokenInvalidError::default()))?;
        let Value::Object(payload) = payload else {
            return Err(internal("accounts:lookup is not an object"));
        };
        match payload.get("users").filter(|users| is_truthy(users)) {
            Some(Value::Array(users)) => Ok(users[0].clone()),
            Some(_) => Err(internal("accounts:lookup users is not a list")),
            None => Err(internal("no user record found")),
        }
    }

    /// `_check_jwt_revoked_or_disabled`: the user must exist, not be
    /// disabled, and the token must be issued at or after `validSince`.
    pub(crate) async fn check(&self, claims: &Map<String, Value>) -> Result<(), AppError> {
        let uid: &str = claims
            .get("uid")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let record: Value = self.user(uid).await?;
        let invalid = || AppError::from(FirebaseTokenInvalidError::default());
        let Value::Object(record) = record else {
            return Err(invalid());
        };
        if !record.get("localId").is_some_and(is_truthy) {
            return Err(invalid());
        }
        if record.get("disabled").is_some_and(is_truthy) {
            return Err(FirebaseUserDisabledError.into());
        }
        let valid_since: f64 = match record.get("validSince") {
            None | Some(Value::Null) => 0.0,
            Some(value) => python_int(value).ok_or_else(invalid)?,
        };
        let issued: f64 = match claims.get("iat") {
            Some(Value::Bool(flag)) => f64::from(u8::from(*flag)),
            Some(value) => value.as_f64().unwrap_or_default(),
            None => 0.0,
        };
        if issued * 1000.0 < valid_since * 1000.0 {
            return Err(FirebaseTokenRevokedError.into());
        }
        Ok(())
    }
}
