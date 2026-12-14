//! The panel actions of the withdrawals an administrator pays by hand: the
//! port of `tempest_fastapi_sdk.admin.manual_payout`'s actions.
//!
//! [`make_mark_paid_action`] and [`make_reject_action`] call
//! [`ManualPayoutService`], the same methods a service exposes through its
//! own route, once per selected row, each in its own savepoint of the
//! panel's transaction: a row left alone or failed never undoes the rows
//! that moved.

use sea_orm::{
    ActiveModelBehavior, ActiveModelTrait, ColumnTrait, DatabaseTransaction, IntoActiveModel,
    QueryFilter,
};
use uuid::Uuid;

use super::actions::{AdminAction, AdminActionContext, AdminActionResult};
use super::value::AdminValue;
use crate::db::model::read_column;
use crate::db::{BaseRepository, TempestModel};
use crate::exceptions::{
    AppError, AppException, ManualPayoutNotFoundException, ManualPayoutNotPendingException,
    ManualPayoutReceiptMissingException,
};
use crate::wallet::{
    BaseManualPayoutModel, BaseWalletEntryModel, ManualPayoutHooks, ManualPayoutService,
    ManualPayoutServiceOptions, ManualPayoutStatusEnum, MarkPaidOptions, WalletError,
    WalletLedgerOptions,
};

/// What the receipt field takes: Python's `RECEIPT_CONTENT_TYPES`.
pub const RECEIPT_CONTENT_TYPES: [&str; 1] = ["application/pdf"];

/// Name of the "mark as paid" action, the bulk form's value: Python's
/// `MARK_PAID_ACTION`.
pub const MARK_PAID_ACTION: &str = "mark_manual_payout_paid";

/// Name of the "refuse and refund" action, the bulk form's value:
/// Python's `REJECT_ACTION`.
pub const REJECT_ACTION: &str = "reject_manual_payout";

/// Portuguese labels of the status filter, keyed by the stored value:
/// Python's `STATUS_LABELS`.
pub const STATUS_LABELS: [(&str, &str); 4] = [
    ("pending", "Pendente"),
    ("completed", "Pago"),
    ("canceled", "Cancelado"),
    ("rejected", "Recusado"),
];

/// One selected row, copied out before the first transition.
struct Target {
    id: Uuid,
    correlation_id: String,
    status: String,
    reason: Option<String>,
}

/// The selected rows, in the table's order: Python's
/// `ctx.repository.list(filters={"id": ctx.ids})`.
async fn targets<E: BaseManualPayoutModel>(
    ctx: &AdminActionContext,
) -> Result<Vec<Target>, AppError> {
    let ids: Vec<Uuid> = ctx
        .ids
        .iter()
        .filter_map(|id| match id {
            AdminValue::Uuid(id) => Some(*id),
            _ => None,
        })
        .collect();
    let rows: Vec<E::Model> = E::find()
        .filter(<E as TempestModel>::id_column().is_in(ids))
        .all(ctx.txn.as_ref())
        .await
        .map_err(AppError::from)?;
    Ok(rows
        .iter()
        .map(|row| {
            let payout = E::payout_of(row);
            Target {
                id: read_column::<E, Uuid>(row, "id").unwrap_or_default(),
                correlation_id: payout.correlation_id,
                status: payout.status,
                reason: read_column::<E, Option<String>>(row, "rejection_reason").flatten(),
            }
        })
        .collect())
}

/// The rows an action left alone, by kind.
#[derive(Default)]
struct Tally {
    done: usize,
    missing: Vec<String>,
    last: Vec<String>,
    failed: Vec<String>,
}

impl Tally {
    /// Sort one transition's outcome: Python's `except` clauses.
    fn record(
        &mut self,
        outcome: Result<(), WalletError>,
        correlation_id: String,
        missing_code: Option<&str>,
        action: &str,
    ) {
        let not_pending: String = ManualPayoutNotPendingException::CODE.to_owned();
        let not_found: String = ManualPayoutNotFoundException::CODE.to_owned();
        match outcome {
            Ok(()) => self.done += 1,
            Err(WalletError::App(error)) if Some(error.code.as_str()) == missing_code => {
                self.missing.push(correlation_id);
            }
            Err(WalletError::App(error))
                if error.code == not_pending || error.code == not_found =>
            {
                self.last.push(correlation_id);
            }
            Err(error) => {
                tracing::error!(%error, correlation_id, "manual payout not {action}");
                self.failed.push(correlation_id);
            }
        }
    }

    /// Python's `_summary`: `success` when every group is empty, `error`
    /// naming the rows left alone otherwise.
    fn summary(self, verb: &str, missing_label: &str) -> AdminActionResult {
        let problems: Vec<String> = [
            (missing_label, self.missing),
            ("já finalizados", self.last),
            ("falharam", self.failed),
        ]
        .into_iter()
        .filter(|(_, ids)| !ids.is_empty())
        .map(|(label, ids)| format!("{label}: {}", ids.join(", ")))
        .collect();
        if problems.is_empty() {
            return AdminActionResult::new(format!("{} {verb}.", self.done));
        }
        AdminActionResult::new(format!(
            "{} {verb}; não alterados — {}",
            self.done,
            problems.join("; ")
        ))
        .with_category("error")
    }
}

