//! Confirm a Pix payment against the provider before releasing anything.
//!
//! A webhook delivery is a notice, not an authorization. What authorizes
//! releasing an order is the provider answering, now, that the charge the
//! service stored is paid, for that order, in that amount.

use serde::Serialize;

use super::charge::{PaymentStatusEnum, PixCharge, PixProvider};
use super::error::PaymentError;
use crate::locations::str_enum;
use crate::python::strip;

str_enum! {
    /// Why a re-read charge does or does not authorize releasing an order:
    /// `PixConfirmationOutcomeEnum`.
    ///
    /// The checks run in the order reference, status, amount, and the first
    /// that fails names the outcome.
    PixConfirmationOutcomeEnum {
        /// `paid`: the charge is the order's, is paid and carries its
        /// amount. The only outcome that authorizes release.
        Paid => "paid",
        /// `reference_mismatch`: the stored charge id points at another
        /// order's charge.
        ReferenceMismatch => "reference_mismatch",
        /// `not_paid`: the provider does not report the charge as paid.
        NotPaid => "not_paid",
        /// `amount_mismatch`: paid, but not what the order costs.
        AmountMismatch => "amount_mismatch",
    }
}

/// The result of re-reading a charge against what the order expects:
/// `PixPaymentConfirmation`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PixPaymentConfirmation {
    /// Which check decided the result.
    pub outcome: PixConfirmationOutcomeEnum,
    /// The charge as the provider reported it on this read.
    pub charge: PixCharge,
    /// The order reference the charge had to carry.
    pub expected_reference: String,
    /// The amount, in cents, the charge had to carry.
    pub expected_amount_cents: i64,
}

impl PixPaymentConfirmation {
    /// Whether the confirmation authorizes releasing the order.
    #[must_use]
    pub fn paid(&self) -> bool {
        self.outcome == PixConfirmationOutcomeEnum::Paid
    }
}

/// Re-read a charge and check that it pays this order, in full.
///
/// Pass the charge id **the service stored** when it opened the charge, not
/// the one a delivery names. Nothing is written: release the order under
/// `wallet::claim_once` when [`PixPaymentConfirmation::paid`] is true, so the
/// same charge confirmed twice releases once.
///
/// # Errors
///
/// Whatever [`PixProvider::get_pix_charge`] answers. An unanswered question
/// is not a "no".
pub async fn confirm_pix_payment(
    provider: &dyn PixProvider,
    charge_id: &str,
    reference: &str,
    amount_cents: i64,
) -> Result<PixPaymentConfirmation, PaymentError> {
    let charge: PixCharge = provider.get_pix_charge(charge_id).await?;
    let outcome: PixConfirmationOutcomeEnum = if charge.reference != reference {
        PixConfirmationOutcomeEnum::ReferenceMismatch
    } else if charge.status != PaymentStatusEnum::Paid {
        PixConfirmationOutcomeEnum::NotPaid
    } else if charge.amount_cents != amount_cents {
        PixConfirmationOutcomeEnum::AmountMismatch
    } else {
        PixConfirmationOutcomeEnum::Paid
    };
    Ok(PixPaymentConfirmation {
        outcome,
        charge,
        expected_reference: strip(reference).to_owned(),
        expected_amount_cents: amount_cents,
    })
}
