//! Translate a `RevenueCat` event into one normalized subscription state.
//!
//! Port of `tempest_fastapi_sdk.integrations.subscriptions.revenuecat.snapshot`.
//!
//! [`normalize`] reduces twenty-one documented `RevenueCat` event types into a
//! single [`SubscriptionSnapshot`], leaving product-specific entitlement rules
//! to the service layer. An unknown event type maps to
//! [`SubscriptionStatusEnum::Unknown`] instead of failing.

use std::fmt;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::events::{RevenueCatEventTypeEnum, RevenueCatPeriodTypeEnum, RevenueCatReasonEnum};
use super::schemas::RevenueCatEvent;
use crate::schemas::utc_datetime;

/// Normalized state of a subscription after one event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SubscriptionStatusEnum {
    /// Active, in a free trial period (`"trial"`).
    Trial,
    /// Active and paid, or a one-off purchase (`"active"`).
    Active,
    /// Renewal turned off; access normally lasts until `period_end` (`"cancelled"`).
    Cancelled,
    /// A charge failed; not expired (`"billing_issue"`).
    BillingIssue,
    /// A Google Play pause starts at the end of the period (`"pause_scheduled"`).
    PauseScheduled,
    /// The pause started; access is gone until it resumes (`"paused"`).
    Paused,
    /// Access should be removed (`"expired"`).
    Expired,
    /// The latest period was refunded (`"refunded"`).
    Refunded,
    /// `RevenueCat` granted temporary access (at most 24 hours) during a store
    /// outage (`"temporary_grant"`).
    TemporaryGrant,
    /// A documented event that does not move the subscription state (`"no_change"`).
    NoChange,
    /// An event type this release does not know (`"unknown"`).
    Unknown,
}

impl SubscriptionStatusEnum {
    /// Every status member, in declaration order.
    pub const MEMBERS: &'static [Self] = &[
        Self::Trial,
        Self::Active,
        Self::Cancelled,
        Self::BillingIssue,
        Self::PauseScheduled,
        Self::Paused,
        Self::Expired,
        Self::Refunded,
        Self::TemporaryGrant,
        Self::NoChange,
        Self::Unknown,
    ];

    /// The wire string value matching Python's `SubscriptionStatusEnum`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Trial => "trial",
            Self::Active => "active",
            Self::Cancelled => "cancelled",
            Self::BillingIssue => "billing_issue",
            Self::PauseScheduled => "pause_scheduled",
            Self::Paused => "paused",
            Self::Expired => "expired",
            Self::Refunded => "refunded",
            Self::TemporaryGrant => "temporary_grant",
            Self::NoChange => "no_change",
            Self::Unknown => "unknown",
        }
    }

    /// The member whose wire value is `value`, or `None`.
    #[must_use]
    pub fn from_value(value: &str) -> Option<Self> {
        Self::MEMBERS
            .iter()
            .copied()
            .find(|member| member.as_str() == value)
    }
}

impl fmt::Display for SubscriptionStatusEnum {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl Serialize for SubscriptionStatusEnum {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for SubscriptionStatusEnum {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw: String = String::deserialize(deserializer)?;
        Self::from_value(&raw).ok_or_else(|| {
            serde::de::Error::custom(format!("unknown SubscriptionStatusEnum value: {raw}"))
        })
    }
}

/// The subscription state one `RevenueCat` event leaves behind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SubscriptionSnapshot {
    /// The normalized state.
    pub status: SubscriptionStatusEnum,
    /// The event id it came from.
    pub event_id: String,
    /// The event type, as delivered.
    pub event_type: String,
    /// Last seen App User ID.
    pub app_user_id: Option<String>,
    /// First App User ID.
    pub original_app_user_id: Option<String>,
    /// Every App User ID of the subscriber.
    pub aliases: Vec<String>,
    /// Product of the subscription.
    pub product_id: Option<String>,
    /// Product switched to, on a `PRODUCT_CHANGE`.
    pub new_product_id: Option<String>,
    /// Entitlements of the product.
    pub entitlement_ids: Vec<String>,
    /// `TRIAL`, `INTRO`, `NORMAL`, ...
    pub period_type: Option<String>,
    /// Store of the purchase.
    pub store: Option<String>,
    /// `SANDBOX` or `PRODUCTION`.
    pub environment: Option<String>,
    /// Start of the period, UTC.
    #[serde(with = "utc_datetime::option")]
    pub purchased_at: Option<DateTime<Utc>>,
    /// End of the period, UTC; `None` for a lifetime or one-off purchase.
    #[serde(with = "utc_datetime::option")]
    pub period_end: Option<DateTime<Utc>>,
    /// End of the grace period, UTC.
    #[serde(with = "utc_datetime::option")]
    pub grace_period_end: Option<DateTime<Utc>>,
    /// `cancel_reason` or `expiration_reason`.
    pub reason: Option<String>,
    /// When `RevenueCat` generated the event, UTC.
    #[serde(with = "utc_datetime::option")]
    pub event_at: Option<DateTime<Utc>>,
}

