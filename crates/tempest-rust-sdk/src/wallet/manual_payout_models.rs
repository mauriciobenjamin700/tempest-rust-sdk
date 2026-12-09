//! The record of a withdrawal a person pays by hand: the port of
//! `tempest_fastapi_sdk.wallet.manual_payout_models`.
//!
//! [`ManualPayoutProvider`](super::ManualPayoutProvider) writes one row per
//! withdrawal it e-mails to the administrators, after the wallet debit and
//! before the e-mail. An administrator later sends the Pix and
//! [`ManualPayoutService`](super::ManualPayoutService) marks the row paid,
//! or refuses it and gives the money back.
//!
//! The service declares the table with `#[model(..., manual_payout)]`:
//! `user_id`, `amount_cents`, `pix_key_masked` (`VARCHAR(64)`),
//! `pix_key_type` (`VARCHAR(16)`), the unique `correlation_id`
//! (`VARCHAR(128)`), `status` (`VARCHAR(16)`, indexed), `receipt_key`,
//! `completed_at`, `completed_by`, `end_to_end_id`, `rejection_reason`,
//! `rejected_at` and `rejected_by`. Python's `make_manual_payout_model`
//! user foreign key is the service's `Relation`, `ON DELETE RESTRICT`, for
//! the reason the ledger uses it: the row is a money record.

use std::fmt;

use serde::{Deserialize, Serialize};
#[cfg(feature = "db")]
use uuid::Uuid;

#[cfg(feature = "db")]
use crate::db::TempestModel;

/// Where a manual payout stands: `ManualPayoutStatusEnum`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ManualPayoutStatusEnum {
    /// `pending`: debited and e-mailed; nobody has marked it paid yet.
    Pending,
    /// `completed`: an administrator marked it paid. Final.
    Completed,
    /// `canceled`: the e-mail to the administrators failed, so the payout
    /// was refused and the wallet debit given back. Final.
    Canceled,
    /// `rejected`: an administrator refused the payout and the amount went
    /// back to the wallet as a `WITHDRAW_REFUND` line in the same commit.
    /// Final.
    Rejected,
}

impl ManualPayoutStatusEnum {
    /// Every member, in declaration order.
    pub const MEMBERS: [Self; 4] = [
        Self::Pending,
        Self::Completed,
        Self::Canceled,
        Self::Rejected,
    ];

    /// The member's value, as the `status` column stores it.
    #[must_use]
    pub const fn value(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Completed => "completed",
            Self::Canceled => "canceled",
            Self::Rejected => "rejected",
        }
    }

    /// The member whose value is exactly `value`.
    #[must_use]
    pub fn from_value(value: &str) -> Option<Self> {
        Self::MEMBERS
            .into_iter()
            .find(|member| member.value() == value)
    }
}

impl fmt::Display for ManualPayoutStatusEnum {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.value())
    }
}

/// The fields of a manual payout row the provider and the service read,
/// whatever the concrete model: what
/// [`BaseManualPayoutModel::payout_of`] copies out.
#[cfg(feature = "db")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManualPayoutRow {
    /// The row id.
    pub id: Uuid,
    /// The wallet owner.
    pub user_id: Uuid,
    /// The amount debited, in cents.
    pub amount_cents: i64,
    /// The withdrawal's id.
    pub correlation_id: String,
    /// A [`ManualPayoutStatusEnum`] value.
    pub status: String,
}

/// A manual payout table: `BaseManualPayoutModel`. Implemented by
/// `#[model(..., manual_payout)]`.
#[cfg(feature = "db")]
pub trait BaseManualPayoutModel: TempestModel {
    /// The `status` column.
    fn status_column() -> Self::Column;
    /// The `receipt_key` column.
    fn receipt_key_column() -> Self::Column;
    /// The fields of `model` the transitions read.
    fn payout_of(model: &Self::Model) -> ManualPayoutRow;
}
