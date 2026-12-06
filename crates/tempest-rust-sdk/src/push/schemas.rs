//! Devices, payloads and fan-out results of the unified push API: the port
//! of `tempest_fastapi_sdk.push.schemas`.

use std::fmt;

use indexmap::IndexMap;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::Loc;
use crate::encoding::sha256_hex;
use crate::schemas::input::{
    FromInput, InputErrors, Schema, enum_member, field_loc, not_an_object,
};
use crate::webpush::schemas::{optional, required_text};

/// Which transport delivers to a device: Python's `PushPlatformEnum`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PushPlatformEnum {
    /// A browser, through Web Push.
    Web,
    /// An iPhone, through FCM.
    Ios,
    /// An Android phone, through FCM.
    Android,
}

impl PushPlatformEnum {
    /// Every platform with its stored value, in declaration order.
    pub const ALL: [(&'static str, Self); 3] = [
        ("web", Self::Web),
        ("ios", Self::Ios),
        ("android", Self::Android),
    ];

    /// The stored value: `web`, `ios` or `android`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Web => "web",
            Self::Ios => "ios",
            Self::Android => "android",
        }
    }

    /// The platform of a stored value.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .find(|(name, _)| *name == value)
            .map(|(_, platform)| *platform)
    }
}

impl fmt::Display for PushPlatformEnum {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromInput for PushPlatformEnum {
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        enum_member(input, &Self::ALL, loc, errors)
    }
}

/// A device token as it may appear in a log line: the first 12 hex
/// characters of its SHA-256. Never log the raw token, which is a delivery
/// credential.
#[must_use]
pub fn mask_push_token(token: &str) -> String {
    sha256_hex(token)[..12].to_owned()
}

/// One delivery target, whatever the platform: Python's `PushDevice`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushDevice {
    /// The platform, which picks the transport.
    pub platform: PushPlatformEnum,
    /// The push endpoint URL (web) or the FCM registration token (phones).
    pub token: String,
    /// The browser's ECDH public key; web only.
    pub p256dh: Option<String>,
    /// The browser's auth secret; web only.
    pub auth: Option<String>,
    /// The browser's `expirationTime`, milliseconds since epoch.
    pub expiration_time: Option<i64>,
}

impl PushDevice {
    /// A device with no encryption keys: a phone.
    #[must_use]
    pub fn new(platform: PushPlatformEnum, token: impl Into<String>) -> Self {
        Self {
            platform,
            token: token.into(),
            p256dh: None,
            auth: None,
            expiration_time: None,
        }
    }

    /// `<platform>/<masked token>`: the device as logs and results name it.
    #[must_use]
    pub fn masked_token(&self) -> String {
        format!("{}/{}", self.platform, mask_push_token(&self.token))
    }
}

/// The notification, in the subset both transports carry: Python's
/// `PushPayloadSchema`.
///
/// `image` is the icon on Web Push and `notification.image` on FCM; `tag`
/// coalesces (Web Push `tag`, FCM `collapse_key` / `apns-collapse-id`).
/// `data` is string to string because FCM refuses anything else.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, crate::Schema)]
pub struct PushPayloadSchema {
    /// Heading shown by the OS notification UI.
    pub title: Option<String>,
    /// Short text shown below the title.
    pub body: Option<String>,
    /// HTTPS URL of the notification image.
    pub image: Option<String>,
    /// Newer notifications with the same tag replace older ones.
    pub tag: Option<String>,
    /// String-to-string map handed to the client.
    #[schema(default)]
    pub data: IndexMap<String, String>,
}

