//! The closed vocabularies of a `RevenueCat` webhook, as enums.
//!
//! Port of `tempest_fastapi_sdk.integrations.subscriptions.revenuecat.events`.
//!
//! `RevenueCat` documents that new fields and event types may be added
//! without changing the API version. That is why the webhook models keep
//! these fields as `String` and the enums are for comparing: every member
//! compares equal to its string value, and a value this release does not
//! know still parses.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

macro_rules! revenuecat_enum {
    ($(#[$meta:meta])* $name:ident { $($(#[$variant_meta:meta])* $variant:ident => $value:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $name {
            $($(#[$variant_meta])* $variant),+
        }

        impl $name {
            /// Every documented member, in declaration order.
            pub const MEMBERS: &'static [Self] = &[$(Self::$variant),+];

            /// The string value `RevenueCat` sends on the wire.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $value),+
                }
            }

            /// The member whose wire value is exactly `value`, or `None`.
            #[must_use]
            pub fn from_value(value: &str) -> Option<Self> {
                Self::MEMBERS
                    .iter()
                    .copied()
                    .find(|member| member.as_str() == value)
            }

            /// Whether `value` is a documented member of this vocabulary.
            #[must_use]
            pub fn has_value(value: &str) -> bool {
                Self::from_value(value).is_some()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str(self.as_str())
            }
        }

        impl PartialEq<&str> for $name {
            fn eq(&self, other: &&str) -> bool {
                self.as_str() == *other
            }
        }

        impl PartialEq<str> for $name {
            fn eq(&self, other: &str) -> bool {
                self.as_str() == other
            }
        }

        impl PartialEq<String> for $name {
            fn eq(&self, other: &String) -> bool {
                self.as_str() == other
            }
        }

        impl PartialEq<$name> for &str {
            fn eq(&self, other: &$name) -> bool {
                *self == other.as_str()
            }
        }

        impl PartialEq<$name> for str {
            fn eq(&self, other: &$name) -> bool {
                self == other.as_str()
            }
        }

        impl PartialEq<$name> for String {
            fn eq(&self, other: &$name) -> bool {
                self.as_str() == other.as_str()
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(self.as_str())
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let raw: String = String::deserialize(deserializer)?;
                Self::from_value(&raw).ok_or_else(|| {
                    serde::de::Error::custom(format!("unknown {} value: {raw}", stringify!($name)))
                })
            }
        }
    };
}

revenuecat_enum! {
    /// Every `event.type` the `RevenueCat` documentation lists.
    ///
    /// `SubscriberAlias` is marked deprecated by `RevenueCat` ("New projects
    /// don't receive this webhook") and stays here because older projects
    /// still do.
    RevenueCatEventTypeEnum {
        /// `TEST`: synthetic test event from the dashboard.
        Test => "TEST",
        /// `INITIAL_PURCHASE`: new subscription purchased.
        InitialPurchase => "INITIAL_PURCHASE",
        /// `RENEWAL`: existing subscription renewed.
        Renewal => "RENEWAL",
        /// `CANCELLATION`: subscription cancelled or refunded.
        Cancellation => "CANCELLATION",
        /// `UNCANCELLATION`: non-expired cancelled subscription re-enabled.
        Uncancellation => "UNCANCELLATION",
        /// `NON_RENEWING_PURCHASE`: one-off or non-renewing purchase.
        NonRenewingPurchase => "NON_RENEWING_PURCHASE",
        /// `SUBSCRIPTION_PAUSED`: Google Play pause scheduled at period end.
        SubscriptionPaused => "SUBSCRIPTION_PAUSED",
        /// `EXPIRATION`: subscription expired and access should end.
        Expiration => "EXPIRATION",
        /// `BILLING_ISSUE`: charge failed; subscription may enter grace period.
        BillingIssue => "BILLING_ISSUE",
        /// `PRODUCT_CHANGE`: subscriber changed subscription product.
        ProductChange => "PRODUCT_CHANGE",
        /// `SUBSCRIPTION_EXTENDED`: expiration date extended.
        SubscriptionExtended => "SUBSCRIPTION_EXTENDED",
        /// `REFUND_REVERSED`: previously issued refund was reversed.
        RefundReversed => "REFUND_REVERSED",
        /// `INVOICE_ISSUANCE`: invoice issued for a billing transaction.
        InvoiceIssuance => "INVOICE_ISSUANCE",
        /// `TRANSFER`: purchases transferred between App User IDs.
        Transfer => "TRANSFER",
        /// `TEMPORARY_ENTITLEMENT_GRANT`: temporary access during a store outage.
        TemporaryEntitlementGrant => "TEMPORARY_ENTITLEMENT_GRANT",
        /// `VIRTUAL_CURRENCY_TRANSACTION`: virtual currency balance change.
        VirtualCurrencyTransaction => "VIRTUAL_CURRENCY_TRANSACTION",
        /// `EXPERIMENT_ENROLLMENT`: subscriber enrolled in an experiment.
        ExperimentEnrollment => "EXPERIMENT_ENROLLMENT",
        /// `PURCHASE_REDEEMED`: offer or promotional code redeemed.
        PurchaseRedeemed => "PURCHASE_REDEEMED",
        /// `SUBSCRIBER_ALIAS`: legacy subscriber alias event.
        SubscriberAlias => "SUBSCRIBER_ALIAS",
        /// `PRICE_INCREASE_CONSENT_REQUIRED`: subscriber consent needed for a price increase.
        PriceIncreaseConsentRequired => "PRICE_INCREASE_CONSENT_REQUIRED",
        /// `PRICE_INCREASE_CONSENT_APPROVED`: subscriber approved a price increase.
        PriceIncreaseConsentApproved => "PRICE_INCREASE_CONSENT_APPROVED",
    }
}

