//! Service-account access tokens for the Google Drive API.
//!
//! A service account authenticates with the OAuth 2.0 *JWT bearer* grant
//! (RFC 7523): the server signs a JWT with the account's private key
//! (`RS256`), posts it to the token endpoint and receives a short-lived
//! access token.

use std::fmt;
use std::path::Path;
use std::sync::{Arc, LazyLock};

use axum::http::Method;
use rsa::PrivateKey;
use serde_json::{Map, Value, json};
use tokio::sync::Mutex;

use super::error::GoogleDriveConfigError;
use crate::core::{BoxFuture, Clock, RedactionPolicy, unix_time};
use crate::exceptions::GoogleDriveException;
use crate::google_jwt::{pem_der, private_key, sign_rs256};
use crate::http_client::{HttpClient, HttpResponse, RequestBody, RequestOptions};

/// Google's OAuth 2.0 token endpoint, the `token_uri` of a service-account
/// file.
pub const GOOGLE_TOKEN_URI: &str = "https://oauth2.googleapis.com/token";

/// Full Drive access: what a service account writing into a shared folder
/// needs.
pub const DRIVE_SCOPE: &str = "https://www.googleapis.com/auth/drive";

/// Per-file Drive access: only files the app created or opened.
pub const DRIVE_FILE_SCOPE: &str = "https://www.googleapis.com/auth/drive.file";

/// The `grant_type` of the JWT bearer exchange (RFC 7523, section 2.1).
pub const JWT_BEARER_GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:jwt-bearer";

/// Lifetime of the signed assertion; Google refuses an `exp` over one hour.
pub const ASSERTION_LIFETIME_SECONDS: u32 = 3600;

/// How long before `expires_in` a cached access token is replaced.
pub const TOKEN_REFRESH_MARGIN_SECONDS: f64 = 300.0;

/// The armor lines of a PEM RSA private key.
const PEM_HEADERS: [&str; 2] = [
    "-----BEGIN PRIVATE KEY-----",
    "-----BEGIN RSA PRIVATE KEY-----",
];

/// Redacts tokens, JWTs and e-mails out of upstream error text.
pub(super) static REDACTION: LazyLock<RedactionPolicy> = LazyLock::new(RedactionPolicy::default);

/// Anything that hands out a valid OAuth 2.0 access token for Drive.
///
/// [`ServiceAccountTokenProvider`] is the implementation shipped here; one
/// for a user's OAuth token implements the same single method.
/// Implementations are called concurrently and should cache the token until
/// shortly before it expires.
pub trait AccessTokenProvider: Send + Sync {
    /// A bearer token valid for at least the next request, without the
    /// `Bearer` prefix.
    ///
    /// # Errors
    ///
    /// The exchange failed.
    fn access_token(&self) -> BoxFuture<'_, Result<String, GoogleDriveException>>;
}

/// The fields of a service-account JSON key the token exchange needs.
///
/// `Debug` leaves `private_key` out.
#[derive(Clone, PartialEq, Eq)]
pub struct ServiceAccountCredentials {
    /// The account's address: the JWT `iss` and the principal a Drive
    /// folder is shared with.
    pub client_email: String,
    /// The PEM-encoded RSA private key.
    pub private_key: String,
    /// The key id, sent as the JWT `kid` header when present.
    pub private_key_id: Option<String>,
    /// Where the assertion is exchanged; also its `aud`.
    pub token_uri: String,
}

impl fmt::Debug for ServiceAccountCredentials {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ServiceAccountCredentials")
            .field("client_email", &self.client_email)
            .field("private_key_id", &self.private_key_id)
            .field("token_uri", &self.token_uri)
            .finish_non_exhaustive()
    }
}

