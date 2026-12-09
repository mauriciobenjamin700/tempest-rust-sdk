//! Wallet orchestration: the Pix withdrawal over a [`WalletLedger`], and
//! [`claim_once`]. The port of `tempest_fastapi_sdk.wallet.service`.

use std::fmt;

use chrono::{TimeDelta, Utc};
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelBehavior, ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection,
    DatabaseTransaction, DbErr, IntoActiveModel, QueryFilter, TransactionTrait,
};
use uuid::Uuid;

use super::ledger::{WalletError, WalletLedger, WalletMove};
use super::models::BaseWalletEntryModel;
use super::schemas::{WalletEntryKindEnum, WalletEntrySchema, WithdrawalSchema};
use crate::db::TempestModel;
use crate::db::repository::column_named;
use crate::exceptions::{AppError, InsufficientBalanceException, PayoutUncertainException};
use crate::integrations::payment::{PayoutError, PayoutProvider, PayoutRequest, PayoutResult};
use crate::pix::PixKeyType;

/// `reference_type` of the ledger lines a withdrawal writes.
pub const PAYOUT_REFERENCE_TYPE: &str = "payout";

/// Stamp `column` with now, only if it is still `NULL`: the guard that
/// makes a settlement run once.
///
/// `UPDATE ... WHERE id = :id AND column IS NULL`. Two concurrent callers
/// (a webhook retry and a manual confirmation) both issue it; only one
/// finds the column still empty. The loser gets `false` and must not
/// repeat the effects. It does not commit: run it on the transaction of
/// the effects it guards, so a failure in those rolls the claim back too.
///
/// # Errors
///
/// [`DbErr::Custom`] when `E` has no column `column`, and the database
/// errors of the update.
pub async fn claim_once<E, C>(connection: &C, row_id: Uuid, column: &str) -> Result<bool, DbErr>
where
    E: TempestModel,
    C: ConnectionTrait,
{
    let claim: E::Column = column_named::<E>(column)
        .ok_or_else(|| DbErr::Custom(format!("{} has no attribute '{column}'", E::MODEL_NAME)))?;
    let result = E::update_many()
        .col_expr(claim, Expr::val(Utc::now()))
        .filter(<E as TempestModel>::id_column().eq(row_id))
        .filter(claim.is_null())
        .exec(connection)
        .await?;
    Ok(result.rows_affected == 1)
}

/// The destination and options of [`WalletService::withdraw`]: Python's
/// keyword arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WithdrawOptions {
    /// Destination key: read it from the owner's profile, never from the
    /// request body.
    pub pix_key: String,
    /// Kind of key.
    pub pix_key_type: PixKeyType,
    /// Amount to withdraw; `None` takes the whole available balance.
    pub amount_cents: Option<i64>,
    /// Id for the provider; a UUID is generated when `None`.
    pub correlation_id: Option<String>,
    /// Statement text, also sent as the comment. Default `"Saque Pix"`.
    pub description: String,
}

impl WithdrawOptions {
    /// A withdrawal of the whole available balance to `pix_key`.
    #[must_use]
    pub fn to(pix_key: impl Into<String>, pix_key_type: PixKeyType) -> Self {
        Self {
            pix_key: pix_key.into(),
            pix_key_type,
            amount_cents: None,
            correlation_id: None,
            description: "Saque Pix".to_owned(),
        }
    }
}

/// Withdraw wallets to Pix: `WalletService`.
///
/// The balance moves belong to [`ledger`](Self::ledger). A service of the
/// project that has to credit or debit inside its own transaction receives
/// the [`WalletLedger`], not this type; this is what the wallet router and
/// a withdrawal use. Python's delegating methods (`credit`, `balance`...)
/// are the ledger's own: call them on `service.ledger`.
pub struct WalletService<'c, U, W, C = DatabaseConnection>
where
    U: TempestModel,
    W: BaseWalletEntryModel,
{
    /// The data layer the moves go through.
    pub ledger: WalletLedger<'c, U, W, C>,
}

