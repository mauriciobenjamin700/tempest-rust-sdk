//! The browser's `PushSubscription` and the payload its service worker
//! reads: the port of `tempest_fastapi_sdk.webpush.schemas`.

use serde::Serialize;
use serde_json::{Map, Value};

use crate::Loc;
use crate::python::dumps_compact;
use crate::schemas::ValidateError;
use crate::schemas::input::{
    FromInput, InputErrors, Schema, field_loc, literal, min_length, not_an_object, value_error,
};

/// The `keys` object of `PushSubscription.toJSON()`: Python's
/// `WebPushKeysSchema`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, crate::Schema)]
pub struct WebPushKeysSchema {
    /// Client ECDH P-256 public key, URL-safe base64.
    #[schema(min_length = 1)]
    pub p256dh: String,
    /// Client auth secret, URL-safe base64: the IKM of the RFC 8291 key
    /// derivation.
    #[schema(min_length = 1)]
    pub auth: String,
}

/// `PushSubscription.toJSON()` as the server stores it: Python's
/// `WebPushSubscriptionSchema`.
///
/// Read from JSON with [`Schema::model_validate`], which takes
/// `expirationTime` (or `expiration_time`) and refuses an endpoint that is
/// not an `https://` URL with a host. That is only the shape check; the
/// dispatcher decides at send time whether the host is safe to contact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WebPushSubscriptionSchema {
    /// Push service endpoint URL.
    pub endpoint: String,
    /// Encryption keys.
    pub keys: WebPushKeysSchema,
    /// Expiration in milliseconds since epoch; `expirationTime` on the wire.
    #[serde(rename = "expirationTime")]
    pub expiration_time: Option<i64>,
}

/// The split of an URL Python's `urllib.parse.urlsplit` makes, as far as
/// the push code reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SplitUrl {
    /// The scheme, lower case; empty when there is none.
    pub scheme: String,
    /// Everything between `//` and the path, as written.
    pub netloc: String,
}

impl SplitUrl {
    /// `parts.hostname`: the netloc without credentials and port, brackets
    /// stripped, lower case; `None` when empty.
    pub(crate) fn hostname(&self) -> Option<String> {
        let host_port: &str = self
            .netloc
            .rsplit_once('@')
            .map_or(self.netloc.as_str(), |(_, rest)| rest);
        let host: &str = if let Some(rest) = host_port.strip_prefix('[') {
            rest.split(']').next().unwrap_or_default()
        } else {
            host_port.split(':').next().unwrap_or_default()
        };
        (!host.is_empty()).then(|| host.to_lowercase())
    }
}

/// `urllib.parse.urlsplit(url)` for the scheme and the netloc.
///
/// `None` where Python raises `ValueError`: a bracket without its pair in
/// the netloc, or a bracketed host that is not an IPv6 address.
pub(crate) fn urlsplit(url: &str) -> Option<SplitUrl> {
    let cleaned: String = url
        .trim_matches(|character: char| character <= ' ')
        .chars()
        .filter(|character| !matches!(character, '\t' | '\r' | '\n'))
        .collect();
    let mut scheme: String = String::new();
    let mut rest: &str = &cleaned;
    if let Some((candidate, after)) = cleaned.split_once(':')
        && candidate
            .chars()
            .next()
            .is_some_and(|first| first.is_ascii_alphabetic())
        && candidate.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '+' | '-' | '.')
        })
    {
        scheme = candidate.to_ascii_lowercase();
        rest = after;
    }
    let mut netloc: String = String::new();
    if let Some(after) = rest.strip_prefix("//") {
        let end: usize = after.find(['/', '?', '#']).unwrap_or(after.len());
        after[..end].clone_into(&mut netloc);
        let opens: bool = netloc.contains('[');
        let closes: bool = netloc.contains(']');
        if opens != closes {
            return None;
        }
        if opens {
            let bracketed: &str = netloc
                .split('[')
                .nth(1)
                .and_then(|inner| inner.split(']').next())
                .unwrap_or_default();
            let address: &str = bracketed.split('%').next().unwrap_or_default();
            if address.parse::<std::net::Ipv6Addr>().is_err() && !bracketed.starts_with(['v', 'V'])
            {
                return None;
            }
        }
    }
    Some(SplitUrl { scheme, netloc })
}

