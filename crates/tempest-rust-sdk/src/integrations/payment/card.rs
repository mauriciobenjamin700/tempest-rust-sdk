//! Card charges: authorize, capture, cancel and refund a tokenized card.

use std::fmt;

use serde::Serialize;
use serde_json::{Map, Value, json};

use super::charge::{PaymentStatusEnum, PixPayer};
use super::error::PaymentError;
use crate::core::BoxFuture;
use crate::python::strip;
use crate::schemas::ValidateError;
use crate::schemas::input::Schema;

/// What a service asks for when it charges a card: `CardChargeRequest`.
///
/// The card never reaches the service: it is tokenized in the browser or app
/// with the provider's public key, and what arrives here is the token, which
/// `Debug` hides.
#[derive(Clone, PartialEq, Eq, Serialize, crate::Schema)]
#[non_exhaustive]
pub struct CardChargeRequest {
    /// The price in cents, above zero. With installments it is still the
    /// price: the provider adds the interest and reports what the payer owes
    /// in [`CardCharge::payer_total_cents`].
    #[schema(gt = 0)]
    pub amount_cents: i64,
    /// The identifier the service owns.
    #[schema(min_length = 1)]
    pub reference: String,
    /// The single-use token the client-side tokenizer produced.
    #[schema(min_length = 1)]
    pub card_token: String,
    /// The card brand as the provider names it (`visa`, `master`).
    #[schema(min_length = 1)]
    pub payment_method_id: String,
    /// How many installments the payer chose, at least `1`, the default.
    #[schema(default = 1_u32, ge = 1)]
    pub installments: u32,
    /// `true`, the default, charges at once. `false` only authorizes.
    #[schema(default = true)]
    pub capture: bool,
    /// Free text, where the provider supports it.
    pub description: Option<String>,
    /// Who is paying.
    pub payer: Option<PixPayer>,
}

impl CardChargeRequest {
    /// Charge `amount_cents` at once, in a single installment.
    ///
    /// # Errors
    ///
    /// [`ValidateError`] when `amount_cents` is not positive or a text is
    /// blank, with Pydantic's error items.
    pub fn new(
        amount_cents: i64,
        reference: &str,
        card_token: &str,
        payment_method_id: &str,
    ) -> Result<Self, ValidateError> {
        Self::model_validate(&json!({
            "amount_cents": amount_cents,
            "reference": reference,
            "card_token": card_token,
            "payment_method_id": payment_method_id,
        }))
    }
}

impl fmt::Debug for CardChargeRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CardChargeRequest")
            .field("amount_cents", &self.amount_cents)
            .field("reference", &self.reference)
            .field("card_token", &"***")
            .field("payment_method_id", &self.payment_method_id)
            .field("installments", &self.installments)
            .field("capture", &self.capture)
            .field("description", &self.description)
            .field("payer", &self.payer)
            .finish()
    }
}

/// A card charge, in the shape every provider is mapped into: `CardCharge`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, crate::Schema)]
#[non_exhaustive]
pub struct CardCharge {
    /// The provider that owns the charge.
    pub provider: String,
    /// The charge's identifier at the provider.
    pub provider_charge_id: String,
    /// The identifier the service sent.
    pub reference: String,
    /// The amount charged, in cents.
    pub amount_cents: i64,
    /// How much of it went back to the payer. A partial refund leaves
    /// [`status`](Self::status) at [`PaymentStatusEnum::Paid`].
    #[schema(default)]
    pub refunded_cents: i64,
    /// ISO 4217 code, `BRL` by default.
    #[schema(default = "BRL")]
    pub currency: String,
    /// The canonical state. A declined card is
    /// [`PaymentStatusEnum::Failed`], answered and not an error.
    pub status: PaymentStatusEnum,
    /// The provider's own status string.
    pub provider_status: String,
    /// The provider's reason (`rejected_by_issuer`, `accredited`).
    pub status_detail: Option<String>,
    /// The card brand.
    pub payment_method_id: Option<String>,
    /// How many installments were charged.
    pub installments: Option<u32>,
    /// Each installment in cents, interest included.
    pub installment_amount_cents: Option<i64>,
    /// What the payer owes in cents, interest included. Not proof of
    /// payment: read [`status`](Self::status) for that.
    pub payer_total_cents: Option<i64>,
    /// The provider's payload as decoded.
    #[schema(default)]
    pub raw: Map<String, Value>,
}

impl CardCharge {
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
            refunded_cents: 0,
            currency: "BRL".to_owned(),
            status,
            provider_status: strip(provider_status).to_owned(),
            status_detail: None,
            payment_method_id: None,
            installments: None,
            installment_amount_cents: None,
            payer_total_cents: None,
            raw: Map::new(),
        }
    }
}

/// The contract a card integration implements: `CardProvider`.
///
/// A decline is a **result**: a [`CardCharge`] with
/// [`PaymentStatusEnum::Failed`] and the reason in
/// [`CardCharge::status_detail`]. An error is the call itself failing, where
/// whether a charge exists is the open question.
pub trait CardProvider: Send + Sync {
    /// Copied into [`CardCharge::provider`].
    fn provider_name(&self) -> &str;

    /// Charge, or only authorize, a tokenized card.
    fn create_card_charge<'a>(
        &'a self,
        request: &'a CardChargeRequest,
    ) -> BoxFuture<'a, Result<CardCharge, PaymentError>>;

    /// Read a charge back by its [`CardCharge::provider_charge_id`].
    fn get_card_charge<'a>(
        &'a self,
        charge_id: &'a str,
    ) -> BoxFuture<'a, Result<CardCharge, PaymentError>>;

    /// Settle an authorized charge.
    fn capture_card_charge<'a>(
        &'a self,
        charge_id: &'a str,
    ) -> BoxFuture<'a, Result<CardCharge, PaymentError>>;

    /// Release an authorization that was not captured.
    fn cancel_card_charge<'a>(
        &'a self,
        charge_id: &'a str,
    ) -> BoxFuture<'a, Result<CardCharge, PaymentError>>;

    /// Give money back: `amount_cents`, or whatever is left with `None`.
    /// Answers the charge with [`CardCharge::refunded_cents`] updated.
    fn refund_card_charge<'a>(
        &'a self,
        charge_id: &'a str,
        amount_cents: Option<i64>,
    ) -> BoxFuture<'a, Result<CardCharge, PaymentError>>;
}
