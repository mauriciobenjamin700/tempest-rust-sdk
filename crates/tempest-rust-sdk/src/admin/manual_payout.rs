//! Admin preset and actions for the withdrawals an administrator pays by
//! hand: the port of `tempest_fastapi_sdk.admin.manual_payout`.
//!
//! [`manual_payout_admin`] configures an [`AdminModel`] for a project's
//! concrete [`BaseManualPayoutModel`] table: status select filter, search
//! by `correlation_id`, read-only money columns, PDF-only receipt uploads
//! locked once the row leaves `pending`, `rejection_reason` locked on final
//! rows, and the [`make_mark_paid_action`] / [`make_reject_action`] bulk
//! actions.
//!
//! Both actions call [`ManualPayoutService`], the same methods a service
//! exposes through its own route, once per selected row, each in its own
//! savepoint of the panel's transaction: a row left alone or failed never
//! undoes the rows that moved.

use std::fmt;
use std::sync::Arc;

use indexmap::IndexMap;
use sea_orm::{
    ActiveModelBehavior, ActiveModelTrait, ColumnTrait, DatabaseTransaction, IntoActiveModel,
    QueryFilter,
};
use uuid::Uuid;

use super::actions::{AdminAction, AdminActionContext, AdminActionResult};
use super::audit::AdminAuditLog;
use super::config::{
    AdminConfigError, AdminEditValidator, AdminModel, AdminModelOptions, AdminReadonlyFieldsFor,
};
use super::entity::AdminRow;
use super::forms::FormValues;
use super::upload::UploadStorage;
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

/// Columns the panel shows and never lets an operator type: Python's
/// `_FINANCIAL_FIELDS`.
const FINANCIAL_FIELDS: [&str; 11] = [
    "user_id",
    "amount_cents",
    "pix_key_masked",
    "pix_key_type",
    "correlation_id",
    "status",
    "completed_at",
    "completed_by",
    "end_to_end_id",
    "rejected_at",
    "rejected_by",
];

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
            let now = ctx.now;
            let service: ManualPayoutService<'_, E, DatabaseTransaction> = ManualPayoutService::new(
                BaseRepository::new(ctx.txn.as_ref()),
                ManualPayoutServiceOptions {
                    hooks,
                    clock: Some(Arc::new(move || now)),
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
            let now = ctx.now;
            let service: ManualPayoutService<'_, E, DatabaseTransaction> = ManualPayoutService::new(
                BaseRepository::new(ctx.txn.as_ref()),
                ManualPayoutServiceOptions {
                    hooks,
                    ledger,
                    clock: Some(Arc::new(move || now)),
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

/// Whether `row`'s `status` column is still `pending`.
fn is_pending(row: &AdminRow) -> bool {
    matches!(
        row.get("status"),
        Some(AdminValue::Text(status)) if status == ManualPayoutStatusEnum::Pending.value()
    )
}

/// Refuse a new receipt on a row that is no longer pending: Python's
/// `_receipt_locked`.
///
/// An upload field is not covered by `readonly_fields_for` (the form
/// handles files apart), so the receipt keeps this check.
fn receipt_locked(row: &AdminRow, form: &FormValues) -> IndexMap<String, String> {
    let mut errors: IndexMap<String, String> = IndexMap::new();
    let has_upload: bool = form
        .get("receipt_key")
        .is_some_and(|filename| !filename.is_empty());
    if !has_upload || is_pending(row) {
        return errors;
    }
    errors.insert(
        "receipt_key".to_owned(),
        "O comprovante de um saque finalizado não pode mudar.".to_owned(),
    );
    errors
}

/// Lock `rejection_reason` once the row is no longer pending: Python's
/// `_reason_locked`.
fn reason_locked(row: &AdminRow) -> Vec<String> {
    if is_pending(row) {
        Vec::new()
    } else {
        vec!["rejection_reason".to_owned()]
    }
}

/// Closure building [`make_reject_action`] for a bound wallet pair.
type RejectActionBuilder<M> = dyn Fn(ManualPayoutHooks<M>) -> AdminAction + Send + Sync;

/// The wallet tables a [`manual_payout_admin`] preset refunds into on
/// rejection: Rust's typed counterpart to Python's `ledger_factory`.
///
/// Built with [`ManualPayoutLedger::new::<U, W>`](Self::new), so callers
/// that omit the reject action do not need to name balance or entry entity
/// types.
pub struct ManualPayoutLedger<E: BaseManualPayoutModel> {
    build: Arc<RejectActionBuilder<E::Model>>,
}

impl<E: BaseManualPayoutModel> Clone for ManualPayoutLedger<E> {
    fn clone(&self) -> Self {
        Self {
            build: Arc::clone(&self.build),
        }
    }
}

impl<E: BaseManualPayoutModel> fmt::Debug for ManualPayoutLedger<E> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ManualPayoutLedger(..)")
    }
}