/// The value of the first of `names` present in `object`, with its key.
fn aliased<'a>(
    object: &'a Map<String, Value>,
    names: &[&'static str],
) -> Option<(&'static str, &'a Value)> {
    names
        .iter()
        .find_map(|name| object.get(*name).map(|value| (*name, value)))
}

/// Parse an optional field read under `names` (alias first).
#[expect(
    clippy::option_option,
    reason = "the outer `None` is a field that failed, the inner one a field absent or null"
)]
pub(crate) fn optional<T: FromInput>(
    object: &Map<String, Value>,
    names: &[&'static str],
    loc: &[Loc],
    errors: &mut InputErrors,
) -> Option<Option<T>> {
    match aliased(object, names) {
        None => Some(None),
        Some((name, raw)) => <Option<T>>::from_input(raw, &field_loc(loc, name), errors),
    }
}

/// Parse a required string field with `min_length=1`.
pub(crate) fn required_text(
    object: &Map<String, Value>,
    name: &str,
    loc: &[Loc],
    errors: &mut InputErrors,
    missing_input: &Value,
) -> Option<(String, Value)> {
    let field: Vec<Loc> = field_loc(loc, name);
    let Some(raw) = object.get(name) else {
        errors.missing(&field, missing_input);
        return None;
    };
    let text: String = String::from_input(raw, &field, errors)?;
    min_length(&text, 1, &field, raw, errors).then(|| (text, raw.clone()))
}

impl Schema for WebPushSubscriptionSchema {
    const FIELDS: &'static [(&'static str, bool)] = &[
        ("endpoint", false),
        ("keys", false),
        ("expirationTime", false),
    ];

    fn from_object(
        object: &Map<String, Value>,
        loc: &[Loc],
        errors: &mut InputErrors,
        missing_input: &Value,
    ) -> Option<Self> {
        let endpoint: Option<String> =
            required_text(object, "endpoint", loc, errors, missing_input).and_then(
                |(text, raw)| {
                    let field: Vec<Loc> = field_loc(loc, "endpoint");
                    match urlsplit(&text) {
                        None => {
                            value_error(&field, &raw, "Invalid endpoint URL", errors);
                            None
                        }
                        Some(parts) if parts.scheme != "https" || parts.netloc.is_empty() => {
                            value_error(&field, &raw, "Push endpoints must be HTTPS URLs.", errors);
                            None
                        }
                        Some(_) => Some(text),
                    }
                },
            );
        let keys_loc: Vec<Loc> = field_loc(loc, "keys");
        let keys: Option<WebPushKeysSchema> = if let Some(raw) = object.get("keys") {
            WebPushKeysSchema::from_input(raw, &keys_loc, errors)
        } else {
            errors.missing(&keys_loc, missing_input);
            None
        };
        let expiration_time: Option<Option<i64>> =
            optional(object, &["expirationTime", "expiration_time"], loc, errors);
        Some(Self {
            endpoint: endpoint?,
            keys: keys?,
            expiration_time: expiration_time?,
        })
    }
}

impl FromInput for WebPushSubscriptionSchema {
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

/// One notification button: Python's `WebPushActionSchema`.
///
/// `url` is not part of the browser's `NotificationAction`: the
/// tempest-react-sdk push handler opens it when this button is clicked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, crate::Schema)]
pub struct WebPushActionSchema {
    /// Identifier delivered as `event.action` on click.
    #[schema(min_length = 1)]
    pub action: String,
    /// Button label.
    #[schema(min_length = 1)]
    pub title: String,
    /// Button icon URL.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// Page opened when this button is clicked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// The `vibrate` option: one duration or a pattern, in milliseconds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum WebPushVibrate {
    /// A single vibration.
    Duration(i64),
    /// Vibrate, pause, vibrate…
    Pattern(Vec<i64>),
}

/// The `dir` option: Python's `Literal["auto", "ltr", "rtl"]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum WebPushDir {
    /// The browser decides.
    Auto,
    /// Left to right.
    Ltr,
    /// Right to left.
    Rtl,
}

