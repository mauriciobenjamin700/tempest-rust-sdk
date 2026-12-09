//! Balance, ledger, holds and Pix withdrawals in integer cents: the port
//! of `tempest_fastapi_sdk.wallet`.
//!
//! The decisions that go wrong the same way in every product, made here
//! once:
//!
//! - a balance read in the application and written back loses credits
//!   under concurrency: the ledger never does that, every move is one
//!   conditional `UPDATE`;
//! - a hold checked before the debit can be drained by two withdrawals at
//!   once: the hold is part of the debit's `WHERE`;
//! - a payout that failed ambiguously must keep its debit: returning it
//!   could pay twice;
//! - money is never a float.
//!
//! The pieces: the fee and split arithmetic ([`openpix_fee_cents`],
//! [`split_net`]) and the schemas, always compiled; the ledger table
//! (`#[model(..., wallet_entry)]`, [`BaseWalletEntryModel`]), the balance
//! column (`#[model(..., wallet_balance)]`), [`WalletLedger`],
//! [`WalletService`] and [`claim_once`], with `db`; [`make_wallet_router`]
//! with `api` + `db`. The manual payout: [`format_brl`], [`mask_pix_key`]
//! and [`ManualPayoutStatusEnum`] always; the table
//! (`#[model(..., manual_payout)]`, [`BaseManualPayoutModel`]),
//! [`ManualPayoutProvider`] and [`ManualPayoutService`] with `db`.

#[cfg(feature = "db")]
mod ledger;
mod manual_payout;
mod manual_payout_models;
#[cfg(feature = "db")]
mod manual_payout_service;
#[cfg(feature = "db")]
mod models;
mod money;
#[cfg(all(feature = "api", feature = "db"))]
mod router;
mod schemas;
#[cfg(feature = "db")]
mod service;

#[cfg(feature = "db")]
pub use ledger::{WalletError, WalletLedger, WalletLedgerOptions, WalletMove};
pub use manual_payout::{MANUAL_PAYOUT_PROVIDER, MANUAL_REVIEW_STATUS, format_brl, mask_pix_key};
#[cfg(feature = "db")]
pub use manual_payout::{ManualPayoutProvider, ManualPayoutProviderOptions};
pub use manual_payout_models::ManualPayoutStatusEnum;
#[cfg(feature = "db")]
pub use manual_payout_models::{BaseManualPayoutModel, ManualPayoutRow};
#[cfg(feature = "db")]
pub use manual_payout_service::{
    DEFAULT_REFUND_DESCRIPTION, MAX_REJECTION_REASON_LENGTH, ManualPayoutHook, ManualPayoutHooks,
    ManualPayoutService, ManualPayoutServiceOptions, MarkPaidOptions,
};
#[cfg(feature = "db")]
pub use models::BaseWalletEntryModel;
pub use money::{
    BASIS_POINTS_PER_UNIT, MoneyError, NetSplit, OPENPIX_FEE_TIERS, OpenPixFeeTiers,
    openpix_fee_cents, split_net,
};
#[cfg(all(feature = "api", feature = "db"))]
pub use router::{
    WalletCurrentUserId, WalletPayoutProvider, WalletPixDestination, WalletRouterOptions,
    WalletServiceFactory, make_wallet_router,
};
pub use schemas::{
    PixDestinationSchema, WalletBalanceSchema, WalletEntryKindEnum, WalletEntrySchema,
    WithdrawRequestSchema, WithdrawalSchema,
};
#[cfg(feature = "db")]
pub use service::{PAYOUT_REFERENCE_TYPE, WalletService, WithdrawOptions, claim_once};
