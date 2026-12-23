//! Pix refunds: idempotent on the reference the service owns.

use serde::Serialize;
use serde_json::{Map, Value};

use super::charge::PixProvider;
use super::error::PaymentError;
use crate::core::BoxFuture;
use crate::locations::str_enum;
use crate::python::strip;

str_enum! {
    /// Where one refund stands: `PixRefundStatusEnum`.
    PixRefundStatusEnum {
        /// `pending`: accepted by the provider and not settled yet.
        Pending => "pending",
        /// `completed`: the money went back to the payer.
        Completed => "completed",
        /// `failed`: refused after it was accepted. The only state
        /// [`PixRefundProvider::get_refunded_cents`] leaves out.
        Failed => "failed",
        /// `unknown`: a state this SDK version does not classify. Counted as
        /// refunded: reading it as money still owed is what lets a retry
        /// refund twice.
        Unknown => "unknown",
    }
}

/// One refund of a Pix charge, in the shape every provider is mapped into:
/// `PixRefund`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, crate::Schema)]
#[non_exhaustive]
pub struct PixRefund {
    /// The provider that owns the charge.
    pub provider: String,
    /// The charge the refund belongs to.
    pub provider_charge_id: String,
    /// The identifier the service sent: the refund's idempotency key.
    pub refund_reference: String,
    /// The refund's identifier at the provider, when it reports one.
    pub provider_refund_id: Option<String>,
    /// How much this refund gives back, in cents.
    pub amount_cents: i64,
    /// How much of the charge was refunded in total, this refund included.
    pub refunded_cents: i64,
    /// The canonical state.
    pub status: PixRefundStatusEnum,
    /// The provider's own string for it.
    pub provider_status: String,
    /// The refund's Pix end-to-end identifier, when reported.
    pub end_to_end_id: Option<String>,
    /// The provider's record of the refund, as decoded.
    #[schema(default)]
    pub raw: Map<String, Value>,
}

impl PixRefund {
    /// A refund of `amount_cents` on a charge, with `refunded_cents` given
    /// back in total. The optional fields start empty and text is stored
    /// without surrounding whitespace.
    #[must_use]
    pub fn new(
        provider: &str,
        provider_charge_id: &str,
        refund_reference: &str,
        amount_cents: i64,
        refunded_cents: i64,
        status: PixRefundStatusEnum,
        provider_status: &str,
    ) -> Self {
        Self {
            provider: strip(provider).to_owned(),
            provider_charge_id: strip(provider_charge_id).to_owned(),
            refund_reference: strip(refund_reference).to_owned(),
            provider_refund_id: None,
            amount_cents,
            refunded_cents,
            status,
            provider_status: strip(provider_status).to_owned(),
            end_to_end_id: None,
            raw: Map::new(),
        }
    }
}

/// A [`PixProvider`] that also gives money back, idempotently:
/// `PixRefundProvider`.
///
/// Implement it and answer `Some(self)` from
/// [`PixProvider::refund_provider`]. Use one reference per refund, unique
/// across the account.
pub trait PixRefundProvider: PixProvider {
    /// Refund a paid charge: `amount_cents`, or whatever is left with
    /// `None`.
    ///
    /// Repeating the call with the same `refund_reference` answers the
    /// refund that already exists, including when the first answer was lost
    /// to a timeout. The same reference with another amount is
    /// [`PaymentError::RefundReferenceConflict`]; asking for more than is
    /// left, a full refund of a charge with nothing left included, is
    /// [`PaymentError::RefundExceedsBalance`].
    fn refund_pix_charge<'a>(
        &'a self,
        charge_id: &'a str,
        amount_cents: Option<i64>,
        refund_reference: &'a str,
    ) -> BoxFuture<'a, Result<PixRefund, PaymentError>>;

    /// The sum, in cents, of every refund the provider lists for the charge
    /// except the [`Failed`](PixRefundStatusEnum::Failed) ones. A refund
    /// still in flight counts.
    fn get_refunded_cents<'a>(
        &'a self,
        charge_id: &'a str,
    ) -> BoxFuture<'a, Result<i64, PaymentError>>;
}

/// What a refund checks before the provider hears of it: a positive amount
/// and a reference, answered without surrounding whitespace.
///
/// The reference is what makes a repetition find the refund that exists, so
/// it is compared as it is stored, and a blank one identifies nothing.
#[cfg(any(feature = "openpix", feature = "mercado-pago", feature = "testing"))]
pub(crate) fn check_refund(
    amount_cents: Option<i64>,
    refund_reference: &str,
) -> Result<&str, PaymentError> {
    if let Some(amount) = amount_cents.filter(|amount| *amount <= 0) {
        return Err(PaymentError::Invalid(format!(
            "amount_cents must be positive: {amount}"
        )));
    }
    match strip(refund_reference) {
        "" => Err(PaymentError::Invalid(
            "refund_reference must not be blank".to_owned(),
        )),
        reference => Ok(reference),
    }
}