impl<U: TempestModel, W: BaseWalletEntryModel, C> fmt::Debug for WalletService<'_, U, W, C> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WalletService")
            .field("ledger", &self.ledger)
            .finish()
    }
}

impl<'c, U, W, C> WalletService<'c, U, W, C>
where
    U: TempestModel,
    U::Model: IntoActiveModel<U::ActiveModel> + Send + Sync,
    U::ActiveModel: ActiveModelTrait<Entity = U> + ActiveModelBehavior + Send,
    W: BaseWalletEntryModel,
    W::Model: IntoActiveModel<W::ActiveModel> + Send + Sync,
    W::ActiveModel: ActiveModelTrait<Entity = W> + ActiveModelBehavior + Send,
    C: ConnectionTrait + TransactionTrait<Transaction = DatabaseTransaction>,
{
    /// A service over `ledger`.
    #[must_use]
    pub const fn new(ledger: WalletLedger<'c, U, W, C>) -> Self {
        Self { ledger }
    }

    /// Pay a wallet out to a Pix key: debit first, then transfer.
    ///
    /// The order is the safety property. The debit commits before the
    /// provider is called, so a second withdrawal racing this one sees the
    /// reduced balance. Then:
    ///
    /// - the provider refuses ([`PayoutError::Rejected`]): the debit is
    ///   given back as a `WITHDRAW_REFUND` line and the refusal is the
    ///   answer;
    /// - anything else goes wrong: the outcome is unknown, so the debit is
    ///   **kept**, the case is logged at `error` with the correlation id,
    ///   and the answer is [`PayoutUncertainException`]. Giving the money
    ///   back here could pay it twice.
    ///
    /// # Errors
    ///
    /// [`InsufficientBalanceException`] when nothing (or not enough) is
    /// available; the provider's `PayoutRejectedException`; the
    /// [`PayoutUncertainException`]; the ledger's errors.
    pub async fn withdraw(
        &self,
        user_id: Uuid,
        payout: &dyn PayoutProvider,
        options: WithdrawOptions,
    ) -> Result<WithdrawalSchema, WalletError> {
        let amount_cents: i64 = match options.amount_cents {
            Some(amount) => amount,
            None => self.ledger.balance(user_id, None).await?.available_cents,
        };
        if amount_cents <= 0 {
            return Err(AppError::from(InsufficientBalanceException::default()).into());
        }
        let correlation: String = options
            .correlation_id
            .clone()
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        let reference = || WalletMove {
            description: options.description.clone(),
            reference_type: Some(PAYOUT_REFERENCE_TYPE.to_owned()),
            reference_id: Some(correlation.clone()),
        };
        let entry: WalletEntrySchema = self
            .ledger
            .debit_available(
                user_id,
                amount_cents,
                WalletEntryKindEnum::Withdraw.value(),
                reference(),
            )
            .await?;
        let request: PayoutRequest = PayoutRequest {
            amount_cents,
            pix_key: options.pix_key.clone(),
            pix_key_type: options.pix_key_type,
            correlation_id: correlation.clone(),
            comment: Some(options.description.clone()),
            payee_id: Some(user_id.to_string()),
        };
        let result: PayoutResult = match payout.transfer_to_pix_key(&request).await {
            Ok(result) => result,
            Err(PayoutError::Rejected(rejected)) => {
                self.ledger
                    .credit(
                        user_id,
                        amount_cents,
                        WalletEntryKindEnum::WithdrawRefund.value(),
                        WalletMove {
                            description: format!("Estorno: {}", options.description),
                            ..reference()
                        },
                        TimeDelta::zero(),
                    )
                    .await?;
                return Err(AppError::from(rejected).into());
            }
            Err(PayoutError::Failed(error)) => {
                tracing::error!(
                    user = %user_id,
                    amount_cents,
                    correlation_id = %correlation,
                    error = %error,
                    "Payout outcome unknown; debit kept for reconciliation"
                );
                return Err(AppError::from(PayoutUncertainException::default()).into());
            }
        };
        Ok(WithdrawalSchema {
            entry,
            payout: result,
        })
    }
}