revenuecat_enum! {
    /// `period_type` of a subscription lifecycle event.
    RevenueCatPeriodTypeEnum {
        /// `TRIAL`: free trial period.
        Trial => "TRIAL",
        /// `INTRO`: introductory pricing period.
        Intro => "INTRO",
        /// `NORMAL`: standard paid period.
        Normal => "NORMAL",
        /// `PROMOTIONAL`: granted promotional period.
        Promotional => "PROMOTIONAL",
        /// `PREPAID`: prepaid plan period.
        Prepaid => "PREPAID",
    }
}

revenuecat_enum! {
    /// `environment` — decided by the store transaction, not by `RevenueCat`.
    RevenueCatEnvironmentEnum {
        /// `SANDBOX`: store sandbox transaction.
        Sandbox => "SANDBOX",
        /// `PRODUCTION`: store production transaction.
        Production => "PRODUCTION",
    }
}

revenuecat_enum! {
    /// `store` the purchase belongs to.
    RevenueCatStoreEnum {
        /// `AMAZON`: Amazon Appstore.
        Amazon => "AMAZON",
        /// `APP_STORE`: Apple App Store.
        AppStore => "APP_STORE",
        /// `MAC_APP_STORE`: Apple Mac App Store.
        MacAppStore => "MAC_APP_STORE",
        /// `PADDLE`: Paddle web billing.
        Paddle => "PADDLE",
        /// `PLAY_STORE`: Google Play Store.
        PlayStore => "PLAY_STORE",
        /// `PROMOTIONAL`: `RevenueCat` promotional grant.
        Promotional => "PROMOTIONAL",
        /// `RC_BILLING`: `RevenueCat` Web Billing.
        RcBilling => "RC_BILLING",
        /// `ROKU`: Roku Channel Store.
        Roku => "ROKU",
        /// `STRIPE`: Stripe web billing.
        Stripe => "STRIPE",
        /// `TEST_STORE`: `RevenueCat` test store.
        TestStore => "TEST_STORE",
    }
}

revenuecat_enum! {
    /// Reason of a `CANCELLATION` or of an `EXPIRATION`.
    ///
    /// One vocabulary for both fields, matching `RevenueCat`'s "Cancellation
    /// and Expiration Reasons" table. `SubscriptionPaused` appears only on
    /// `EXPIRATION`.
    RevenueCatReasonEnum {
        /// `UNSUBSCRIBE`: subscriber turned off auto-renewal.
        Unsubscribe => "UNSUBSCRIBE",
        /// `BILLING_ERROR`: renewal failed due to a billing error.
        BillingError => "BILLING_ERROR",
        /// `DEVELOPER_INITIATED`: cancelled by the developer.
        DeveloperInitiated => "DEVELOPER_INITIATED",
        /// `PRICE_INCREASE`: subscriber did not consent to a price increase.
        PriceIncrease => "PRICE_INCREASE",
        /// `CUSTOMER_SUPPORT`: refunded through customer support.
        CustomerSupport => "CUSTOMER_SUPPORT",
        /// `UNKNOWN`: unknown reason.
        Unknown => "UNKNOWN",
        /// `SUBSCRIPTION_PAUSED`: paused subscription reached end of period.
        SubscriptionPaused => "SUBSCRIPTION_PAUSED",
    }
}
