//! iOS and Android through Firebase Cloud Messaging: the port of
//! `tempest_fastapi_sdk.push.transports.fcm` together with the part of
//! `firebase-admin` 7.5 (`messaging.send`) and `google-auth` (the
//! service-account token) it relies on.
//!
//! The service account signs an RS256 assertion, trades it at its
//! `token_uri` for a bearer token (kept until 3 min 45 s before it
//! expires), and every send is one `POST` to the FCM v1 API. `500`/`503`
//! are retried four times; a `401` refreshes the token and tries again, at
//! most twice, as `google-auth`'s `AuthorizedSession`.

use std::collections::BTreeSet;
use std::fmt;
use std::num::NonZeroU32;
use std::sync::Arc;

use axum::body::Bytes;
use axum::http::Method;
use indexmap::IndexMap;
use rsa::PrivateKey;
use rsa::pkcs1::DecodeRsaPrivateKey;
use rsa::pkcs1v15::SigningKey;
use rsa::pkcs8::DecodePrivateKey;
use rsa::signature::{SignatureEncoding, Signer};
use serde_json::{Map, Value, json};
use sha2::Sha256;
use tokio::sync::Mutex;

use super::schemas::{PushDevice, PushPayloadSchema, PushPlatformEnum};
use super::transport::{PushDispatcher, PushError, PushErrorKind};
use crate::core::{BoxFuture, Clock};
use crate::encoding::{decode_base64_lenient, encode_base64};
use crate::exceptions::IntegrationDisabledException;
use crate::http_client::{
    HttpClient, HttpClientError, HttpClientOptions, HttpResponse, RequestBody, RequestContent,
    RequestOptions,
};
use crate::python::dumps_ascii;
use crate::retry::{RetryPolicy, Sleep, tokio_sleep};
use crate::settings::FirebaseSettings;

/// The FCM v1 send URL; `{project_id}` is replaced.
pub const FCM_URL: &str = "https://fcm.googleapis.com/v1/projects/{project_id}/messages:send";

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
const MAX_REFRESH_ATTEMPTS: u32 = 2;

/// Seconds each FCM call may take. Ported from `firebase_admin`'s
/// `_http_client.DEFAULT_TIMEOUT_SECONDS`.
pub const DEFAULT_FCM_TIMEOUT: f64 = 120.0;

/// The `errorCode` of an `FcmError` detail, by the `firebase_admin`
/// exception it raises. Ported from `_MessagingService.FCM_ERROR_TYPES`.
const FCM_ERROR_TYPES: [(&str, &str); 5] = [
    ("APNS_AUTH_ERROR", "ThirdPartyAuthError"),
    ("QUOTA_EXCEEDED", "QuotaExceededError"),
    ("SENDER_ID_MISMATCH", "SenderIdMismatchError"),
    ("THIRD_PARTY_AUTH_ERROR", "ThirdPartyAuthError"),
    ("UNREGISTERED", "UnregisteredError"),
];

/// The canonical `error.status` by the exception it raises. Ported from
/// `firebase_admin._utils._ERROR_CODE_TO_EXCEPTION_TYPE`.
const ERROR_CODE_TYPES: [(&str, &str); 16] = [
    ("INVALID_ARGUMENT", "InvalidArgumentError"),
    ("FAILED_PRECONDITION", "FailedPreconditionError"),
    ("OUT_OF_RANGE", "OutOfRangeError"),
    ("UNAUTHENTICATED", "UnauthenticatedError"),
    ("PERMISSION_DENIED", "PermissionDeniedError"),
    ("NOT_FOUND", "NotFoundError"),
    ("ABORTED", "AbortedError"),
    ("ALREADY_EXISTS", "AlreadyExistsError"),
    ("CONFLICT", "ConflictError"),
    ("RESOURCE_EXHAUSTED", "ResourceExhaustedError"),
    ("CANCELLED", "CancelledError"),
    ("DATA_LOSS", "DataLossError"),
    ("UNKNOWN", "UnknownError"),
    ("INTERNAL", "InternalError"),
    ("UNAVAILABLE", "UnavailableError"),
    ("DEADLINE_EXCEEDED", "DeadlineExceededError"),
];

