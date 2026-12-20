//! Models for the `RevenueCat` webhook body and the v1 customer info.
//!
//! Port of `tempest_fastapi_sdk.integrations.subscriptions.revenuecat.schemas`.
//!
//! Every model preserves unknown fields in its `extra` map (`extra="allow"`
//! in Python) and strips surrounding whitespace on string fields
//! (`str_strip_whitespace=True`). `subscriber_attributes` is readable on
//! [`RevenueCatEvent`] and [`RevenueCatSubscriber`], and excluded from
//! serialization so customer PII (`$email`, `$phoneNumber`, ...) does not
//! leak into stored webhook payloads or JSON dumps unless copied explicitly.

use std::fmt;

use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use serde::{Deserialize, Deserializer, Serialize, de};
use serde_json::{Map, Value};

use crate::python::strip;
use crate::schemas::utc_datetime;

/// Deserialize a `String` and strip Python whitespace from both ends.
fn deserialize_trimmed_string<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<String, D::Error> {
    let raw: String = String::deserialize(deserializer)?;
    Ok(strip(&raw).to_owned())
}

/// Deserialize a non-empty `String` after stripping Python whitespace.
fn deserialize_non_empty_string<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<String, D::Error> {
    let trimmed: String = deserialize_trimmed_string(deserializer)?;
    if trimmed.is_empty() {
        return Err(de::Error::custom("String should have at least 1 character"));
    }
    Ok(trimmed)
}

/// Deserialize an `Option<String>` and strip Python whitespace when present.
fn deserialize_trimmed_option_string<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    Ok(Option::<String>::deserialize(deserializer)?.map(|raw| strip(&raw).to_owned()))
}

/// Deserialize a list of strings, turning explicit `null` into `[]` and
/// stripping Python whitespace on every element.
fn deserialize_null_trimmed_vec<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<String>, D::Error> {
    let items: Vec<String> = Option::<Vec<String>>::deserialize(deserializer)?.unwrap_or_default();
    Ok(items
        .into_iter()
        .map(|raw| strip(&raw).to_owned())
        .collect())
}

/// Deserialize a `Vec<T>`, turning explicit `null` into `[]`.
fn deserialize_null_vec<'de, T, D>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Ok(Option::<Vec<T>>::deserialize(deserializer)?.unwrap_or_default())
}

/// Deserialize a JSON object map, turning explicit `null` into `{}`.
fn deserialize_null_map<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Map<String, Value>, D::Error> {
    Ok(Option::<Map<String, Value>>::deserialize(deserializer)?.unwrap_or_default())
}

/// A store transaction identifier on [`RevenueCatSubscription`]: `RevenueCat`
/// sends either a string (such as Google Play's `GPA.…`) or an integer (such
/// as Apple's `1000000652379790`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum StoreTransactionId {
    /// String transaction identifier.
    String(String),
    /// Numeric transaction identifier.
    Int(i64),
}

impl fmt::Display for StoreTransactionId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::String(value) => formatter.write_str(value),
            Self::Int(value) => write!(formatter, "{value}"),
        }
    }
}

impl From<String> for StoreTransactionId {
    fn from(value: String) -> Self {
        Self::String(value)
    }
}

impl From<&str> for StoreTransactionId {
    fn from(value: &str) -> Self {
        Self::String(value.to_owned())
    }
}

impl From<i64> for StoreTransactionId {
    fn from(value: i64) -> Self {
        Self::Int(value)
    }
}

impl<'de> Deserialize<'de> for StoreTransactionId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value: Value = Value::deserialize(deserializer)?;
        match value {
            Value::String(text) => Ok(Self::String(strip(&text).to_owned())),
            Value::Number(number) => number
                .as_i64()
                .map(Self::Int)
                .ok_or_else(|| de::Error::custom("store_transaction_id must be a string or int")),
            _ => Err(de::Error::custom(
                "store_transaction_id must be a string or int",
            )),
        }
    }
}

