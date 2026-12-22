//! Pix charges: the states, the shapes and the provider trait.

use chrono::{DateTime, TimeDelta, Utc};
use serde::Serialize;
use serde_json::{Map, Value, json};

use super::error::PaymentError;
use super::refund::PixRefundProvider;
use crate::core::BoxFuture;
use crate::locations::str_enum;
use crate::python::strip;
use crate::schemas::input::{Schema, serialize_time_delta};
use crate::schemas::{ValidateError, utc_datetime};

str_enum! {
    /// The state of a charge, in the vocabulary the SDK guarantees:
    /// `PaymentStatusEnum`.
    ///
    /// The provider's own string travels alongside, in
    /// [`PixCharge::provider_status`].
    PaymentStatusEnum {
        /// `pending`: created and waiting for the payer.
        Pending => "pending",
        /// `authorized`: approved by the card issuer and held. The money has
        /// not moved: capture settles it, cancelling releases the hold.
        Authorized => "authorized",
        /// `paid`: settled, the money is with the receiver.
        Paid => "paid",
        /// `expired`: the window closed before payment.
        Expired => "expired",
        /// `cancelled`: withdrawn by the merchant or the provider.
        Cancelled => "cancelled",
        /// `refunded`: paid and then returned to the payer.
        Refunded => "refunded",
        /// `charged_back`: reversed by the payer's institution after
        /// settlement. Not a refund, and not initiated by the merchant.
        ChargedBack => "charged_back",
        /// `in_analysis`: held by the provider for review.
        InAnalysis => "in_analysis",
        /// `failed`: refused.
        Failed => "failed",
        /// `unknown`: a state this SDK version does not classify. Never
        /// treat it as pending or paid.
        Unknown => "unknown",
    }
}

str_enum! {
    /// What a webhook delivery means, once the provider's vocabulary is
    /// dropped: `PixEventTypeEnum`.
    PixEventTypeEnum {
        /// `charge_created`: a charge came into existence.
        ChargeCreated => "charge_created",
        /// `charge_paid`: a charge settled.
        ChargePaid => "charge_paid",
        /// `charge_expired`: a charge reached its deadline unpaid.
        ChargeExpired => "charge_expired",
        /// `charge_cancelled`: a charge was withdrawn.
        ChargeCancelled => "charge_cancelled",
        /// `charge_refunded`: money went back to the payer.
        ChargeRefunded => "charge_refunded",
        /// `unknown`: a delivery this SDK version does not classify; its
        /// name stays in [`PixPaymentEvent::provider_event_name`].
        Unknown => "unknown",
    }
}

/// Who is paying, to the extent a provider accepts being told: `PixPayer`.
///
/// A Pix charge is valid without any of these.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, crate::Schema)]
pub struct PixPayer {
    /// The payer's full name.
    pub name: Option<String>,
    /// CPF or CNPJ, digits or formatted.
    pub tax_id: Option<String>,
    /// The payer's e-mail.
    pub email: Option<String>,
    /// The payer's phone number.
    pub phone: Option<String>,
}

/// What a service asks for when it wants to charge over Pix:
/// `PixChargeRequest`.
///
/// Built by [`new`](Self::new), which refuses what Python refuses; the
/// optional fields are set on the value.
///
/// ```
/// use tempest_rust_sdk::integrations::payment::PixChargeRequest;
///
/// let mut request = PixChargeRequest::new(1_990, "order-1042").unwrap();
/// request.description = Some("Pedido 1042".to_owned());
/// assert!(PixChargeRequest::new(0, "order-1042").is_err());
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, crate::Schema)]
#[non_exhaustive]
pub struct PixChargeRequest {
    /// The amount in cents, above zero. The adapter converts it to the unit
    /// its provider states.
    #[schema(gt = 0)]
    pub amount_cents: i64,
    /// The identifier **the service** owns, and the create's idempotency
    /// key: repeating a create with the same reference answers the charge
    /// that already exists.
    #[schema(min_length = 1)]
    pub reference: String,
    /// Free text shown to the payer where the provider supports it.
    pub description: Option<String>,
    /// How long the charge stays payable. `None` keeps the provider's
    /// default.
    #[serde(serialize_with = "serialize_time_delta")]
    pub expires_in: Option<TimeDelta>,
    /// Who is paying, when known.
    pub payer: Option<PixPayer>,
}

impl PixChargeRequest {
    /// A charge of `amount_cents` for the service's own `reference`, which
    /// is stored without surrounding whitespace.
    ///
    /// # Errors
    ///
    /// [`ValidateError`] when `amount_cents` is not positive or `reference`
    /// is blank, with Pydantic's error items.
    pub fn new(amount_cents: i64, reference: &str) -> Result<Self, ValidateError> {
        Self::model_validate(&json!({"amount_cents": amount_cents, "reference": reference}))
    }
}

