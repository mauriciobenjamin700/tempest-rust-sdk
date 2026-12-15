//! Settle a manual payout: mark it paid, or refuse it and refund the
//! wallet. The port of `tempest_fastapi_sdk.wallet.manual_payout_service`.
//!
//! Both transitions leave `pending` with one conditional
//! `UPDATE ... WHERE id = :id AND status = 'pending'`: two administrators
//! acting on the same row at once move it once, and the second gets
//! [`ManualPayoutNotPendingException`] with nothing changed.
//!
//! [`ManualPayoutHooks`] lets the service write its own records (the
//! withdrawal line a user sees in their history) in the same transaction
//! as each transition. A hook that fails rolls the transition back with
//! it.

use std::fmt;
use std::sync::Arc;

use chrono::{DateTime, TimeDelta, Utc};
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelBehavior, ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection,
    DatabaseTransaction, IntoActiveModel, QueryFilter, TransactionTrait,
};
use uuid::Uuid;

use super::ledger::{WalletError, WalletLedger, WalletLedgerOptions, WalletMove};
use super::manual_payout_models::{BaseManualPayoutModel, ManualPayoutStatusEnum};
use super::models::BaseWalletEntryModel;
use super::schemas::WalletEntryKindEnum;
use super::service::PAYOUT_REFERENCE_TYPE;
use crate::core::{BoxFuture, UtcClock};
use crate::db::repository::column_named;
use crate::db::{BaseRepository, TempestModel};
use crate::exceptions::{
    AppError, ManualPayoutNotFoundException, ManualPayoutNotPendingException,
    ManualPayoutReceiptMissingException,
};

/// Longest reason [`ManualPayoutService::reject`] takes: the column's
/// size.
pub const MAX_REJECTION_REASON_LENGTH: usize = 512;

/// Statement text of the `WITHDRAW_REFUND` line a rejection writes.
pub const DEFAULT_REFUND_DESCRIPTION: &str = "Estorno: saque recusado";

/// A callback run inside a manual payout's transition:
/// `ManualPayoutHook`.
///
/// It receives the transaction the transition runs on and the row as it
/// is after the transition. Whatever it writes on that transaction commits
/// with the transition; an `Err` rolls the transition, the refund and its
/// own writes back together.
pub type ManualPayoutHook<M> = Arc<
    dyn for<'a> Fn(&'a DatabaseTransaction, &'a M) -> BoxFuture<'a, Result<(), AppError>>
        + Send
        + Sync,
>;

/// The callbacks a manual payout runs on each transition.
///
/// Pass the same value to [`ManualPayoutProvider`](super::ManualPayoutProvider)
/// (which writes the row and runs `on_requested` / `on_canceled`) and to
/// [`ManualPayoutService`] (`on_paid` / `on_rejected`).
pub struct ManualPayoutHooks<M> {
    /// After the `pending` row is written, in its transaction. An `Err`
    /// refuses the payout: the row is not written, no e-mail goes out, the
    /// wallet gets its debit back.
    pub on_requested: Option<ManualPayoutHook<M>>,
    /// After the row turns `canceled` because the e-mail failed, in that
    /// update's transaction. An `Err` leaves the row `pending` and the
    /// outcome unknown: the withdrawal keeps the debit and answers
    /// `PayoutUncertainException`.
    pub on_canceled: Option<ManualPayoutHook<M>>,
    /// After the row turns `completed`, in that transaction.
    pub on_paid: Option<ManualPayoutHook<M>>,
    /// After the row turns `rejected` and the refund line is written, in
    /// that transaction.
    pub on_rejected: Option<ManualPayoutHook<M>>,
}

impl<M> Default for ManualPayoutHooks<M> {
    fn default() -> Self {
        Self {
            on_requested: None,
            on_canceled: None,
            on_paid: None,
            on_rejected: None,
        }
    }
}

impl<M> Clone for ManualPayoutHooks<M> {
    fn clone(&self) -> Self {
        Self {
            on_requested: self.on_requested.clone(),
            on_canceled: self.on_canceled.clone(),
            on_paid: self.on_paid.clone(),
            on_rejected: self.on_rejected.clone(),
        }
    }
}

impl<M> fmt::Debug for ManualPayoutHooks<M> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ManualPayoutHooks")
            .field("on_requested", &self.on_requested.is_some())
            .field("on_canceled", &self.on_canceled.is_some())
            .field("on_paid", &self.on_paid.is_some())
            .field("on_rejected", &self.on_rejected.is_some())
            .finish()
    }
}

/// Run `hook`, when set, on `row`.
pub(super) async fn run_hook<M>(
    hook: Option<&ManualPayoutHook<M>>,
    transaction: &DatabaseTransaction,
    row: &M,
) -> Result<(), AppError> {
    match hook {
        Some(hook) => hook(transaction, row).await,
        None => Ok(()),
    }
}

/// The column `name` of `E`, or the `Invalid` error Python's
/// `AttributeError` maps to.
pub(super) fn named<E: TempestModel>(name: &str) -> Result<E::Column, WalletError> {
    column_named::<E>(name)
        .ok_or_else(|| WalletError::Invalid(format!("{} has no attribute '{name}'", E::MODEL_NAME)))
}

