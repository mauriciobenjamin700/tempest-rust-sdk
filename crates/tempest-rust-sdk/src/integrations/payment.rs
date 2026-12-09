//! The payout contract of `tempest_fastapi_sdk.integrations.payment.base`:
//! what a provider that sends Pix out of the platform implements.
//!
//! The charge side (Pix charges, refunds, cards) arrives with the payment
//! providers.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::core::{BoxError, BoxFuture};
use crate::exceptions::PayoutRejectedException;
use crate::pix::PixKeyType;

/// Where a payout stands right after the provider accepted it:
/// `PayoutStatusEnum`.
///
/// A refusal is not a status: it is [`PayoutError::Rejected`], because the
/// caller has to act on it (give the money back).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PayoutStatusEnum {
    /// `confirmed`: the provider reports the transfer done.
    Confirmed,
    /// `pending`: accepted, not settled yet.
    Pending,
}

impl PayoutStatusEnum {
    /// The member's value.
    #[must_use]
    pub const fn value(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::Pending => "pending",
        }
    }
}

impl fmt::Display for PayoutStatusEnum {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.value())
    }
}

/// A transfer from the platform account to someone's Pix key:
/// `PayoutRequest`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PayoutRequest {
    /// The amount, in cents, above zero.
    pub amount_cents: i64,
    /// The destination key, read from the payee's profile and never from
    /// the request that asked for the payout.
    pub pix_key: String,
    /// The kind of key.
    pub pix_key_type: PixKeyType,
    /// The service's id for this payout; providers use it to make a
    /// retried request idempotent.
    pub correlation_id: String,
    /// Text that travels with the transfer.
    pub comment: Option<String>,
    /// The service's id of whoever is paid: the wallet owner on a
    /// withdrawal.
    pub payee_id: Option<String>,
}

/// What the provider answered when it accepted a payout: `PayoutResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PayoutResult {
    /// Echo of [`PayoutRequest::correlation_id`].
    pub correlation_id: String,
    /// Confirmed or still pending.
    pub status: PayoutStatusEnum,
    /// Which provider handled it.
    pub provider: String,
    /// The provider's own status string, kept so a value the mapping did
    /// not anticipate is still visible.
    pub provider_status: Option<String>,
}

/// Why a payout did not go through.
///
/// The split is the error contract the wallet depends on, Python's
/// "raise `PayoutRejectedException` only on a definitive refusal, let
/// anything else propagate".
#[derive(Debug)]
pub enum PayoutError {
    /// The provider definitively refused: the money did not leave, so the
    /// debit is given back.
    Rejected(PayoutRejectedException),
    /// Anything else (timeout, connection error, unreadable answer): the
    /// outcome is unknown and the debit must be kept.
    Failed(BoxError),
}

impl fmt::Display for PayoutError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rejected(_) => formatter.write_str("payout rejected by the provider"),
            Self::Failed(error) => write!(formatter, "payout failed: {error}"),
        }
    }
}

impl std::error::Error for PayoutError {}

/// The contract a provider that can send Pix out of the platform
/// implements: `PayoutProvider`.
pub trait PayoutProvider: Send + Sync {
    /// Copied into [`PayoutResult::provider`].
    fn provider_name(&self) -> &str;

    /// Send `request.amount_cents` to `request.pix_key`.
    ///
    /// Answer [`PayoutError::Rejected`] **only** when the provider
    /// definitively refused; anything else is [`PayoutError::Failed`].
    fn transfer_to_pix_key<'a>(
        &'a self,
        request: &'a PayoutRequest,
    ) -> BoxFuture<'a, Result<PayoutResult, PayoutError>>;
}