/// What a client sends to register a device: Python's
/// `DeviceRegistrationSchema`.
///
/// Read with [`Schema::model_validate`], which takes `expirationTime` or
/// `expiration_time`; serialized with `expirationTime`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeviceRegistrationSchema {
    /// Push endpoint URL (web) or FCM registration token (phones).
    pub token: String,
    /// Which transport delivers to the device.
    pub platform: PushPlatformEnum,
    /// URL-safe base64 ECDH P-256 public key; web only.
    pub p256dh: Option<String>,
    /// URL-safe base64 auth secret; web only.
    pub auth: Option<String>,
    /// Browser `expirationTime` in milliseconds since epoch.
    #[serde(rename = "expirationTime")]
    pub expiration_time: Option<i64>,
    /// Client build identifier stored with the device.
    pub app_version: Option<String>,
}

impl Schema for DeviceRegistrationSchema {
    const FIELDS: &'static [(&'static str, bool)] = &[
        ("token", false),
        ("platform", false),
        ("p256dh", false),
        ("auth", false),
        ("expirationTime", false),
        ("app_version", false),
    ];

    fn from_object(
        object: &Map<String, Value>,
        loc: &[Loc],
        errors: &mut InputErrors,
        missing_input: &Value,
    ) -> Option<Self> {
        let token: Option<String> =
            required_text(object, "token", loc, errors, missing_input).map(|(text, _)| text);
        let platform_loc: Vec<Loc> = field_loc(loc, "platform");
        let platform: Option<PushPlatformEnum> = if let Some(raw) = object.get("platform") {
            PushPlatformEnum::from_input(raw, &platform_loc, errors)
        } else {
            errors.missing(&platform_loc, missing_input);
            None
        };
        let p256dh: Option<Option<String>> = optional(object, &["p256dh"], loc, errors);
        let auth: Option<Option<String>> = optional(object, &["auth"], loc, errors);
        let expiration_time: Option<Option<i64>> =
            optional(object, &["expirationTime", "expiration_time"], loc, errors);
        let app_version: Option<Option<String>> = optional(object, &["app_version"], loc, errors);
        Some(Self {
            token: token?,
            platform: platform?,
            p256dh: p256dh?,
            auth: auth?,
            expiration_time: expiration_time?,
            app_version: app_version?,
        })
    }
}

impl FromInput for DeviceRegistrationSchema {
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        match input {
            Value::Object(object) => Self::from_object(object, loc, errors, input),
            other => {
                not_an_object(loc, other, errors);
                None
            }
        }
    }
}

/// The outcome of one delivery attempt: Python's `PushResult`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushResult {
    /// The device's platform.
    pub platform: PushPlatformEnum,
    /// The device, masked.
    pub masked_token: String,
    /// The transport accepted the notification.
    pub delivered: bool,
    /// The provider disowned the device and its row was deleted.
    pub pruned: bool,
    /// Why the delivery failed, when it failed and the row stays.
    pub error: Option<String>,
}

/// The outcome of a fan-out: Python's `PushFanoutResult`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PushFanoutResult {
    /// One result per device a transport was tried for.
    pub results: Vec<PushResult>,
    /// Masked devices no transport serves, never attempted.
    pub skipped: Vec<String>,
}

impl PushFanoutResult {
    /// How many devices accepted the notification.
    #[must_use]
    pub fn delivered(&self) -> usize {
        self.results
            .iter()
            .filter(|result| result.delivered)
            .count()
    }

    /// The masked devices pruned.
    #[must_use]
    pub fn pruned(&self) -> Vec<String> {
        self.results
            .iter()
            .filter(|result| result.pruned)
            .map(|result| result.masked_token.clone())
            .collect()
    }

    /// The masked devices that failed and keep their row.
    #[must_use]
    pub fn failed(&self) -> Vec<String> {
        self.results
            .iter()
            .filter(|result| !result.delivered && !result.pruned)
            .map(|result| result.masked_token.clone())
            .collect()
    }

    /// `{"delivered", "pruned", "failed", "skipped"}`: Python's `as_dict`,
    /// what a route returns.
    #[must_use]
    pub fn as_dict(&self) -> Value {
        json!({
            "delivered": self.delivered(),
            "pruned": self.pruned(),
            "failed": self.failed(),
            "skipped": self.skipped,
        })
    }
}