/// The "mark as paid" action of `E`: Python's `make_mark_paid_action`.
///
/// Named [`MARK_PAID_ACTION`] and labelled `Marcar como pago`. Each
/// selected row goes through [`ManualPayoutService::mark_paid`] with
/// `require_receipt`, in its own savepoint: a row without a receipt is
/// left alone, a final row never changes, and a row whose `on_paid` hook
/// fails is rolled back, logged and reported while the others still move.
/// `completed_by` is the panel principal's id.
#[must_use]
pub fn make_mark_paid_action<E>(hooks: ManualPayoutHooks<E::Model>) -> AdminAction
where
    E: BaseManualPayoutModel,
    E::Model: IntoActiveModel<E::ActiveModel> + Send + Sync,
    E::ActiveModel: ActiveModelTrait<Entity = E> + ActiveModelBehavior + Send,
{
    AdminAction::new(MARK_PAID_ACTION, "Marcar como pago", move |ctx| {
        let hooks: ManualPayoutHooks<E::Model> = hooks.clone();
        async move {
            let rows: Vec<Target> = targets::<E>(&ctx).await?;
            let service: ManualPayoutService<'_, E, DatabaseTransaction> = ManualPayoutService::new(
                BaseRepository::new(ctx.txn.as_ref()),
                ManualPayoutServiceOptions {
                    hooks,
                    ..ManualPayoutServiceOptions::default()
                },
            );
            let missing: String = ManualPayoutReceiptMissingException::CODE.to_owned();
            let mut tally: Tally = Tally::default();
            for row in rows {
                let outcome = service
                    .mark_paid(
                        row.id,
                        MarkPaidOptions {
                            actor: Some(ctx.principal_id.clone()),
                            require_receipt: true,
                            ..MarkPaidOptions::default()
                        },
                    )
                    .await
                    .map(|_| ());
                tally.record(outcome, row.correlation_id, Some(&missing), "marked paid");
            }
            Ok(Some(tally.summary(
                "marcado(s) como pago",
                "sem comprovante anexado",
            )))
        }
    })
}

/// The "refuse and refund" action of `E`: Python's `make_reject_action`.
///
/// Named [`REJECT_ACTION`], labelled `Recusar e devolver` and dangerous.
/// The operator writes the reason in the row's `rejection_reason` first; a
/// row that is not `PENDING` or has no reason is left alone. Each other
/// row goes through [`ManualPayoutService::reject`] in its own savepoint:
/// the row turns `REJECTED`, the amount goes back to the `U` / `W` wallet
/// as a `WITHDRAW_REFUND` line and `on_rejected` runs, together.
///
/// Python builds the ledger with `ledger_factory(session)`; here the
/// ledger is the `U` / `W` pair with `ledger`, built on the row's own
/// savepoint by the service.
#[must_use]
pub fn make_reject_action<E, U, W>(
    ledger: WalletLedgerOptions,
    hooks: ManualPayoutHooks<E::Model>,
) -> AdminAction
where
    E: BaseManualPayoutModel,
    E::Model: IntoActiveModel<E::ActiveModel> + Send + Sync,
    E::ActiveModel: ActiveModelTrait<Entity = E> + ActiveModelBehavior + Send,
    U: TempestModel,
    U::Model: IntoActiveModel<U::ActiveModel> + Send + Sync,
    U::ActiveModel: ActiveModelTrait<Entity = U> + ActiveModelBehavior + Send,
    W: BaseWalletEntryModel,
    W::Model: IntoActiveModel<W::ActiveModel> + Send + Sync,
    W::ActiveModel: ActiveModelTrait<Entity = W> + ActiveModelBehavior + Send,
{
    AdminAction::new(REJECT_ACTION, "Recusar e devolver", move |ctx| {
        let hooks: ManualPayoutHooks<E::Model> = hooks.clone();
        let ledger: WalletLedgerOptions = ledger.clone();
        async move {
            let rows: Vec<Target> = targets::<E>(&ctx).await?;
            let service: ManualPayoutService<'_, E, DatabaseTransaction> = ManualPayoutService::new(
                BaseRepository::new(ctx.txn.as_ref()),
                ManualPayoutServiceOptions {
                    hooks,
                    ledger,
                    ..ManualPayoutServiceOptions::default()
                },
            );
            let mut tally: Tally = Tally::default();
            for row in rows {
                if row.status != ManualPayoutStatusEnum::Pending.value() {
                    tally.last.push(row.correlation_id);
                    continue;
                }
                let reason: String = row.reason.unwrap_or_default();
                if reason.trim().is_empty() {
                    tally.missing.push(row.correlation_id);
                    continue;
                }
                let outcome = service
                    .reject::<U, W>(row.id, &reason, Some(ctx.principal_id.clone()))
                    .await
                    .map(|_| ());
                tally.record(outcome, row.correlation_id, None, "rejected");
            }
            Ok(Some(tally.summary(
                "recusado(s) e devolvido(s) à carteira",
                "sem motivo da recusa",
            )))
        }
    })
    .dangerous()
}