/// One entry of an event's `experiments` array.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RevenueCatExperiment {
    /// ID of the experiment.
    #[serde(default, deserialize_with = "deserialize_trimmed_option_string")]
    pub experiment_id: Option<String>,
    /// Variant the subscriber was in.
    #[serde(default, deserialize_with = "deserialize_trimmed_option_string")]
    pub experiment_variant: Option<String>,
    /// Enrollment time, epoch milliseconds.
    #[serde(default)]
    pub enrolled_at_ms: Option<i64>,
    /// Unknown fields preserved from the payload (`extra="allow"`).
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The `event` object of a `RevenueCat` webhook (format `1.0`).
///
/// Only the fields that drive a decision are named; the rest (`price`,
/// `tax_percentage`, `adjustments`, `transferred_from`, ...) stay readable
/// through [`extra`](Self::extra).
///
/// [`subscriber_attributes`](Self::subscriber_attributes) is excluded from
/// serialization so customer PII is not persisted by default.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RevenueCatEvent {
    /// Unique id of the event. Retries reuse the same `id` (the inbox
    /// idempotency key).
    #[serde(deserialize_with = "deserialize_non_empty_string")]
    pub id: String,
    /// The event type, as delivered (`event.type` in JSON). Compare with
    /// [`RevenueCatEventTypeEnum`](super::RevenueCatEventTypeEnum).
    #[serde(rename = "type", deserialize_with = "deserialize_non_empty_string")]
    pub event_type: String,
    /// When the event was generated, epoch milliseconds.
    #[serde(default)]
    pub event_timestamp_ms: Option<i64>,
    /// Dashboard app the event belongs to.
    #[serde(default, deserialize_with = "deserialize_trimmed_option_string")]
    pub app_id: Option<String>,
    /// Last seen App User ID.
    #[serde(default, deserialize_with = "deserialize_trimmed_option_string")]
    pub app_user_id: Option<String>,
    /// First App User ID used.
    #[serde(default, deserialize_with = "deserialize_trimmed_option_string")]
    pub original_app_user_id: Option<String>,
    /// Every App User ID the subscriber used.
    #[serde(default, deserialize_with = "deserialize_null_trimmed_vec")]
    pub aliases: Vec<String>,
    /// Product of the subscription.
    #[serde(default, deserialize_with = "deserialize_trimmed_option_string")]
    pub product_id: Option<String>,
    /// Product switched to, on some `PRODUCT_CHANGE` events.
    #[serde(default, deserialize_with = "deserialize_trimmed_option_string")]
    pub new_product_id: Option<String>,
    /// Entitlements of the product. JSON `null` becomes `[]`.
    #[serde(default, deserialize_with = "deserialize_null_trimmed_vec")]
    pub entitlement_ids: Vec<String>,
    /// `TRIAL`, `INTRO`, `NORMAL`, ...
    #[serde(default, deserialize_with = "deserialize_trimmed_option_string")]
    pub period_type: Option<String>,
    /// Purchase time, epoch milliseconds.
    #[serde(default)]
    pub purchased_at_ms: Option<i64>,
    /// End of the period, epoch milliseconds; `None` for lifetime and
    /// non-subscription purchases.
    #[serde(default)]
    pub expiration_at_ms: Option<i64>,
    /// End of the grace period, epoch milliseconds (only on `BILLING_ISSUE`).
    #[serde(default)]
    pub grace_period_expiration_at_ms: Option<i64>,
    /// Auto-resume time, epoch milliseconds (only on `SUBSCRIPTION_PAUSED`).
    #[serde(default)]
    pub auto_resume_at_ms: Option<i64>,
    /// `SANDBOX` or `PRODUCTION`.
    #[serde(default, deserialize_with = "deserialize_trimmed_option_string")]
    pub environment: Option<String>,
    /// Store of the purchase.
    #[serde(default, deserialize_with = "deserialize_trimmed_option_string")]
    pub store: Option<String>,
    /// Store transaction id.
    #[serde(default, deserialize_with = "deserialize_trimmed_option_string")]
    pub transaction_id: Option<String>,
    /// First transaction of the subscription.
    #[serde(default, deserialize_with = "deserialize_trimmed_option_string")]
    pub original_transaction_id: Option<String>,
    /// Reason on `CANCELLATION`.
    #[serde(default, deserialize_with = "deserialize_trimmed_option_string")]
    pub cancel_reason: Option<String>,
    /// Reason on `EXPIRATION`.
    #[serde(default, deserialize_with = "deserialize_trimmed_option_string")]
    pub expiration_reason: Option<String>,
    /// Whether the renewal converted from a free trial (only on `RENEWAL`).
    #[serde(default)]
    pub is_trial_conversion: Option<bool>,
    /// Experiments the subscriber was enrolled in.
    #[serde(default, deserialize_with = "deserialize_null_vec")]
    pub experiments: Vec<RevenueCatExperiment>,
    /// Customer attributes (`$email`, `$phoneNumber`, ...). Readable in
    /// Rust, excluded from serialization.
    #[serde(default, skip_serializing, deserialize_with = "deserialize_null_map")]
    pub subscriber_attributes: Map<String, Value>,
    /// Unknown fields preserved from the payload (`extra="allow"`).
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl RevenueCatEvent {
    /// Build an event with `id` and `event_type`, leaving every optional field
    /// unset.
    #[must_use]
    pub fn new(id: impl Into<String>, event_type: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            event_type: event_type.into(),
            ..Self::default()
        }
    }
}