/// Read the row `row_id` fresh, inside `transaction`.
pub(super) async fn load<E: BaseManualPayoutModel>(
    transaction: &DatabaseTransaction,
    row_id: Uuid,
) -> Result<Option<E::Model>, WalletError> {
    Ok(E::find()
        .filter(<E as TempestModel>::id_column().eq(row_id))
        .one(transaction)
        .await?)
}

/// The settings of a [`ManualPayoutService`]: Python's keyword arguments.
pub struct ManualPayoutServiceOptions<M> {
    /// Transition callbacks.
    pub hooks: ManualPayoutHooks<M>,
    /// Statement text of the refund line. Default
    /// [`DEFAULT_REFUND_DESCRIPTION`].
    pub refund_description: String,
    /// The wallet the refund of [`ManualPayoutService::reject`] goes to.
    pub ledger: WalletLedgerOptions,
    /// Clock used to stamp `completed_at`, `rejected_at` and `updated_at`;
    /// `None` uses [`Utc::now`].
    pub clock: Option<UtcClock>,
}

impl<M> Default for ManualPayoutServiceOptions<M> {
    fn default() -> Self {
        Self {
            hooks: ManualPayoutHooks::default(),
            refund_description: DEFAULT_REFUND_DESCRIPTION.to_owned(),
            ledger: WalletLedgerOptions::default(),
            clock: None,
        }
    }
}

/// What [`ManualPayoutService::mark_paid`] records besides the status.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MarkPaidOptions {
    /// The Pix end-to-end id of the transfer the administrator made.
    pub end_to_end_id: Option<String>,
    /// Who marked it paid, stored in `completed_by`.
    pub actor: Option<String>,
    /// Refuse a row without `receipt_key`.
    pub require_receipt: bool,
}

/// Mark a manual payout paid, or refuse it and give the money back:
/// `ManualPayoutService`.
///
/// Each method is one transaction on the repository's connection: the
/// conditional `UPDATE` over `pending`, the refund (for a rejection) and
/// the hook. On a caller's [`DatabaseTransaction`] it is a savepoint that
/// commits with the caller.
///
/// The refund is credited through a [`WalletLedger`] built on the
/// transition's own transaction, so the status change and the refund can
/// never commit apart: Python's "records and ledger must share one
/// session" refusal has nothing left to refuse.
pub struct ManualPayoutService<'c, E, C = DatabaseConnection>
where
    E: BaseManualPayoutModel,
{
    /// Repository of the manual payout table.
    pub records: BaseRepository<'c, E, C>,
    /// The transition callbacks.
    pub hooks: ManualPayoutHooks<E::Model>,
    refund_description: String,
    ledger: WalletLedgerOptions,
    clock: Option<UtcClock>,
}

impl<E: BaseManualPayoutModel, C> fmt::Debug for ManualPayoutService<'_, E, C> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ManualPayoutService")
            .field("records", &E::MODEL_NAME)
            .field("hooks", &self.hooks)
            .field("refund_description", &self.refund_description)
            .finish_non_exhaustive()
    }
}