/// Convert `RevenueCat`'s epoch milliseconds into a UTC timestamp.
fn from_ms(value: Option<i64>) -> Option<DateTime<Utc>> {
    value.and_then(DateTime::from_timestamp_millis)
}

/// Pick the normalized status for one event.
fn status_for(event: &RevenueCatEvent) -> SubscriptionStatusEnum {
    match RevenueCatEventTypeEnum::from_value(&event.event_type) {
        Some(
            RevenueCatEventTypeEnum::InitialPurchase
            | RevenueCatEventTypeEnum::Renewal
            | RevenueCatEventTypeEnum::Uncancellation
            | RevenueCatEventTypeEnum::NonRenewingPurchase
            | RevenueCatEventTypeEnum::ProductChange
            | RevenueCatEventTypeEnum::SubscriptionExtended
            | RevenueCatEventTypeEnum::RefundReversed,
        ) => {
            if event.period_type.as_deref() == Some(RevenueCatPeriodTypeEnum::Trial.as_str()) {
                SubscriptionStatusEnum::Trial
            } else {
                SubscriptionStatusEnum::Active
            }
        }
        Some(RevenueCatEventTypeEnum::Cancellation) => match event.cancel_reason.as_deref() {
            Some(reason) if reason == RevenueCatReasonEnum::CustomerSupport.as_str() => {
                SubscriptionStatusEnum::Refunded
            }
            Some(reason) if reason == RevenueCatReasonEnum::BillingError.as_str() => {
                SubscriptionStatusEnum::BillingIssue
            }
            _ => SubscriptionStatusEnum::Cancelled,
        },
        Some(RevenueCatEventTypeEnum::BillingIssue) => SubscriptionStatusEnum::BillingIssue,
        Some(RevenueCatEventTypeEnum::SubscriptionPaused) => SubscriptionStatusEnum::PauseScheduled,
        Some(RevenueCatEventTypeEnum::Expiration) => {
            if event.expiration_reason.as_deref()
                == Some(RevenueCatReasonEnum::SubscriptionPaused.as_str())
            {
                SubscriptionStatusEnum::Paused
            } else {
                SubscriptionStatusEnum::Expired
            }
        }
        Some(RevenueCatEventTypeEnum::TemporaryEntitlementGrant) => {
            SubscriptionStatusEnum::TemporaryGrant
        }
        Some(
            RevenueCatEventTypeEnum::Test
            | RevenueCatEventTypeEnum::Transfer
            | RevenueCatEventTypeEnum::ExperimentEnrollment
            | RevenueCatEventTypeEnum::VirtualCurrencyTransaction
            | RevenueCatEventTypeEnum::SubscriberAlias
            | RevenueCatEventTypeEnum::PurchaseRedeemed
            | RevenueCatEventTypeEnum::InvoiceIssuance
            | RevenueCatEventTypeEnum::PriceIncreaseConsentRequired
            | RevenueCatEventTypeEnum::PriceIncreaseConsentApproved,
        ) => SubscriptionStatusEnum::NoChange,
        None => SubscriptionStatusEnum::Unknown,
    }
}

/// Reduce one `RevenueCat` event to a [`SubscriptionSnapshot`].
///
/// Never fails on an event type: an unknown type produces
/// [`SubscriptionStatusEnum::Unknown`] with the identity fields filled so the
/// service can log it and move on.
#[must_use]
pub fn normalize(event: &RevenueCatEvent) -> SubscriptionSnapshot {
    let reason: Option<String> = match &event.cancel_reason {
        Some(value) if !value.is_empty() => Some(value.clone()),
        _ => event.expiration_reason.clone(),
    };
    SubscriptionSnapshot {
        status: status_for(event),
        event_id: event.id.clone(),
        event_type: event.event_type.clone(),
        app_user_id: event.app_user_id.clone(),
        original_app_user_id: event.original_app_user_id.clone(),
        aliases: event.aliases.clone(),
        product_id: event.product_id.clone(),
        new_product_id: event.new_product_id.clone(),
        entitlement_ids: event.entitlement_ids.clone(),
        period_type: event.period_type.clone(),
        store: event.store.clone(),
        environment: event.environment.clone(),
        purchased_at: from_ms(event.purchased_at_ms),
        period_end: from_ms(event.expiration_at_ms),
        grace_period_end: from_ms(event.grace_period_expiration_at_ms),
        reason,
        event_at: from_ms(event.event_timestamp_ms),
    }
}