/// The whole body `RevenueCat` POSTs: `api_version` plus `event`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RevenueCatWebhook {
    /// Version of the webhook format (`"1.0"`).
    #[serde(default, deserialize_with = "deserialize_trimmed_string")]
    pub api_version: String,
    /// The event payload.
    pub event: RevenueCatEvent,
    /// Unknown top-level fields preserved from the payload (`extra="allow"`).
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl RevenueCatWebhook {
    /// Build the redacted JSON payload recorded by the webhook router.
    ///
    /// Matches Python's `webhook.model_dump(mode="json", exclude_unset=True)`:
    /// `subscriber_attributes` is always excluded (enforced by
    /// `#[serde(skip_serializing)]`), string values carry the validated
    /// trimmed text, `null` collections become `[]`, and fields that were not
    /// present in `raw_body` are omitted.
    #[cfg(all(feature = "api", feature = "db"))]
    pub(crate) fn redacted_inbox_payload(&self, raw_body: &[u8]) -> Value {
        let mut dumped: Value = serde_json::to_value(self).unwrap_or(Value::Null);
        let Ok(raw) = serde_json::from_slice::<Value>(raw_body) else {
            return dumped;
        };
        keep_present_keys(&mut dumped, &raw);
        if let (Some(event_dump), Some(event_raw)) = (dumped.get_mut("event"), raw.get("event")) {
            keep_present_keys(event_dump, event_raw);
            if let (Some(Value::Array(exp_dump)), Some(Value::Array(exp_raw))) = (
                event_dump.get_mut("experiments"),
                event_raw.get("experiments"),
            ) {
                for (item_dump, item_raw) in exp_dump.iter_mut().zip(exp_raw.iter()) {
                    keep_present_keys(item_dump, item_raw);
                }
            }
        }
        dumped
    }
}

/// Retain only the object keys of `dumped` that were present in `raw`.
#[cfg(all(feature = "api", feature = "db"))]
fn keep_present_keys(dumped: &mut Value, raw: &Value) {
    let (Value::Object(dumped_map), Value::Object(raw_map)) = (dumped, raw) else {
        return;
    };
    dumped_map.retain(|key, _| raw_map.contains_key(key));
}

