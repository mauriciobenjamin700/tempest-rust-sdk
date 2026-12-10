//! The Google service account `firebase-admin` signs in with: the part of
//! `google-auth` (`service_account.Credentials`, `AuthorizedSession`) that
//! FCM and the revocation check of `FirebaseAuth` share.
//!
//! The account signs an RS256 assertion, trades it at its `token_uri` for
//! a bearer token, and keeps the token until 3 min 45 s before it expires.

use std::fmt;

use axum::http::Method;
use rsa::PrivateKey;
use rsa::pkcs1::DecodeRsaPrivateKey;
use rsa::pkcs1v15::SigningKey;
use rsa::pkcs8::DecodePrivateKey;
use rsa::signature::{SignatureEncoding, Signer};
use serde_json::{Map, Value, json};
use sha2::Sha256;
use tokio::sync::Mutex;

use crate::core::Clock;
use crate::encoding::{decode_base64_lenient, encode_base64};
use crate::http_client::{HttpClient, HttpResponse, RequestBody, RequestOptions};
use crate::python::dumps_ascii;

/// Google's OAuth 2.0 token endpoint: the assertion's `aud`, whatever the
/// service account's `token_uri`.
const GOOGLE_TOKEN_AUDIENCE: &str = "https://oauth2.googleapis.com/token";

/// The scopes `firebase-admin` asks for. Ported from `firebase_admin`'s
/// `credentials._scopes`.
const FIREBASE_SCOPES: [&str; 6] = [
    "https://www.googleapis.com/auth/cloud-platform",
    "https://www.googleapis.com/auth/datastore",
    "https://www.googleapis.com/auth/devstorage.read_write",
    "https://www.googleapis.com/auth/firebase",
    "https://www.googleapis.com/auth/identitytoolkit",
    "https://www.googleapis.com/auth/userinfo.email",
];

/// Lifetime of the signed assertion. Ported from `google-auth`'s
/// `service_account._DEFAULT_TOKEN_LIFETIME_SECS`.
const ASSERTION_LIFETIME_SECONDS: i64 = 3600;

/// A token this close to its expiry is refreshed first. Ported from
/// `google-auth`'s `_helpers.REFRESH_THRESHOLD` (3 min 45 s).
const REFRESH_THRESHOLD_SECONDS: f64 = 225.0;

/// Token refreshes a send makes on `401`. Ported from `google-auth`'s
/// `AuthorizedSession._max_refresh_attempts`.
pub(crate) const MAX_REFRESH_ATTEMPTS: u32 = 2;

/// The client identification headers. `x-goog-api-client` names this
/// crate where `firebase-admin` names the Python interpreter.
pub(crate) fn client_header() -> (String, String) {
    (
        "x-goog-api-client".to_owned(),
        format!("gl-rust tempest-rust-sdk/{}", env!("CARGO_PKG_VERSION")),
    )
}

/// A service account or transport that cannot be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FcmConfigError(pub String);

impl fmt::Display for FcmConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for FcmConfigError {}

/// A Google service account: the JSON `FIREBASE_CREDENTIALS_JSON` holds.
#[derive(Clone)]
pub struct FcmCredentials {
    /// The Firebase project.
    pub project_id: String,
    /// The account's e-mail: the assertion's `iss`.
    pub client_email: String,
    /// The key id: the assertion's `kid`.
    pub private_key_id: String,
    /// Where the assertion is traded for a token.
    pub token_uri: String,
    key: PrivateKey,
}

impl fmt::Debug for FcmCredentials {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FcmCredentials")
            .field("project_id", &self.project_id)
            .field("client_email", &self.client_email)
            .field("token_uri", &self.token_uri)
            .finish_non_exhaustive()
    }
}