impl ServiceAccountCredentials {
    /// Build credentials from the parsed service-account JSON.
    ///
    /// # Errors
    ///
    /// [`GoogleDriveConfigError::Invalid`] when `type` is not
    /// `"service_account"` or `client_email` / `private_key` is missing. The
    /// message names the field, never its value.
    pub fn from_info(info: &Map<String, Value>) -> Result<Self, GoogleDriveConfigError> {
        let field = |name: &str| info.get(name).and_then(Value::as_str);
        let filled = |name: &str| field(name).filter(|value| !value.is_empty());
        if field("type") != Some("service_account") {
            return Err(GoogleDriveConfigError::invalid(
                "Google Drive credentials must be a service-account key (the JSON \"type\" field must be \"service_account\").",
            ));
        }
        let missing = |name: &str| {
            GoogleDriveConfigError::Invalid(format!("Service-account key has no {name}."))
        };
        Ok(Self {
            client_email: filled("client_email")
                .ok_or_else(|| missing("client_email"))?
                .to_owned(),
            private_key: filled("private_key")
                .ok_or_else(|| missing("private_key"))?
                .to_owned(),
            private_key_id: field("private_key_id").map(str::to_owned),
            token_uri: filled("token_uri").unwrap_or(GOOGLE_TOKEN_URI).to_owned(),
        })
    }

    /// Parse a service-account key given inline.
    ///
    /// # Errors
    ///
    /// [`GoogleDriveConfigError::Invalid`] when the text is not a JSON
    /// object or not a service-account key. The text is not quoted.
    pub fn from_json(text: &str) -> Result<Self, GoogleDriveConfigError> {
        let info: Value = serde_json::from_str(text).map_err(|_| {
            GoogleDriveConfigError::invalid(
                "Google Drive service-account credentials are not valid JSON.",
            )
        })?;
        let Value::Object(info) = info else {
            return Err(GoogleDriveConfigError::invalid(
                "Google Drive service-account credentials must be a JSON object.",
            ));
        };
        Self::from_info(&info)
    }

    /// Read the JSON key downloaded from the Google Cloud console.
    ///
    /// # Errors
    ///
    /// [`GoogleDriveConfigError::Io`] when the file cannot be read, and the
    /// errors of [`from_json`](Self::from_json).
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, GoogleDriveConfigError> {
        Self::from_json(&std::fs::read_to_string(path).map_err(GoogleDriveConfigError::Io)?)
    }

    /// Load credentials from inline JSON or a file; the inline JSON wins,
    /// and an empty value counts as absent.
    ///
    /// # Errors
    ///
    /// [`GoogleDriveConfigError::Invalid`] when neither source is given, and
    /// the errors of the one used.
    pub fn load(
        credentials_path: Option<&Path>,
        credentials_json: Option<&str>,
    ) -> Result<Self, GoogleDriveConfigError> {
        if let Some(text) = credentials_json.filter(|text| !text.is_empty()) {
            return Self::from_json(text);
        }
        if let Some(path) = credentials_path.filter(|path| !path.as_os_str().is_empty()) {
            return Self::from_file(path);
        }
        Err(GoogleDriveConfigError::invalid(
            "Google Drive needs a service account: pass credentials_json or credentials_path (GOOGLE_DRIVE_CREDENTIALS_JSON / GOOGLE_DRIVE_CREDENTIALS_PATH).",
        ))
    }

    /// The RSA key of `private_key`, or `None` when it is not one in PEM.
    fn signing_key(&self) -> Option<PrivateKey> {
        self.private_key
            .lines()
            .any(|line| PEM_HEADERS.contains(&line.trim()))
            .then(|| pem_der(&self.private_key))
            .flatten()
            .and_then(|der| private_key(&der))
    }
}

/// The options of [`ServiceAccountTokenProvider`].
#[derive(Clone)]
pub struct ServiceAccountTokenProviderOptions {
    /// OAuth scopes requested. [`DRIVE_SCOPE`] by default.
    pub scopes: Vec<String>,
    /// Seconds before expiry the cached token is replaced.
    pub refresh_margin_seconds: f64,
    /// Wall clock in epoch seconds.
    pub clock: Clock,
}

impl Default for ServiceAccountTokenProviderOptions {
    fn default() -> Self {
        Self {
            scopes: vec![DRIVE_SCOPE.to_owned()],
            refresh_margin_seconds: TOKEN_REFRESH_MARGIN_SECONDS,
            clock: Arc::new(unix_time),
        }
    }
}

impl fmt::Debug for ServiceAccountTokenProviderOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ServiceAccountTokenProviderOptions")
            .field("scopes", &self.scopes)
            .field("refresh_margin_seconds", &self.refresh_margin_seconds)
            .finish_non_exhaustive()
    }
}