/// The JSON payload of a push, in the shape the service worker reads:
/// Python's `WebPushPayloadSchema` (tempest-react-sdk's `PushPayload`).
///
/// The click destination is the top-level `url`. A string `data["url"]`
/// fills `url` when `url` is `None`, as the Python model validator does on
/// construction; here [`model_validate`](Schema::model_validate) and
/// [`to_json`](Self::to_json) both apply it, so a struct literal behaves as
/// the Python constructor. An empty `url` counts as a value.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WebPushPayloadSchema {
    /// Notification title.
    pub title: Option<String>,
    /// Notification body.
    pub body: Option<String>,
    /// Icon URL.
    pub icon: Option<String>,
    /// Badge icon URL (Android status bar).
    pub badge: Option<String>,
    /// Large image URL.
    pub image: Option<String>,
    /// Coalescing tag.
    pub tag: Option<String>,
    /// Page opened when the notification body is clicked.
    pub url: Option<String>,
    /// Notification buttons.
    pub actions: Option<Vec<WebPushActionSchema>>,
    /// Keep the notification until the user acts; `requireInteraction`.
    pub require_interaction: Option<bool>,
    /// Vibration pattern.
    pub vibrate: Option<WebPushVibrate>,
    /// Show without sound or vibration.
    pub silent: Option<bool>,
    /// Alert again when the same `tag` replaces an older notification.
    pub renotify: Option<bool>,
    /// Event time in epoch milliseconds.
    pub timestamp: Option<i64>,
    /// Text direction.
    pub dir: Option<WebPushDir>,
    /// BCP 47 language tag.
    pub lang: Option<String>,
    /// Application payload, forwarded to `event.notification.data`.
    pub data: Option<Map<String, Value>>,
}

impl WebPushPayloadSchema {
    /// The click destination: `url`, or a string `data["url"]` when `url`
    /// is `None`.
    fn click_url(&self) -> Option<String> {
        if self.url.is_some() {
            return self.url.clone();
        }
        self.data
            .as_ref()
            .and_then(|data| data.get("url"))
            .and_then(Value::as_str)
            .map(|text| text.trim().to_owned())
    }

    /// The payload as the service worker expects it: Python's `to_json()`.
    ///
    /// Wire names (`requireInteraction`), `None` fields left out so the
    /// browser applies its own defaults, compact JSON with non-ASCII kept.
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut object: Map<String, Value> = Map::new();
        let mut put = |name: &str, value: Option<Value>| {
            if let Some(value) = value {
                object.insert(name.to_owned(), value);
            }
        };
        put("title", self.title.clone().map(Value::from));
        put("body", self.body.clone().map(Value::from));
        put("icon", self.icon.clone().map(Value::from));
        put("badge", self.badge.clone().map(Value::from));
        put("image", self.image.clone().map(Value::from));
        put("tag", self.tag.clone().map(Value::from));
        put("url", self.click_url().map(Value::from));
        put(
            "actions",
            self.actions
                .as_ref()
                .map(|actions| serde_json::to_value(actions).unwrap_or_default()),
        );
        put(
            "requireInteraction",
            self.require_interaction.map(Value::from),
        );
        put(
            "vibrate",
            self.vibrate
                .as_ref()
                .map(|vibrate| serde_json::to_value(vibrate).unwrap_or_default()),
        );
        put("silent", self.silent.map(Value::from));
        put("renotify", self.renotify.map(Value::from));
        put("timestamp", self.timestamp.map(Value::from));
        put(
            "dir",
            self.dir
                .map(|dir| serde_json::to_value(dir).unwrap_or_default()),
        );
        put("lang", self.lang.clone().map(Value::from));
        put("data", self.data.clone().map(Value::Object));
        dumps_compact(&Value::Object(object), false)
    }
}