/// The canonical code of an HTTP status. Ported from
/// `firebase_admin._utils._HTTP_STATUS_TO_ERROR_CODE`.
const HTTP_STATUS_CODES: [(u16, &str); 9] = [
    (400, "INVALID_ARGUMENT"),
    (401, "UNAUTHENTICATED"),
    (403, "PERMISSION_DENIED"),
    (404, "NOT_FOUND"),
    (409, "CONFLICT"),
    (412, "FAILED_PRECONDITION"),
    (429, "RESOURCE_EXHAUSTED"),
    (500, "INTERNAL"),
    (503, "UNAVAILABLE"),
];

/// The client identification headers. `x-goog-api-client` names this
/// crate where `firebase-admin` names the Python interpreter.
fn client_header() -> (String, String) {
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

/// The options of [`FcmTransport`].
#[derive(Clone)]
pub struct FcmTransportOptions {
    /// Validate without delivering (`validate_only`).
    pub dry_run: bool,
    /// Overrides the service account's project.
    pub project_id: Option<String>,
    /// The send URL; `{project_id}` is replaced. [`FCM_URL`] by default.
    pub fcm_url: String,
    /// Seconds each call may take.
    pub timeout: f64,
    /// Wall clock of the assertion and the token expiry, unix seconds.
    pub wall_clock: Clock,
    /// What the retry loop awaits between attempts.
    pub sleep: Sleep,
}

impl Default for FcmTransportOptions {
    fn default() -> Self {
        Self {
            dry_run: false,
            project_id: None,
            fcm_url: FCM_URL.to_owned(),
            timeout: DEFAULT_FCM_TIMEOUT,
            wall_clock: Arc::new(crate::core::unix_time),
            sleep: tokio_sleep(),
        }
    }
}

impl fmt::Debug for FcmTransportOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FcmTransportOptions")
            .field("dry_run", &self.dry_run)
            .field("project_id", &self.project_id)
            .field("fcm_url", &self.fcm_url)
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

struct Inner {
    credentials: FcmCredentials,
    url: String,
    dry_run: bool,
    wall_clock: Clock,
    client: HttpClient,
    token: Mutex<Option<(String, f64)>>,
}

/// iOS and Android through FCM: Python's `FCMTransport`.
///
/// Built from [`FirebaseSettings`] with `FIREBASE_ENABLED` off, it serves no
/// platform and every send answers [`PushErrorKind::Disabled`].
#[derive(Clone)]
pub struct FcmTransport {
    inner: Option<Arc<Inner>>,
}

impl fmt::Debug for FcmTransport {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FcmTransport")
            .field("enabled", &self.inner.is_some())
            .finish_non_exhaustive()
    }
}

/// Why no token could be had: Python's `google.auth.exceptions.RefreshError`.
struct RefreshError;

