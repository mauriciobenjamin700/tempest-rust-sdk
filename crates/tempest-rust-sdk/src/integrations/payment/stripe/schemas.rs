//! The Stripe objects a payments integration touches, thin on purpose.
//!
//! Each type names the fields that carry decisions; every other field Stripe
//! sends stays in `extra`. A text or a map Stripe sends as `null` reads as
//! empty, which Python refuses.

use std::fmt;

use indexmap::IndexMap;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

use crate::python::strip;

/// The names of `map`'s keys, for a `Debug` that shows no value.
struct Keys<'a>(&'a Map<String, Value>);

impl fmt::Debug for Keys<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_set().entries(self.0.keys()).finish()
    }
}

/// How a field is read from Stripe's JSON and shown in `Debug`.
trait Field: Sized {
    /// Read the field, `null` included.
    fn read<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error>;

    /// Show the field without revealing nested values.
    fn show(&self, name: &str, formatter: &mut fmt::DebugStruct<'_, '_>);
}

impl Field for String {
    fn read<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Option::<Self>::read(deserializer)?.unwrap_or_default())
    }

    fn show(&self, name: &str, formatter: &mut fmt::DebugStruct<'_, '_>) {
        formatter.field(name, self);
    }
}

impl Field for Option<String> {
    fn read<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text: Self = Self::deserialize(deserializer)?;
        Ok(text.map(|text| strip(&text).to_owned()))
    }

    fn show(&self, name: &str, formatter: &mut fmt::DebugStruct<'_, '_>) {
        if name == "client_secret" {
            formatter.field(name, &self.as_ref().map(|_| "***"));
        } else {
            formatter.field(name, self);
        }
    }
}

impl Field for Map<String, Value> {
    fn read<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Option::<Self>::deserialize(deserializer)?.unwrap_or_default())
    }

    fn show(&self, name: &str, formatter: &mut fmt::DebugStruct<'_, '_>) {
        formatter.field(name, &Keys(self));
    }
}

impl Field for Option<Map<String, Value>> {
    fn read<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::deserialize(deserializer)
    }

    fn show(&self, name: &str, formatter: &mut fmt::DebugStruct<'_, '_>) {
        formatter.field(name, &self.as_ref().map(Keys));
    }
}

impl Field for IndexMap<String, String> {
    fn read<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let entries: Self = Option::<Self>::deserialize(deserializer)?.unwrap_or_default();
        Ok(entries
            .into_iter()
            .map(|(key, value)| (strip(&key).to_owned(), strip(&value).to_owned()))
            .collect())
    }

    fn show(&self, name: &str, formatter: &mut fmt::DebugStruct<'_, '_>) {
        formatter.field(name, self);
    }
}

impl Field for StripeExpandable {
    fn read<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Option::<Self>::read(deserializer)?.unwrap_or_default())
    }

    fn show(&self, name: &str, formatter: &mut fmt::DebugStruct<'_, '_>) {
        formatter.field(name, self);
    }
}

impl Field for Option<StripeExpandable> {
    fn read<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value: Self = Self::deserialize(deserializer)?;
        Ok(value.map(|value| match value {
            StripeExpandable::Id(id) => StripeExpandable::Id(strip(&id).to_owned()),
            object @ StripeExpandable::Object(_) => object,
        }))
    }

    fn show(&self, name: &str, formatter: &mut fmt::DebugStruct<'_, '_>) {
        formatter.field(name, self);
    }
}

macro_rules! plain_field {
    ($($type:ty),+) => {
        $(impl Field for $type {
            fn read<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                Self::deserialize(deserializer)
            }

            fn show(&self, name: &str, formatter: &mut fmt::DebugStruct<'_, '_>) {
                formatter.field(name, self);
            }
        })+
    };
}

plain_field!(bool, i64, Option<i64>);

fn read<'de, D: Deserializer<'de>, T: Field>(deserializer: D) -> Result<T, D::Error> {
    T::read(deserializer)
}