impl<E> ManualPayoutLedger<E>
where
    E: BaseManualPayoutModel,
    E::Model: IntoActiveModel<E::ActiveModel> + Send + Sync,
    E::ActiveModel: ActiveModelTrait<Entity = E> + ActiveModelBehavior + Send,
{
    /// Bind the `U` (balances) and `W` (entries) wallet tables with
    /// `options` for the preset's "Recusar e devolver" action.
    #[must_use]
    pub fn new<U, W>(options: WalletLedgerOptions) -> Self
    where
        U: TempestModel,
        U::Model: IntoActiveModel<U::ActiveModel> + Send + Sync,
        U::ActiveModel: ActiveModelTrait<Entity = U> + ActiveModelBehavior + Send,
        W: BaseWalletEntryModel,
        W::Model: IntoActiveModel<W::ActiveModel> + Send + Sync,
        W::ActiveModel: ActiveModelTrait<Entity = W> + ActiveModelBehavior + Send,
    {
        Self {
            build: Arc::new(move |hooks| make_reject_action::<E, U, W>(options.clone(), hooks)),
        }
    }

    /// Build the bound [`make_reject_action`] with `hooks`.
    fn into_action(self, hooks: ManualPayoutHooks<E::Model>) -> AdminAction {
        (self.build)(hooks)
    }
}

/// Optional settings of [`manual_payout_admin`]: Python's optional keyword
/// arguments.
pub struct ManualPayoutAdminOptions<E: BaseManualPayoutModel> {
    /// Wallet tables the "Recusar e devolver" action refunds into:
    /// Python's `ledger_factory`. `None` leaves that action out.
    pub ledger: Option<ManualPayoutLedger<E>>,
    /// Callbacks run inside each transition — the same value passed to
    /// [`ManualPayoutProvider`](crate::wallet::ManualPayoutProvider).
    pub hooks: ManualPayoutHooks<E::Model>,
    /// Audit table that feeds the row's change timeline when set.
    pub audit_model: Option<AdminAuditLog>,
    /// IANA zone for the datetimes.
    pub display_timezone: Option<String>,
    /// Singular name in the panel. Default `"Saque manual"`.
    pub verbose_name: String,
    /// Plural name in the panel. Default `"Saques manuais"`.
    pub verbose_name_plural: String,
    /// Extra bulk actions appended after the preset's own actions.
    pub actions: Vec<AdminAction>,
}

impl<E: BaseManualPayoutModel> Default for ManualPayoutAdminOptions<E> {
    fn default() -> Self {
        Self {
            ledger: None,
            hooks: ManualPayoutHooks::default(),
            audit_model: None,
            display_timezone: None,
            verbose_name: "Saque manual".to_owned(),
            verbose_name_plural: "Saques manuais".to_owned(),
            actions: Vec::new(),
        }
    }
}

impl<E: BaseManualPayoutModel> Clone for ManualPayoutAdminOptions<E> {
    fn clone(&self) -> Self {
        Self {
            ledger: self.ledger.clone(),
            hooks: self.hooks.clone(),
            audit_model: self.audit_model.clone(),
            display_timezone: self.display_timezone.clone(),
            verbose_name: self.verbose_name.clone(),
            verbose_name_plural: self.verbose_name_plural.clone(),
            actions: self.actions.clone(),
        }
    }
}