impl FcmTransport {
    /// A transport signing with `credentials`.
    ///
    /// # Errors
    ///
    /// [`FcmConfigError`] when there is no project id or the HTTP client
    /// cannot start.
    pub fn new(
        credentials: FcmCredentials,
        options: FcmTransportOptions,
    ) -> Result<Self, FcmConfigError> {
        let project_id: String = options
            .project_id
            .clone()
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| credentials.project_id.clone());
        if project_id.is_empty() {
            return Err(FcmConfigError(
                "Project ID is required to access Cloud Messaging service".to_owned(),
            ));
        }
        let client: HttpClient = HttpClient::new(HttpClientOptions {
            timeout: options.timeout,
            retry_policy: RetryPolicy {
                max_attempts: NonZeroU32::new(5).unwrap_or(NonZeroU32::MIN),
                backoff_initial_seconds: 0.5,
                backoff_max_seconds: 120.0,
                retry_statuses: BTreeSet::from([500, 503]),
                retry_on_read_timeout: false,
            },
            failure_threshold: 0,
            sleep: options.sleep,
            ..HttpClientOptions::default()
        })
        .map_err(|error| FcmConfigError(error.0))?;
        Ok(Self {
            inner: Some(Arc::new(Inner {
                url: options.fcm_url.replace("{project_id}", &project_id),
                credentials,
                dry_run: options.dry_run,
                wall_clock: options.wall_clock,
                client,
                token: Mutex::new(None),
            })),
        })
    }

    /// A transport with the integration switched off.
    #[must_use]
    pub const fn disabled() -> Self {
        Self { inner: None }
    }

    /// The transport `FirebaseSettings` describe: disabled with
    /// `FIREBASE_ENABLED` off, otherwise the inline JSON (preferred) or the
    /// file of `FIREBASE_CREDENTIALS_PATH`.
    ///
    /// # Errors
    ///
    /// [`FcmConfigError`] when neither is set (there is no
    /// application-default credential here), the file cannot be read, or
    /// the account is invalid.
    pub fn from_settings(
        settings: &FirebaseSettings,
        options: FcmTransportOptions,
    ) -> Result<Self, FcmConfigError> {
        if !settings.firebase_enabled {
            tracing::warn!(
                "FCM transport built with the Firebase integration switched off: mobile pushes are discarded"
            );
            return Ok(Self::disabled());
        }
        let text: String = if !settings.firebase_credentials_json.is_empty() {
            settings.firebase_credentials_json.clone()
        } else if !settings.firebase_credentials_path.is_empty() {
            std::fs::read_to_string(&settings.firebase_credentials_path).map_err(|_| {
                FcmConfigError(format!(
                    "Could not read the service account at {}",
                    settings.firebase_credentials_path
                ))
            })?
        } else {
            return Err(FcmConfigError(
                "No Firebase credential configured: set FIREBASE_CREDENTIALS_JSON or FIREBASE_CREDENTIALS_PATH"
                    .to_owned(),
            ));
        };
        let options: FcmTransportOptions = FcmTransportOptions {
            project_id: options.project_id.or_else(|| {
                (!settings.firebase_project_id.is_empty())
                    .then(|| settings.firebase_project_id.clone())
            }),
            ..options
        };
        Self::new(FcmCredentials::from_json(&text)?, options)
    }

    /// Whether the integration is on.
    #[must_use]
    pub const fn enabled(&self) -> bool {
        self.inner.is_some()
    }
}

impl Inner {
    fn now(&self) -> f64 {
        (self.wall_clock)()
    }