impl FcmCredentials {
    /// Read a service-account JSON document.
    ///
    /// # Errors
    ///
    /// [`FcmConfigError`] when it is not JSON, not a `service_account`, or
    /// misses `client_email`, `private_key` or an RSA key in it.
    pub fn from_json(text: &str) -> Result<Self, FcmConfigError> {
        let invalid =
            |reason: &str| FcmConfigError(format!("Not a valid service account: {reason}"));
        let document: Map<String, Value> =
            serde_json::from_str(text).map_err(|_| invalid("not a JSON object"))?;
        let field = |name: &str| {
            document
                .get(name)
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        if field("type").as_deref() != Some("service_account") {
            return Err(invalid("type is not service_account"));
        }
        let pem: String = field("private_key").ok_or_else(|| invalid("no private_key"))?;
        let der: Vec<u8> = decode_base64_lenient(
            pem.lines()
                .filter(|line| !line.starts_with("-----"))
                .collect::<String>()
                .as_bytes(),
        )
        .ok_or_else(|| invalid("private_key is not PEM"))?;
        let key: PrivateKey = PrivateKey::from_pkcs8_der(&der)
            .or_else(|_| PrivateKey::from_pkcs1_der(&der))
            .map_err(|_| invalid("private_key is not an RSA key"))?;
        Ok(Self {
            project_id: field("project_id").unwrap_or_default(),
            client_email: field("client_email").ok_or_else(|| invalid("no client_email"))?,
            private_key_id: field("private_key_id").unwrap_or_default(),
            token_uri: field("token_uri").unwrap_or_else(|| GOOGLE_TOKEN_AUDIENCE.to_owned()),
            key,
        })
    }

    /// The signed RS256 assertion of `google-auth`, issued at `now`.
    fn assertion(&self, now: i64) -> String {
        let header: Value = json!({"typ": "JWT", "alg": "RS256", "kid": self.private_key_id});
        let claims: Value = json!({
            "iat": now,
            "exp": now + ASSERTION_LIFETIME_SECONDS,
            "iss": self.client_email,
            "aud": GOOGLE_TOKEN_AUDIENCE,
            "scope": FIREBASE_SCOPES.join(" "),
        });
        let input: String = format!(
            "{}.{}",
            encode_base64(dumps_ascii(&header, false).as_bytes()),
            encode_base64(dumps_ascii(&claims, false).as_bytes())
        );
        let signature = SigningKey::<Sha256>::new(self.key.clone()).sign(input.as_bytes());
        format!("{input}.{}", encode_base64(&signature.to_vec()))
    }
}

/// Why no token could be had: Python's `google.auth.exceptions.RefreshError`.
#[derive(Debug)]
pub(crate) struct RefreshError;

/// A service account with its cached bearer token: `google-auth`'s
/// credentials behind an `AuthorizedSession`.
pub(crate) struct GoogleSession {
    credentials: FcmCredentials,
    client: HttpClient,
    wall_clock: Clock,
    token: Mutex<Option<(String, f64)>>,
}

impl GoogleSession {
    /// A session signing with `credentials`, calling through `client`, and
    /// reading the time from `wall_clock` (unix seconds).
    pub(crate) fn new(credentials: FcmCredentials, client: HttpClient, wall_clock: Clock) -> Self {
        Self {
            credentials,
            client,
            wall_clock,
            token: Mutex::new(None),
        }
    }

    /// The client calls go through.
    pub(crate) fn client(&self) -> &HttpClient {
        &self.client
    }

    fn now(&self) -> f64 {
        (self.wall_clock)()
    }

    /// The cached token, or a fresh one when `refresh` or close to expiry.
    pub(crate) async fn token(&self, refresh: bool) -> Result<String, RefreshError> {
        let mut cached = self.token.lock().await;
        let now: f64 = self.now();
        if !refresh
            && let Some((token, expiry)) = cached.as_ref()
            && now < expiry - REFRESH_THRESHOLD_SECONDS
        {
            return Ok(token.clone());
        }
        #[expect(
            clippy::cast_possible_truncation,
            reason = "a unix time in seconds fits an i64"
        )]
        let issued: i64 = now.floor() as i64;
        let response: HttpResponse = self
            .client
            .request(
                Method::POST,
                &self.credentials.token_uri,
                RequestOptions {
                    body: Some(RequestBody::Form(vec![
                        ("assertion".to_owned(), self.credentials.assertion(issued)),
                        (
                            "grant_type".to_owned(),
                            "urn:ietf:params:oauth:grant-type:jwt-bearer".to_owned(),
                        ),
                    ])),
                    headers: vec![client_header()],
                    ..RequestOptions::default()
                },
            )
            .await
            .map_err(|_| RefreshError)?;
        let body: Value = response.json().map_err(|_| RefreshError)?;
        let token: String = match (response.status, body["access_token"].as_str()) {
            (200, Some(token)) => token.to_owned(),
            _ => return Err(RefreshError),
        };
        let lifetime: f64 = body["expires_in"].as_f64().unwrap_or(0.0);
        *cached = Some((token.clone(), now + lifetime));
        Ok(token)
    }
}
