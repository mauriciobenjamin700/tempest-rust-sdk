//! Response shapes of the wallet module: the port of
//! `tempest_fastapi_sdk.wallet.schemas`.

use std::fmt;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::integrations::payment::PayoutResult;
use crate::pix::PixKeyType;
use crate::schemas::utc_datetime;

/// Ledger kinds the wallet service writes on its own:
/// `WalletEntryKindEnum`.
///
/// Credits for a sale, a tip or a commission are the application's
/// vocabulary and go in as plain strings; these are the movements the
/// service itself creates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum WalletEntryKindEnum {
    /// `WITHDRAW`: debit for a payout.
    Withdraw,
    /// `WITHDRAW_REFUND`: the payout was refused, the debit came back.
    WithdrawRefund,
    /// `REVERSAL`: a previous credit was taken back.
    Reversal,
    /// `OPENING_BALANCE`: first line of a wallet that already had money
    /// before the ledger existed.
    OpeningBalance,
}

impl WalletEntryKindEnum {
    /// The member's value.
    #[must_use]
    pub const fn value(self) -> &'static str {
        match self {
            Self::Withdraw => "WITHDRAW",
            Self::WithdrawRefund => "WITHDRAW_REFUND",
            Self::Reversal => "REVERSAL",
            Self::OpeningBalance => "OPENING_BALANCE",
        }
    }
}

impl fmt::Display for WalletEntryKindEnum {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.value())
    }
}

/// One ledger line, as a statement shows it: `WalletEntrySchema`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalletEntrySchema {
    /// The line id.
    pub id: Uuid,
    /// The wallet owner.
    pub user_id: Uuid,
    /// What the movement is.
    pub kind: String,
    /// Signed amount in cents.
    pub amount_cents: i64,
    /// Balance right after the movement.
    pub balance_after_cents: i64,
    /// When the credit becomes withdrawable.
    #[serde(with = "utc_datetime")]
    pub available_at: DateTime<Utc>,
    /// Statement text.
    pub description: String,
    /// What the movement refers to.
    pub reference_type: Option<String>,
    /// Id of that reference.
    pub reference_id: Option<String>,
    /// When the movement happened.
    #[serde(with = "utc_datetime")]
    pub created_at: DateTime<Utc>,
}

/// How much of a wallet is withdrawable now: `WalletBalanceSchema`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalletBalanceSchema {
    /// The wallet owner.
    pub user_id: Uuid,
    /// The whole balance.
    pub total_cents: i64,
    /// Credits not yet released, capped at the total.
    pub held_cents: i64,
    /// `total_cents - held_cents`.
    pub available_cents: i64,
    /// When the next held credit is released; `None` when nothing is
    /// held.
    #[serde(with = "utc_datetime::option")]
    pub next_release_at: Option<DateTime<Utc>>,
}

/// A completed withdrawal: the debit and what the provider answered:
/// `WithdrawalSchema`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WithdrawalSchema {
    /// The `WITHDRAW` ledger line.
    pub entry: WalletEntrySchema,
    /// The provider's answer.
    pub payout: PayoutResult,
}

/// Body of `POST {prefix}/withdraw`: `WithdrawRequestSchema`.
#[derive(Debug, Clone, Default, PartialEq, Eq, crate::Schema)]
pub struct WithdrawRequestSchema {
    /// Amount to withdraw, above zero; `None` takes the whole available
    /// balance.
    #[schema(gt = 0)]
    pub amount_cents: Option<i64>,
}

/// Where a user's withdrawals go, as read from their profile:
/// `PixDestinationSchema`.
#[derive(Debug, Clone, PartialEq, Eq, crate::Schema)]
pub struct PixDestinationSchema {
    /// The registered key.
    #[schema(min_length = 1)]
    pub pix_key: String,
    /// Its kind.
    pub pix_key_type: PixKeyType,
}