impl<'c, E, C> ManualPayoutService<'c, E, C>
where
    E: BaseManualPayoutModel,
    E::Model: IntoActiveModel<E::ActiveModel> + Send + Sync,
    E::ActiveModel: ActiveModelTrait<Entity = E> + ActiveModelBehavior + Send,
    C: ConnectionTrait + TransactionTrait<Transaction = DatabaseTransaction>,
{
    /// The service over `records`.
    #[must_use]
    pub fn new(
        records: BaseRepository<'c, E, C>,
        options: ManualPayoutServiceOptions<E::Model>,
    ) -> Self {
        Self {
            records,
            hooks: options.hooks,
            refund_description: options.refund_description,
            ledger: options.ledger,
            clock: options.clock,
        }
    }

    /// The current UTC instant from `clock`, or [`Utc::now`].
    fn now(&self) -> DateTime<Utc> {
        self.clock.as_ref().map_or_else(Utc::now, |clock| clock())
    }

    /// Move a `pending` payout to `completed` and run `on_paid`.
    ///
    /// # Errors
    ///
    /// [`ManualPayoutNotFoundException`] when no row has the id,
    /// [`ManualPayoutNotPendingException`] when it is no longer `pending`,
    /// [`ManualPayoutReceiptMissingException`] when `require_receipt` and
    /// the row has no receipt; the hook's error, rolled back; database
    /// errors.
    pub async fn mark_paid(
        &self,
        row_id: Uuid,
        options: MarkPaidOptions,
    ) -> Result<E::Model, WalletError> {
        let now: DateTime<Utc> = self.now();
        let mut update = E::update_many()
            .col_expr(
                E::status_column(),
                Expr::val(ManualPayoutStatusEnum::Completed.value()),
            )
            .col_expr(named::<E>("completed_at")?, Expr::val(now))
            .col_expr(named::<E>("completed_by")?, Expr::val(options.actor))
            .col_expr(
                named::<E>("end_to_end_id")?,
                Expr::val(options.end_to_end_id),
            )
            .col_expr(named::<E>("updated_at")?, Expr::val(now))
            .filter(<E as TempestModel>::id_column().eq(row_id))
            .filter(E::status_column().eq(ManualPayoutStatusEnum::Pending.value()));
        if options.require_receipt {
            update = update.filter(E::receipt_key_column().is_not_null());
        }
        let transaction: DatabaseTransaction = self.records.connection().begin().await?;
        if update.exec(&transaction).await?.rows_affected != 1 {
            return Err(Self::refuse(&transaction, row_id).await);
        }
        let row: E::Model = load::<E>(&transaction, row_id)
            .await?
            .ok_or_else(|| AppError::from(ManualPayoutNotFoundException::default()))?;
        run_hook(self.hooks.on_paid.as_ref(), &transaction, &row).await?;
        transaction.commit().await?;
        Ok(row)
    }

    /// Refuse a `pending` payout and credit the amount back.
    ///
    /// The row turns `rejected` with the reason, the wallet `U` / `W` gets
    /// a `WITHDRAW_REFUND` line for the amount (`reference_id` is the
    /// correlation id, as in the `WITHDRAW` line), and `on_rejected` runs,
    /// all in one commit.
    ///
    /// # Errors
    ///
    /// [`WalletError::Invalid`] when `reason` is blank or longer than
    /// [`MAX_REJECTION_REASON_LENGTH`], with nothing written;
    /// [`ManualPayoutNotFoundException`], [`ManualPayoutNotPendingException`];
    /// the ledger's and the hook's errors, rolled back; database errors.
    pub async fn reject<U, W>(
        &self,
        row_id: Uuid,
        reason: &str,
        actor: Option<String>,
    ) -> Result<E::Model, WalletError>
    where
        U: TempestModel,
        U::Model: IntoActiveModel<U::ActiveModel> + Send + Sync,
        U::ActiveModel: ActiveModelTrait<Entity = U> + ActiveModelBehavior + Send,
        W: BaseWalletEntryModel,
        W::Model: IntoActiveModel<W::ActiveModel> + Send + Sync,
        W::ActiveModel: ActiveModelTrait<Entity = W> + ActiveModelBehavior + Send,
    {
        let text: &str = reason.trim();
        if text.is_empty() {
            return Err(WalletError::Invalid(
                "a rejection needs a reason".to_owned(),
            ));
        }
        if text.chars().count() > MAX_REJECTION_REASON_LENGTH {
            return Err(WalletError::Invalid(format!(
                "the reason exceeds {MAX_REJECTION_REASON_LENGTH} characters"
            )));
        }
        let now: DateTime<Utc> = self.now();
        let values: [(E::Column, Expr); 5] = [
            (
                E::status_column(),
                Expr::val(ManualPayoutStatusEnum::Rejected.value()),
            ),
            (named::<E>("rejection_reason")?, Expr::val(text)),
            (named::<E>("rejected_at")?, Expr::val(now)),
            (named::<E>("rejected_by")?, Expr::val(actor)),
            (named::<E>("updated_at")?, Expr::val(now)),
        ];
        let update = values
            .into_iter()
            .fold(E::update_many(), |update, (column, value)| {
                update.col_expr(column, value)
            })
            .filter(<E as TempestModel>::id_column().eq(row_id))
            .filter(E::status_column().eq(ManualPayoutStatusEnum::Pending.value()));
        let transaction: DatabaseTransaction = self.records.connection().begin().await?;
        if update.exec(&transaction).await?.rows_affected != 1 {
            return Err(Self::refuse(&transaction, row_id).await);
        }
        let row: E::Model = load::<E>(&transaction, row_id)
            .await?
            .ok_or_else(|| AppError::from(ManualPayoutNotFoundException::default()))?;
        let payout = E::payout_of(&row);
        WalletLedger::<U, W, DatabaseTransaction>::new(&transaction, self.ledger.clone())?
            .credit(
                payout.user_id,
                payout.amount_cents,
                WalletEntryKindEnum::WithdrawRefund.value(),
                WalletMove {
                    description: self.refund_description.clone(),
                    reference_type: Some(PAYOUT_REFERENCE_TYPE.to_owned()),
                    reference_id: Some(payout.correlation_id),
                },
                TimeDelta::zero(),
            )
            .await?;
        run_hook(self.hooks.on_rejected.as_ref(), &transaction, &row).await?;
        transaction.commit().await?;
        Ok(row)
    }

    /// Why a conditional `UPDATE` matched nothing.
    async fn refuse(transaction: &DatabaseTransaction, row_id: Uuid) -> WalletError {
        match load::<E>(transaction, row_id).await {
            Err(error) => error,
            Ok(None) => AppError::from(ManualPayoutNotFoundException::default()).into(),
            Ok(Some(row))
                if E::payout_of(&row).status != ManualPayoutStatusEnum::Pending.value() =>
            {
                AppError::from(ManualPayoutNotPendingException::default()).into()
            }
            Ok(Some(_)) => AppError::from(ManualPayoutReceiptMissingException::default()).into(),
        }
    }
}