/// A field Stripe sends as an id, or as the whole object when the request
/// asked for it with `expand`.
///
/// Python types these as `str`, so the `expand` its own recipe teaches fails
/// to validate.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum StripeExpandable {
    /// The object's id.
    Id(String),
    /// The object itself.
    Object(Map<String, Value>),
}

impl StripeExpandable {
    /// The object's id, in either form; empty when the object has none.
    #[must_use]
    pub fn id(&self) -> &str {
        match self {
            Self::Id(id) => id,
            Self::Object(object) => object.get("id").and_then(Value::as_str).unwrap_or_default(),
        }
    }

    /// The expanded object read as `T`; `None` while it is only an id.
    ///
    /// # Errors
    ///
    /// [`serde_json::Error`] when the object is not shaped as `T`.
    #[must_use]
    pub fn expanded<T: StripeModel>(&self) -> Option<Result<T, serde_json::Error>> {
        match self {
            Self::Id(_) => None,
            Self::Object(object) => Some(serde_json::from_value(Value::Object(object.clone()))),
        }
    }
}

impl Default for StripeExpandable {
    fn default() -> Self {
        Self::Id(String::new())
    }
}

impl fmt::Debug for StripeExpandable {
    /// The id only: an expanded object can carry a client secret.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let form: &str = match self {
            Self::Id(_) => "Id",
            Self::Object(_) => "Object",
        };
        formatter.debug_tuple(form).field(&self.id()).finish()
    }
}

/// A Stripe object a [`StripeResource`](super::StripeResource) can return.
pub trait StripeModel: DeserializeOwned {
    /// The object's id: the cursor pagination continues from.
    fn id(&self) -> &str;
}