/// An access token and when to replace it, in epoch seconds.
struct CachedToken {
    token: String,
    stale_at: f64,
}

/// Access tokens from a service account, via the JWT bearer grant.
///
/// The token is cached until [`TOKEN_REFRESH_MARGIN_SECONDS`] before its
/// `expires_in` (half of it for a shorter-lived one), and concurrent callers
/// share one exchange. Neither the assertion, the private key nor the access
/// token is ever logged, put in an error or shown by `Debug`.
pub struct ServiceAccountTokenProvider {
    credentials: ServiceAccountCredentials,
    key: Option<PrivateKey>,
    http: HttpClient,
    options: ServiceAccountTokenProviderOptions,
    cached: Mutex<Option<CachedToken>>,
}

impl fmt::Debug for ServiceAccountTokenProvider {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ServiceAccountTokenProvider")
            .field("credentials", &self.credentials)
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl ServiceAccountTokenProvider {
    /// A provider signing with `credentials` and calling through
    /// `http_client`. A token call is sent once, whatever the client's retry
    /// policy.
    ///
    /// # Errors
    ///
    /// [`GoogleDriveConfigError::Invalid`] when `scopes` is empty.
    pub fn new(
        credentials: ServiceAccountCredentials,
        http_client: HttpClient,
        options: ServiceAccountTokenProviderOptions,
    ) -> Result<Self, GoogleDriveConfigError> {
        if options.scopes.is_empty() {
            return Err(GoogleDriveConfigError::invalid(
                "ServiceAccountTokenProvider needs at least one scope.",
            ));
        }
        Ok(Self {
            key: credentials.signing_key(),
            credentials,
            http: http_client,
            options,
            cached: Mutex::new(None),
        })
    }

    /// The service account.
    #[must_use]
    pub const fn credentials(&self) -> &ServiceAccountCredentials {
        &self.credentials
    }

    /// The scopes requested.
    #[must_use]
    pub fn scopes(&self) -> &[String] {
        &self.options.scopes
    }

    /// The signed JWT bearer assertion, issued at `issued_at`.
    fn assertion(&self, issued_at: i64) -> Result<String, GoogleDriveException> {
        let key: &PrivateKey = self.key.as_ref().ok_or_else(|| GoogleDriveException {
            upstream_status: None,
            reason: Some("invalid_private_key".to_owned()),
            message: Some(format!(
                "The service-account private_key of {} is not a PEM RSA private key that can sign. Download a new JSON key for that account and check that private_key kept its '-----BEGIN PRIVATE KEY-----' header and its \\n line breaks.",
                self.credentials.client_email
            )),
        })?;
        let mut header: Value = json!({"alg": "RS256"});
        if let Some(kid) = self
            .credentials
            .private_key_id
            .as_deref()
            .filter(|kid| !kid.is_empty())
        {
            header["kid"] = Value::from(kid);
        }
        header["typ"] = Value::from("JWT");
        let claims: Value = json!({
            "iss": self.credentials.client_email,
            "scope": self.options.scopes.join(" "),
            "aud": self.credentials.token_uri,
            "iat": issued_at,
            "exp": issued_at + i64::from(ASSERTION_LIFETIME_SECONDS),
        });
        Ok(sign_rs256(&header, &claims, true, key))
    }

    /// Post the assertion; the access token and its lifetime in seconds.
    async fn exchange(&self, issued_at: i64) -> Result<(String, f64), GoogleDriveException> {
        let assertion: String = self.assertion(issued_at)?;
        let response: HttpResponse = self
            .http
            .request_once(
                Method::POST,
                &self.credentials.token_uri,
                RequestOptions {
                    body: Some(RequestBody::Form(vec![
                        ("grant_type".to_owned(), JWT_BEARER_GRANT_TYPE.to_owned()),
                        ("assertion".to_owned(), assertion),
                    ])),
                    headers: vec![("Accept".to_owned(), "application/json".to_owned())],
                    ..RequestOptions::default()
                },
            )
            .await
            .map_err(|error| {
                tracing::warn!(
                    "Google token endpoint unreachable: {}",
                    super::client::failure_label(&error)
                );
                GoogleDriveException {
                    upstream_status: None,
                    reason: Some("token_endpoint_unreachable".to_owned()),
                    message: Some("Could not reach Google's token endpoint.".to_owned()),
                }
            })?;
        let body: Value = response.json().unwrap_or_default();
        if response.status != 200 {
            let reason: Option<&str> = body["error"].as_str();
            let mut message: String = format!(
                "Google refused the service-account assertion ({} {})",
                response.status,
                reason
                    .filter(|reason| !reason.is_empty())
                    .unwrap_or("unknown")
            );
            if let Some(description) = body["error_description"]
                .as_str()
                .filter(|description| !description.is_empty())
            {
                message = format!("{message}: {description}");
            }
            return Err(GoogleDriveException {
                upstream_status: Some(response.status),
                reason: reason.map(str::to_owned),
                message: Some(REDACTION.redact_text(&message)),
            });
        }
        let token: &str = body["access_token"]
            .as_str()
            .filter(|token| !token.is_empty())
            .ok_or_else(|| GoogleDriveException {
                upstream_status: Some(response.status),
                reason: Some("no_access_token".to_owned()),
                message: Some(
                    "Google's token endpoint answered without an access_token.".to_owned(),
                ),
            })?;
        let lifetime: f64 = body["expires_in"]
            .as_f64()
            .filter(|seconds| *seconds > 0.0)
            .unwrap_or_else(|| f64::from(ASSERTION_LIFETIME_SECONDS));
        Ok((token.to_owned(), lifetime))
    }

    async fn cached_or_fresh(&self) -> Result<String, GoogleDriveException> {
        let mut cached = self.cached.lock().await;
        let now: f64 = (self.options.clock)();
        if let Some(cached) = cached.as_ref().filter(|cached| now < cached.stale_at) {
            return Ok(cached.token.clone());
        }
        #[expect(
            clippy::cast_possible_truncation,
            reason = "a unix time in seconds fits an i64"
        )]
        let issued_at: i64 = now as i64;
        let (token, lifetime): (String, f64) = self.exchange(issued_at).await?;
        let margin: f64 = self.options.refresh_margin_seconds.min(lifetime / 2.0);
        *cached = Some(CachedToken {
            token: token.clone(),
            stale_at: now + lifetime - margin,
        });
        Ok(token)
    }
}