/// Parse `vibrate`: Pydantic's smart union of `int` and `list[int]`, with
/// each branch's errors under `int` / `list[int]` when both fail.
#[expect(
    clippy::option_option,
    reason = "the outer `None` is a field that failed, the inner one a field absent or null"
)]
fn parse_vibrate(
    raw: &Value,
    loc: &[Loc],
    errors: &mut InputErrors,
) -> Option<Option<WebPushVibrate>> {
    if raw.is_null() {
        return Some(None);
    }
    let mut single: InputErrors = InputErrors::default();
    let duration: Option<i64> = i64::from_input(raw, &[], &mut single);
    let single_error: ValidateError = match single.finish(duration) {
        Ok(value) => return Some(Some(WebPushVibrate::Duration(value))),
        Err(error) => error,
    };
    let mut pattern: InputErrors = InputErrors::default();
    let parsed: Option<Vec<i64>> = Vec::<i64>::from_input(raw, &[], &mut pattern);
    match pattern.finish(parsed) {
        Ok(values) => Some(Some(WebPushVibrate::Pattern(values))),
        Err(pattern_error) => {
            errors.absorb(&field_loc(loc, "int"), single_error);
            errors.absorb(&field_loc(loc, "list[int]"), pattern_error);
            None
        }
    }
}

impl Schema for WebPushPayloadSchema {
    const FIELDS: &'static [(&'static str, bool)] = &[
        ("title", false),
        ("body", false),
        ("icon", false),
        ("badge", false),
        ("image", false),
        ("tag", false),
        ("url", false),
        ("actions", true),
        ("requireInteraction", false),
        ("vibrate", false),
        ("silent", false),
        ("renotify", false),
        ("timestamp", false),
        ("dir", false),
        ("lang", false),
        ("data", false),
    ];

    fn from_object(
        object: &Map<String, Value>,
        loc: &[Loc],
        errors: &mut InputErrors,
        _missing_input: &Value,
    ) -> Option<Self> {
        let title = optional::<String>(object, &["title"], loc, errors);
        let body = optional::<String>(object, &["body"], loc, errors);
        let icon = optional::<String>(object, &["icon"], loc, errors);
        let badge = optional::<String>(object, &["badge"], loc, errors);
        let image = optional::<String>(object, &["image"], loc, errors);
        let tag = optional::<String>(object, &["tag"], loc, errors);
        let url = optional::<String>(object, &["url"], loc, errors);
        let actions = optional::<Vec<WebPushActionSchema>>(object, &["actions"], loc, errors);
        let require_interaction = optional::<bool>(
            object,
            &["requireInteraction", "require_interaction"],
            loc,
            errors,
        );
        let vibrate: Option<Option<WebPushVibrate>> = match object.get("vibrate") {
            None => Some(None),
            Some(raw) => parse_vibrate(raw, &field_loc(loc, "vibrate"), errors),
        };
        let silent = optional::<bool>(object, &["silent"], loc, errors);
        let renotify = optional::<bool>(object, &["renotify"], loc, errors);
        let timestamp = optional::<i64>(object, &["timestamp"], loc, errors);
        let dir: Option<Option<WebPushDir>> = match object.get("dir") {
            None | Some(Value::Null) => Some(None),
            Some(raw) => literal(
                raw,
                &[
                    ("auto", WebPushDir::Auto),
                    ("ltr", WebPushDir::Ltr),
                    ("rtl", WebPushDir::Rtl),
                ],
                &field_loc(loc, "dir"),
                errors,
            )
            .map(Some),
        };
        let lang = optional::<String>(object, &["lang"], loc, errors);
        let data = optional::<Map<String, Value>>(object, &["data"], loc, errors);
        let mut payload: Self = Self {
            title: title?,
            body: body?,
            icon: icon?,
            badge: badge?,
            image: image?,
            tag: tag?,
            url: url?,
            actions: actions?,
            require_interaction: require_interaction?,
            vibrate: vibrate?,
            silent: silent?,
            renotify: renotify?,
            timestamp: timestamp?,
            dir: dir?,
            lang: lang?,
            data: data?,
        };
        let legacy: Option<String> = payload
            .data
            .as_ref()
            .and_then(|data| data.get("url"))
            .and_then(Value::as_str)
            .map(|text| text.trim().to_owned());
        match (&payload.url, legacy) {
            (None, Some(legacy)) => payload.url = Some(legacy),
            (Some(current), Some(legacy)) if *current != legacy => {
                tracing::warn!(
                    "WebPushPayloadSchema got url={} and data['url']={}; the top-level url decides the click destination.",
                    crate::python::repr_str(current),
                    crate::python::repr_str(&legacy)
                );
            }
            _ => {}
        }
        Some(payload)
    }
}

impl FromInput for WebPushPayloadSchema {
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