    /// The cached token, or a fresh one when `refresh` or close to expiry.
    async fn token(&self, refresh: bool) -> Result<String, RefreshError> {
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

    /// The message `firebase-admin` encodes, empty values removed.
    fn message(&self, device: &PushDevice, payload: &PushPayloadSchema) -> Vec<u8> {
        let mut message: Map<String, Value> = Map::new();
        if let Some(tag) = payload.tag.as_ref().filter(|tag| !tag.is_empty()) {
            message.insert("android".to_owned(), json!({"collapse_key": tag}));
            message.insert(
                "apns".to_owned(),
                json!({"headers": {"apns-collapse-id": tag}}),
            );
        }
        if !payload.data.is_empty() {
            let data: IndexMap<String, String> = payload.data.clone();
            message.insert("data".to_owned(), json!(data));
        }
        let shown =
            |value: &Option<String>| value.as_ref().filter(|value| !value.is_empty()).cloned();
        if shown(&payload.title).is_some()
            || shown(&payload.body).is_some()
            || shown(&payload.image).is_some()
        {
            let mut notification: Map<String, Value> = Map::new();
            for (name, value) in [
                ("body", &payload.body),
                ("title", &payload.title),
                ("image", &payload.image),
            ] {
                if let Some(value) = value {
                    notification.insert(name.to_owned(), Value::from(value.as_str()));
                }
            }
            message.insert("notification".to_owned(), Value::Object(notification));
        }
        message.insert("token".to_owned(), Value::from(device.token.as_str()));
        let mut data: Value = json!({"message": message});
        if self.dry_run {
            data["validate_only"] = Value::Bool(true);
        }
        dumps_ascii(&data, false).into_bytes()
    }

    async fn post(&self, token: &str, body: &[u8]) -> Result<HttpResponse, HttpClientError> {
        self.client
            .request(
                Method::POST,
                &self.url,
                RequestOptions {
                    body: Some(RequestBody::Content(RequestContent::Bytes(
                        Bytes::copy_from_slice(body),
                    ))),
                    headers: vec![
                        ("Authorization".to_owned(), format!("Bearer {token}")),
                        ("Content-Type".to_owned(), "application/json".to_owned()),
                        ("X-GOOG-API-FORMAT-VERSION".to_owned(), "2".to_owned()),
                        (
                            "X-FIREBASE-CLIENT".to_owned(),
                            format!("tempest-rust-sdk/{}", env!("CARGO_PKG_VERSION")),
                        ),
                        client_header(),
                    ],
                    ..RequestOptions::default()
                },
            )
            .await
    }

    async fn send(
        &self,
        device: &PushDevice,
        payload: &PushPayloadSchema,
    ) -> Result<(), PushError> {
        let masked: String = device.masked_token();
        let failed = |class: &str| {
            PushError::failed(format!("FCM delivery failed for {masked}: {class}"), device)
        };
        let body: Vec<u8> = self.message(device, payload);
        let mut token: String = self
            .token(false)
            .await
            .map_err(|RefreshError| failed("RefreshError"))?;
        let mut refreshes: u32 = 0;
        loop {
            let response: HttpResponse = match self.post(&token, &body).await {
                Ok(response) => response,
                Err(HttpClientError::ReadTimeout) => return Err(failed("DeadlineExceededError")),
                Err(HttpClientError::Connect(_)) => return Err(failed("UnavailableError")),
                Err(_) => return Err(failed("UnknownError")),
            };
            if response.status == 401 && refreshes < MAX_REFRESH_ATTEMPTS {
                refreshes += 1;
                token = self
                    .token(true)
                    .await
                    .map_err(|RefreshError| failed("RefreshError"))?;
                continue;
            }
            if response.is_success() {
                return Ok(());
            }
            let class: &str = error_class(&response);
            if matches!(class, "UnregisteredError" | "SenderIdMismatchError") {
                return Err(PushError::gone(format!("FCM disowned {masked}"), device));
            }
            return Err(failed(class));
        }
    }
}

/// The `firebase_admin` exception an FCM error answer raises.
fn error_class(response: &HttpResponse) -> &'static str {
    let error: Value = response
        .json::<Value>()
        .ok()
        .filter(Value::is_object)
        .map_or(Value::Null, |body| body["error"].clone());
    let fcm_code: Option<&str> = error["details"].as_array().and_then(|details| {
        details
            .iter()
            .find(|detail| detail["@type"] == "type.googleapis.com/google.firebase.fcm.v1.FcmError")
            .and_then(|detail| detail["errorCode"].as_str())
    });
    if let Some(class) = fcm_code.and_then(|code| {
        FCM_ERROR_TYPES
            .iter()
            .find(|(name, _)| *name == code)
            .map(|(_, class)| *class)
    }) {
        return class;
    }
    let code: &str = error["status"]
        .as_str()
        .filter(|status| !status.is_empty())
        .or_else(|| {
            HTTP_STATUS_CODES
                .iter()
                .find(|(status, _)| *status == response.status)
                .map(|(_, code)| *code)
        })
        .unwrap_or("UNKNOWN");
    ERROR_CODE_TYPES
        .iter()
        .find(|(name, _)| *name == code)
        .map_or("UnknownError", |(_, class)| *class)
}

impl PushDispatcher for FcmTransport {
    fn platforms(&self) -> Vec<PushPlatformEnum> {
        if self.inner.is_some() {
            vec![PushPlatformEnum::Ios, PushPlatformEnum::Android]
        } else {
            Vec::new()
        }
    }

    fn send<'a>(
        &'a self,
        device: &'a PushDevice,
        payload: &'a PushPayloadSchema,
    ) -> BoxFuture<'a, Result<(), PushError>> {
        Box::pin(async move {
            match &self.inner {
                Some(inner) => inner.send(device, payload).await,
                None => Err(PushError {
                    kind: PushErrorKind::Disabled,
                    message: IntegrationDisabledException::new("firebase").to_string(),
                    masked_token: Some(device.masked_token()),
                    status_code: None,
                }),
            }
        })
    }
}