impl AccessTokenProvider for ServiceAccountTokenProvider {
    /// The cached token, or a fresh one when it is stale.
    ///
    /// Fails with reason `invalid_private_key` before any request when the
    /// key cannot sign, `token_endpoint_unreachable` when no answer came,
    /// and Google's OAuth `error` (such as `invalid_grant`) when it refused.
    fn access_token(&self) -> BoxFuture<'_, Result<String, GoogleDriveException>> {
        Box::pin(self.cached_or_fresh())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Map, Value};

    use super::{
        ServiceAccountCredentials, ServiceAccountTokenProvider, ServiceAccountTokenProviderOptions,
    };
    use crate::http_client::{HttpClient, HttpClientOptions};

    #[test]
    fn assertions_match_python_byte_for_byte() {
        let fixture: Value =
            serde_json::from_str(include_str!("../../../../tests/fixtures/google_drive.json"))
                .expect("fixture");
        let cases: &Vec<Value> = fixture["assertions"].as_array().expect("cases");
        assert_eq!(cases.len(), 4);
        for case in cases {
            let mut info: Map<String, Value> = case["info"].as_object().expect("info").clone();
            info.insert("private_key".to_owned(), fixture["key"].clone());
            let provider: ServiceAccountTokenProvider = ServiceAccountTokenProvider::new(
                ServiceAccountCredentials::from_info(&info).expect("credentials"),
                HttpClient::new(HttpClientOptions::default()).expect("client"),
                ServiceAccountTokenProviderOptions {
                    scopes: serde_json::from_value(case["scopes"].clone()).expect("scopes"),
                    ..ServiceAccountTokenProviderOptions::default()
                },
            )
            .expect("provider");
            assert_eq!(
                provider
                    .assertion(case["issued_at"].as_i64().expect("time"))
                    .expect("signed"),
                case["assertion"].as_str().expect("jws")
            );
        }
    }
}