impl<E: BaseManualPayoutModel> fmt::Debug for ManualPayoutAdminOptions<E> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ManualPayoutAdminOptions")
            .field("ledger", &self.ledger)
            .field("hooks", &self.hooks)
            .field("audit_model", &self.audit_model)
            .field("display_timezone", &self.display_timezone)
            .field("verbose_name", &self.verbose_name)
            .field("verbose_name_plural", &self.verbose_name_plural)
            .field("actions", &self.actions)
            .finish()
    }
}

/// Configure the panel for a manual payout table: Python's
/// `manual_payout_admin`.
///
/// - list filtered by `status` (a select labelled `Pendente` / `Pago` /
///   `Cancelado` / `Recusado`), searchable by `correlation_id`, ordered
///   newest first (`-created_at`);
/// - no "Activate" / "Deactivate" bulk actions, and `is_active` read-only:
///   a payout is never switched off;
/// - every money column read-only — amount, user, key, correlation id,
///   status, end-to-end id and who completed or refused it; no create, no
///   delete, no import;
/// - `receipt_key` an upload that takes only a PDF (declared type
///   `application/pdf` **and** bytes starting `%PDF-`), downloadable from
///   the row's page, and refused once the row is no longer `pending`;
/// - `rejection_reason` editable while the row is `pending`; on a final
///   row it leaves the edit form and a posted value is ignored
///   (`readonly_fields_for`);
/// - the "Marcar como pago" action ([`make_mark_paid_action`]), and, with
///   [`ManualPayoutAdminOptions::ledger`], "Recusar e devolver"
///   ([`make_reject_action`]).
///
/// # Errors
///
/// Returns [`AdminConfigError`] when `options` produces an invalid
/// [`AdminModel`] (for example, an unknown `display_timezone` or an extra
/// action whose name collides with a preset action).
pub fn manual_payout_admin<E>(
    upload_storage: Arc<dyn UploadStorage>,
    options: ManualPayoutAdminOptions<E>,
) -> Result<AdminModel, AdminConfigError>
where
    E: BaseManualPayoutModel,
    E::Model: IntoActiveModel<E::ActiveModel> + Send + Sync,
    E::ActiveModel: ActiveModelTrait<Entity = E> + ActiveModelBehavior + Send,
{
    let mut actions: Vec<AdminAction> = vec![make_mark_paid_action::<E>(options.hooks.clone())];
    if let Some(ledger) = options.ledger {
        actions.push(ledger.into_action(options.hooks));
    }
    actions.extend(options.actions);

    let mut readonly_fields: Vec<String> = FINANCIAL_FIELDS
        .iter()
        .map(|field| (*field).to_owned())
        .collect();
    readonly_fields.push("is_active".to_owned());

    let status_choices: Vec<(String, String)> = STATUS_LABELS
        .iter()
        .map(|(value, label)| ((*value).to_owned(), (*label).to_owned()))
        .collect();

    let upload_accept: IndexMap<String, Vec<String>> = IndexMap::from([(
        "receipt_key".to_owned(),
        RECEIPT_CONTENT_TYPES
            .iter()
            .map(|kind| (*kind).to_owned())
            .collect(),
    )]);

    AdminModel::new::<E>(AdminModelOptions {
        list_display: Some(
            [
                "correlation_id",
                "user_id",
                "amount_cents",
                "pix_key_type",
                "pix_key_masked",
                "status",
                "receipt_key",
                "completed_at",
                "created_at",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
        ),
        list_filter: vec!["status".to_owned()],
        search_fields: vec!["correlation_id".to_owned()],
        readonly_fields,
        choices: vec![("status".to_owned(), status_choices)],
        ordering: Some("-created_at".to_owned()),
        can_create: false,
        can_delete: false,
        can_toggle_active: false,
        actions,
        upload_fields: vec!["receipt_key".to_owned()],
        upload_storage: Some(upload_storage),
        upload_accept,
        validate_edit: Some(AdminEditValidator::new(receipt_locked)),
        readonly_fields_for: Some(AdminReadonlyFieldsFor::new(reason_locked)),
        audit_model: options.audit_model,
        display_timezone: options.display_timezone,
        verbose_name: Some(options.verbose_name),
        verbose_name_plural: Some(options.verbose_name_plural),
        ..AdminModelOptions::default()
    })
}