macro_rules! stripe_object {
    (
        $(#[$meta:meta])*
        $name:ident { $($(#[$field_meta:meta])* $field:ident: $type:ty $(= $default:expr)?),* $(,)? }
    ) => {
        $(#[$meta])*
        #[derive(Clone, PartialEq, Serialize, Deserialize)]
        #[serde(default)]
        pub struct $name {
            /// The object id.
            #[serde(deserialize_with = "read")]
            pub id: String,
            /// Stripe's type discriminator (`"customer"`).
            #[serde(deserialize_with = "read")]
            pub object: String,
            /// Whether the object belongs to live mode.
            pub livemode: bool,
            /// The key/value map Stripe stores verbatim.
            #[serde(deserialize_with = "read")]
            pub metadata: IndexMap<String, String>,
            $(
                $(#[$field_meta])*
                #[serde(deserialize_with = "read")]
                pub $field: $type,
            )*
            /// Every field Stripe sent that is not named here.
            #[serde(flatten)]
            pub extra: Map<String, Value>,
        }

        impl Default for $name {
            fn default() -> Self {
                Self {
                    id: String::new(),
                    object: String::new(),
                    livemode: false,
                    metadata: IndexMap::new(),
                    $($field: stripe_object!(@default $($default)?),)*
                    extra: Map::new(),
                }
            }
        }

        impl fmt::Debug for $name {
            /// Client secrets redacted; maps and extra fields by key only.
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                let mut shown: fmt::DebugStruct<'_, '_> = formatter.debug_struct(stringify!($name));
                self.id.show("id", &mut shown);
                self.object.show("object", &mut shown);
                self.livemode.show("livemode", &mut shown);
                self.metadata.show("metadata", &mut shown);
                $(self.$field.show(stringify!($field), &mut shown);)*
                self.extra.show("extra", &mut shown);
                shown.finish()
            }
        }

        impl StripeModel for $name {
            fn id(&self) -> &str {
                &self.id
            }
        }
    };
    (@default $default:expr) => { $default };
    (@default) => { Default::default() };
}

stripe_object! {
    /// What every Stripe object has: the type to read a resource this module
    /// does not name.
    StripeObject {}
}

stripe_object! {
    /// A customer.
    StripeCustomer {
        /// Billing email.
        email: Option<String>,
        /// Full name.
        name: Option<String>,
        /// Phone number.
        phone: Option<String>,
        /// Free-form internal description.
        description: Option<String>,
        /// Default currency for invoices.
        currency: Option<String>,
        /// Creation time, epoch seconds.
        created: Option<i64>,
    }
}

stripe_object! {
    /// A payment intent: the object a card charge actually is.
    StripePaymentIntent {
        /// Amount in the currency's smallest unit; read it with
        /// [`from_minor_units`](super::from_minor_units).
        amount: i64,
        /// How much was captured so far.
        amount_received: i64,
        /// Lower-case ISO 4217 code.
        currency: String,
        /// `requires_payment_method`, `requires_action`, `processing`,
        /// `succeeded`, `canceled`.
        status: String,
        /// What the frontend confirms with. **A credential**: answer it to
        /// its own customer and nowhere else. `Debug` hides it.
        client_secret: Option<String>,
        /// The customer.
        customer: Option<StripeExpandable>,
        /// The payment method.
        payment_method: Option<StripeExpandable>,
        /// The charge, once there is one.
        latest_charge: Option<StripeExpandable>,
        /// Creation time, epoch seconds.
        created: Option<i64>,
    }
}

stripe_object! {
    /// A refund.
    StripeRefund {
        /// Refunded amount in the smallest unit.
        amount: i64,
        /// Lower-case ISO 4217 code.
        currency: String,
        /// `pending`, `succeeded`, `failed`, `canceled`; empty when Stripe
        /// sends `null`.
        status: String,
        /// `duplicate`, `fraudulent` or `requested_by_customer`.
        reason: Option<String>,
        /// The payment being refunded.
        payment_intent: Option<StripeExpandable>,
        /// The charge being refunded.
        charge: Option<StripeExpandable>,
        /// Creation time, epoch seconds.
        created: Option<i64>,
    }
}

stripe_object! {
    /// A product: what is being sold, whatever it costs.
    StripeProduct {
        /// Display name.
        name: String,
        /// Product description.
        description: Option<String>,
        /// Whether it can be used in new purchases.
        active: bool = true,
        /// The default price, when one is set.
        default_price: Option<StripeExpandable>,
        /// Creation time, epoch seconds.
        created: Option<i64>,
    }
}

stripe_object! {
    /// A price: how much a product costs, and how often.
    StripePrice {
        /// The product.
        product: StripeExpandable,
        /// Whether the price can be used.
        active: bool = true,
        /// Lower-case ISO 4217 code.
        currency: String,
        /// Amount in the smallest unit; `None` for a tiered price.
        unit_amount: Option<i64>,
        /// `{"interval": "month", ...}` for a subscription price.
        recurring: Option<Map<String, Value>>,
        /// Internal label.
        nickname: Option<String>,
        /// Creation time, epoch seconds.
        created: Option<i64>,
    }
}

stripe_object! {
    /// A subscription.
    StripeSubscription {
        /// The customer.
        customer: StripeExpandable,
        /// `trialing`, `active`, `past_due`, `canceled`, `incomplete`,
        /// `incomplete_expired`, `unpaid`, `paused`.
        status: String,
        /// Lower-case ISO 4217 code.
        currency: String,
        /// Whether it stops at the end of the period instead of renewing.
        cancel_at_period_end: bool,
        /// When it was canceled, epoch seconds.
        canceled_at: Option<i64>,
        /// The latest invoice, when there is one.
        latest_invoice: Option<StripeExpandable>,
        /// Creation time, epoch seconds.
        created: Option<i64>,
        /// The subscription items list, as Stripe returns it.
        items: Option<Map<String, Value>>,
    }
}

stripe_object! {
    /// An invoice.
    StripeInvoice {
        /// The customer.
        customer: Option<StripeExpandable>,
        /// The subscription, for a recurring invoice.
        subscription: Option<StripeExpandable>,
        /// `draft`, `open`, `paid`, `uncollectible`, `void`.
        status: String,
        /// Lower-case ISO 4217 code.
        currency: String,
        /// Amount still owed, smallest unit.
        amount_due: i64,
        /// Amount already paid, smallest unit.
        amount_paid: i64,
        /// Invoice total, smallest unit.
        total: i64,
        /// Stripe-hosted payment page.
        hosted_invoice_url: Option<String>,
        /// Creation time, epoch seconds.
        created: Option<i64>,
    }
}

stripe_object! {
    /// A Checkout session: the hosted payment page.
    StripeCheckoutSession {
        /// Where to send the customer; `None` once completed or expired.
        url: Option<String>,
        /// `open`, `complete`, `expired`.
        status: String,
        /// `paid`, `unpaid`, `no_payment_required`.
        payment_status: String,
        /// `payment`, `setup` or `subscription`.
        mode: String,
        /// Total in the smallest unit.
        amount_total: Option<i64>,
        /// Lower-case ISO 4217 code.
        currency: Option<String>,
        /// The customer, when one is attached.
        customer: Option<StripeExpandable>,
        /// The payment intent, in `payment` mode.
        payment_intent: Option<StripeExpandable>,
        /// The subscription, in `subscription` mode.
        subscription: Option<StripeExpandable>,
        /// When the session stops accepting payment, epoch seconds.
        expires_at: Option<i64>,
    }
}

stripe_object! {
    /// An event as read back from `/v1/events`. A webhook delivery is a
    /// [`StripeWebhookEvent`](super::StripeWebhookEvent).
    StripeEventObject {
        /// The event type (`type` on the wire).
        #[serde(rename = "type")]
        event_type: String,
        /// The API version the payload is rendered in, not necessarily the
        /// pinned one.
        api_version: Option<String>,
        /// Creation time, epoch seconds.
        created: Option<i64>,
        /// `{"object": {...}}`, the resource the event is about.
        data: Map<String, Value>,
    }
}

/// What a delete answers: the id and a tombstone flag.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StripeDeleted {
    /// The deleted object's id.
    #[serde(deserialize_with = "read")]
    pub id: String,
    /// Stripe's type discriminator.
    #[serde(deserialize_with = "read")]
    pub object: String,
    /// `true` on a successful delete.
    pub deleted: bool,
    /// Every other field.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl fmt::Debug for StripeDeleted {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StripeDeleted")
            .field("id", &self.id)
            .field("object", &self.object)
            .field("deleted", &self.deleted)
            .field("extra", &Keys(&self.extra))
            .finish()
    }
}

/// One page of a Stripe list. Stripe paginates by cursor:
/// [`StripeResource::auto_paginate`](super::StripeResource::auto_paginate)
/// does the walk.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, bound(deserialize = "T: Deserialize<'de>"))]
pub struct StripeList<T> {
    /// Always `"list"`.
    #[serde(deserialize_with = "read")]
    pub object: String,
    /// The page's items, newest first.
    pub data: Vec<T>,
    /// Whether another page exists after this one.
    pub has_more: bool,
    /// The endpoint this page came from.
    #[serde(deserialize_with = "read")]
    pub url: String,
    /// Every other field.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl<T> Default for StripeList<T> {
    fn default() -> Self {
        Self {
            object: "list".to_owned(),
            data: Vec::new(),
            has_more: false,
            url: String::new(),
            extra: Map::new(),
        }
    }
}

impl<T: fmt::Debug> fmt::Debug for StripeList<T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StripeList")
            .field("object", &self.object)
            .field("data", &self.data)
            .field("has_more", &self.has_more)
            .field("url", &self.url)
            .field("extra", &Keys(&self.extra))
            .finish()
    }
}
