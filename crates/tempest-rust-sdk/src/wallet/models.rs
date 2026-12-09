//! The wallet ledger table: the port of `tempest_fastapi_sdk.wallet.models`.
//!
//! The balance lives on the application's own user row, in integer cents:
//! `#[model(..., user, wallet_balance)]` adds Python's `WalletBalanceMixin`
//! column `wallet_cents` (`BIGINT`, default `0`); an existing model points
//! the ledger at its own column with
//! [`WalletLedgerOptions::balance_attribute`](super::WalletLedgerOptions).
//!
//! Every movement of that balance is also a ledger line, declared by the
//! service with `#[model(..., wallet_entry)]`: `user_id`, `kind`
//! (`VARCHAR(64)`), the signed `amount_cents`, `balance_after_cents`,
//! `available_at` (when a credit becomes withdrawable), `description`
//! (`VARCHAR(255)`), `reference_type` and `reference_id`. The balance
//! column stays the source of truth for "how much"; the ledger answers
//! "why" and "since when".
//!
//! The `user_id` foreign key of Python's `make_wallet_entry_model` is the
//! service's `Relation`, **`ON DELETE RESTRICT`**: `CASCADE` would erase
//! the money history with the user.

use crate::db::TempestModel;

/// A ledger table: `BaseWalletEntryModel`. Implemented by
/// `#[model(..., wallet_entry)]`.
pub trait BaseWalletEntryModel: TempestModel {
    /// The `user_id` column.
    fn user_id_column() -> Self::Column;
    /// The `amount_cents` column.
    fn amount_cents_column() -> Self::Column;
    /// The `available_at` column.
    fn available_at_column() -> Self::Column;
}
