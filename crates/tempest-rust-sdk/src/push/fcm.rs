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
use serde_json::{Map, Value, json};

use super::schemas::{PushDevice, PushPayloadSchema, PushPlatformEnum};
use super::transport::{PushDispatcher, PushError, PushErrorKind};
pub use crate::auth::google_account::{FcmConfigError, FcmCredentials};
use crate::auth::google_account::{
    GoogleSession, MAX_REFRESH_ATTEMPTS, RefreshError, client_header,
};
use crate::core::{BoxFuture, Clock};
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
    session: GoogleSession,
    url: String,
    dry_run: bool,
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
                session: GoogleSession::new(credentials, client, options.wall_clock),
                dry_run: options.dry_run,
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
            settings
                .firebase_credentials_json
                .get_secret_value()
                .to_owned()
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
        self.session
            .client()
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
        let credential_refused = || {
            PushError::failed(
                format!("FCM credential refused while sending to {masked}: RefreshError"),
                device,
            )
        };
        let body: Vec<u8> = self.message(device, payload);
        let mut token: String = self
            .session
            .token(false)
            .await
            .map_err(|RefreshError| credential_refused())?;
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
                    .session
                    .token(true)
                    .await
                    .map_err(|RefreshError| credential_refused())?;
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