/// One entry of `subscriber.entitlements` (keyed by entitlement id).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RevenueCatEntitlement {
    /// When access ends; `None` for lifetime.
    #[serde(default, with = "utc_datetime::option")]
    pub expires_date: Option<DateTime<Utc>>,
    /// End of the grace period.
    #[serde(default, with = "utc_datetime::option")]
    pub grace_period_expires_date: Option<DateTime<Utc>>,
    /// Product granting the entitlement.
    #[serde(default, deserialize_with = "deserialize_trimmed_option_string")]
    pub product_identifier: Option<String>,
    /// Latest purchase date.
    #[serde(default, with = "utc_datetime::option")]
    pub purchase_date: Option<DateTime<Utc>>,
    /// Unknown fields preserved from the payload (`extra="allow"`).
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// One entry of `subscriber.subscriptions` (keyed by product id).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RevenueCatSubscription {
    /// End of the current period.
    #[serde(default, with = "utc_datetime::option")]
    pub expires_date: Option<DateTime<Utc>>,
    /// Start of the current period.
    #[serde(default, with = "utc_datetime::option")]
    pub purchase_date: Option<DateTime<Utc>>,
    /// First purchase.
    #[serde(default, with = "utc_datetime::option")]
    pub original_purchase_date: Option<DateTime<Utc>>,
    /// `normal`, `trial`, `intro` (lowercase in the v1 REST API).
    #[serde(default, deserialize_with = "deserialize_trimmed_option_string")]
    pub period_type: Option<String>,
    /// `app_store`, `play_store`, ... (lowercase in the v1 REST API).
    #[serde(default, deserialize_with = "deserialize_trimmed_option_string")]
    pub store: Option<String>,
    /// Whether the purchase is a sandbox one.
    #[serde(default)]
    pub is_sandbox: Option<bool>,
    /// When auto-renew was turned off.
    #[serde(default, with = "utc_datetime::option")]
    pub unsubscribe_detected_at: Option<DateTime<Utc>>,
    /// When a charge failed.
    #[serde(default, with = "utc_datetime::option")]
    pub billing_issues_detected_at: Option<DateTime<Utc>>,
    /// End of the grace period.
    #[serde(default, with = "utc_datetime::option")]
    pub grace_period_expires_date: Option<DateTime<Utc>>,
    /// When the subscription was refunded.
    #[serde(default, with = "utc_datetime::option")]
    pub refunded_at: Option<DateTime<Utc>>,
    /// When a paused subscription resumes.
    #[serde(default, with = "utc_datetime::option")]
    pub auto_resume_date: Option<DateTime<Utc>>,
    /// `PURCHASED` or `FAMILY_SHARED`.
    #[serde(default, deserialize_with = "deserialize_trimmed_option_string")]
    pub ownership_type: Option<String>,
    /// The store's transaction id (string or integer).
    #[serde(default)]
    pub store_transaction_id: Option<StoreTransactionId>,
    /// Unknown fields preserved from the payload (`extra="allow"`).
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `subscriber` of the v1 customer info.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RevenueCatSubscriber {
    /// App User ID the customer was first known by.
    #[serde(default, deserialize_with = "deserialize_trimmed_option_string")]
    pub original_app_user_id: Option<String>,
    /// When `RevenueCat` first saw the customer.
    #[serde(default, with = "utc_datetime::option")]
    pub first_seen: Option<DateTime<Utc>>,
    /// When `RevenueCat` last saw the customer.
    #[serde(default, with = "utc_datetime::option")]
    pub last_seen: Option<DateTime<Utc>>,
    /// Where the customer manages the active subscription; `None` when absent.
    #[serde(default, deserialize_with = "deserialize_trimmed_option_string")]
    pub management_url: Option<String>,
    /// Every entitlement, expired ones included.
    #[serde(default)]
    pub entitlements: IndexMap<String, RevenueCatEntitlement>,
    /// Subscriptions by product id.
    #[serde(default)]
    pub subscriptions: IndexMap<String, RevenueCatSubscription>,
    /// One-off purchases by product id.
    #[serde(default)]
    pub non_subscriptions: IndexMap<String, Vec<Map<String, Value>>>,
    /// Customer attributes (only returned to a secret API key). Excluded from
    /// serialization.
    #[serde(default, skip_serializing)]
    pub subscriber_attributes: Map<String, Value>,
    /// Unknown fields preserved from the payload (`extra="allow"`).
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Body of `GET /v1/subscribers/{app_user_id}`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RevenueCatCustomerInfo {
    /// When `RevenueCat` answered.
    #[serde(default, with = "utc_datetime::option")]
    pub request_date: Option<DateTime<Utc>>,
    /// The same instant, epoch milliseconds.
    #[serde(default)]
    pub request_date_ms: Option<i64>,
    /// The customer record.
    #[serde(default)]
    pub subscriber: RevenueCatSubscriber,
    /// Unknown top-level fields preserved from the payload (`extra="allow"`).
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}