/// A Pix charge, in the shape every provider is mapped into: `PixCharge`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, crate::Schema)]
#[non_exhaustive]
pub struct PixCharge {
    /// The provider that owns the charge ([`PixProvider::provider_name`]).
    /// Store it next to the charge id: reads are routed by it.
    pub provider: String,
    /// The charge's identifier at the provider.
    pub provider_charge_id: String,
    /// The identifier the service sent.
    pub reference: String,
    /// The amount in cents.
    pub amount_cents: i64,
    /// ISO 4217 code, `BRL` by default.
    #[schema(default = "BRL")]
    pub currency: String,
    /// The canonical state.
    pub status: PaymentStatusEnum,
    /// The provider's own string, verbatim, for logs and support.
    pub provider_status: String,
    /// The EMV copy-and-paste string.
    pub br_code: Option<String>,
    /// The QR code as a Base64 image, for providers that return it inline.
    pub qr_code_base64: Option<String>,
    /// The QR code as a URL, for providers that return a link instead.
    pub qr_code_image_url: Option<String>,
    /// The Pix end-to-end identifier, when the provider reports it. Never a
    /// provider's internal transaction id.
    pub end_to_end_id: Option<String>,
    /// When the charge stops being payable.
    #[serde(with = "utc_datetime::option")]
    pub expires_at: Option<DateTime<Utc>>,
    /// When settlement happened.
    #[serde(with = "utc_datetime::option")]
    pub paid_at: Option<DateTime<Utc>>,
    /// The provider's payload as decoded, keys spelled as on the wire.
    #[schema(default)]
    pub raw: Map<String, Value>,
}

impl PixCharge {
    /// A charge with only what every provider reports; the rest starts at
    /// its default and is set on the value. Text is stored without
    /// surrounding whitespace.
    #[must_use]
    pub fn new(
        provider: &str,
        provider_charge_id: &str,
        reference: &str,
        amount_cents: i64,
        status: PaymentStatusEnum,
        provider_status: &str,
    ) -> Self {
        Self {
            provider: strip(provider).to_owned(),
            provider_charge_id: strip(provider_charge_id).to_owned(),
            reference: strip(reference).to_owned(),
            amount_cents,
            currency: "BRL".to_owned(),
            status,
            provider_status: strip(provider_status).to_owned(),
            br_code: None,
            qr_code_base64: None,
            qr_code_image_url: None,
            end_to_end_id: None,
            expires_at: None,
            paid_at: None,
            raw: Map::new(),
        }
    }
}

/// A webhook delivery, after the provider's verifier accepted it:
/// `PixPaymentEvent`.
///
/// A notice, not an authorization: re-read the charge with
/// [`confirm_pix_payment`](super::confirm_pix_payment) before releasing an
/// order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PixPaymentEvent {
    /// The provider that delivered the event.
    pub provider: String,
    /// The canonical meaning (`type` on the wire).
    #[serde(rename = "type")]
    pub event_type: PixEventTypeEnum,
    /// The provider's own event name, kept even when it is not classified.
    pub provider_event_name: String,
    /// The charge the event is about, when the payload carried enough to
    /// build one.
    pub charge: Option<PixCharge>,
    /// The decoded delivery body.
    pub raw: Map<String, Value>,
}

/// The contract every Pix integration implements: `PixProvider`.
///
/// Object safe, so a service holds an `Arc<dyn PixProvider>`. Reading a
/// delivery is in [`PixWebhookProvider`], whose event type is the
/// provider's own.
pub trait PixProvider: Send + Sync {
    /// The provider's identifier, copied into [`PixCharge::provider`].
    fn provider_name(&self) -> &str;

    /// Create a charge, or answer the one that already exists for
    /// [`PixChargeRequest::reference`].
    fn create_pix_charge<'a>(
        &'a self,
        request: &'a PixChargeRequest,
    ) -> BoxFuture<'a, Result<PixCharge, PaymentError>>;

    /// Read a charge back by its [`PixCharge::provider_charge_id`].
    fn get_pix_charge<'a>(
        &'a self,
        charge_id: &'a str,
    ) -> BoxFuture<'a, Result<PixCharge, PaymentError>>;

    /// Withdraw a charge that has not been paid.
    ///
    /// A field the provider does not report on this call comes back empty
    /// rather than being fetched again behind the caller's back.
    fn cancel_pix_charge<'a>(
        &'a self,
        charge_id: &'a str,
    ) -> BoxFuture<'a, Result<PixCharge, PaymentError>>;

    /// This provider as one that gives money back: `Some(self)` when it
    /// implements [`PixRefundProvider`], `None` when it cannot refund.
    ///
    /// Without a default on purpose: Python finds out by looking the methods
    /// up at the refund, here the adapter has to answer.
    fn refund_provider(&self) -> Option<&dyn PixRefundProvider>;
}

/// A [`PixProvider`] that reads its own verified deliveries: Python's
/// `PixProvider.parse_webhook`.
///
/// Python types the event as `object` and raises `TypeError` on the wrong
/// one. Here the event is an associated type, so an unverified body, or
/// another provider's delivery, does not compile.
pub trait PixWebhookProvider: PixProvider {
    /// What the provider's verifier produces.
    type Event;

    /// Turn a verified delivery into a canonical event.
    ///
    /// # Errors
    ///
    /// [`PaymentError::Invalid`] when the delivery cannot be read safely,
    /// such as an amount that is not a whole number of cents.
    fn parse_webhook(&self, event: &Self::Event) -> Result<PixPaymentEvent, PaymentError>;
}
