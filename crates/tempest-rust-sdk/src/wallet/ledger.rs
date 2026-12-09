//! The wallet ledger: atomic balance moves and their statement lines, the
//! port of `tempest_fastapi_sdk.wallet.ledger`.
//!
//! Every change is a single `UPDATE ... SET balance = balance + :delta`
//! with its guard in the `WHERE`, never a read followed by a write, and
//! lands in the
//! same transaction as its ledger line. That is what keeps two requests
//! crediting the same wallet at once from losing one of the credits, and
//! two withdrawals from paying the same balance twice.

use std::fmt;

use chrono::{DateTime, TimeDelta, Utc};
use sea_orm::sea_query::{Expr, ExprTrait, Func, Query, SelectStatement};
use sea_orm::{
    ActiveModelBehavior, ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection,
    DatabaseTransaction, DbErr, FromQueryResult, IntoActiveModel, QueryFilter, TransactionTrait,
};
use serde_json::json;
use uuid::Uuid;

use super::models::BaseWalletEntryModel;
use super::schemas::{WalletBalanceSchema, WalletEntryKindEnum, WalletEntrySchema};
use crate::db::model::{read_column, set_column};
use crate::db::repository::column_named;
use crate::db::{BaseRepository, Filters, PaginateOptions, TempestModel};
use crate::exceptions::{AppError, InsufficientBalanceException};
use crate::schemas::BasePaginationSchema;

/// Why a wallet operation did not run.
#[derive(Debug)]
pub enum WalletError {
    /// A refused argument: Python's `ValueError`, with its message. A
    /// `500` if it reaches a response.
    Invalid(String),
    /// No balance row has this user id: Python's `LookupError`. A `500` if
    /// it reaches a response.
    NoWallet(Uuid),
    /// An application error: the insufficient balance, a payout outcome,
    /// a database failure.
    App(AppError),
}

impl fmt::Display for WalletError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) => formatter.write_str(message),
            Self::NoWallet(user_id) => write!(formatter, "no wallet for user {user_id}"),
            Self::App(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for WalletError {}

impl From<AppError> for WalletError {
    fn from(error: AppError) -> Self {
        Self::App(error)
    }
}

impl From<DbErr> for WalletError {
    fn from(error: DbErr) -> Self {
        Self::App(error.into())
    }
}

impl From<WalletError> for AppError {
    /// The application error as it is; a refused argument or a missing
    /// wallet as a logged `500`, as an unhandled Python exception.
    fn from(error: WalletError) -> Self {
        match error {
            WalletError::App(error) => error,
            other => {
                tracing::error!(error = %other, "wallet operation failed");
                Self::default()
            }
        }
    }
}

#[cfg(feature = "api")]
impl axum::response::IntoResponse for WalletError {
    fn into_response(self) -> axum::response::Response {
        AppError::from(self).into_response()
    }
}

/// The keyword arguments of [`WalletLedger::new`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalletLedgerOptions {
    /// The balance column on the balance owner model. Default
    /// `"wallet_cents"`, the column of `#[model(wallet_balance)]`; an
    /// existing model passes its own (`"wallet"`).
    pub balance_attribute: String,
}

impl Default for WalletLedgerOptions {
    fn default() -> Self {
        Self {
            balance_attribute: "wallet_cents".to_owned(),
        }
    }
}

/// What a credit or a debit writes on its ledger line, besides the
/// amounts: Python's keyword arguments.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WalletMove {
    /// Statement text.
    pub description: String,
    /// What the movement refers to (`"order"`, `"payout"`).
    pub reference_type: Option<String>,
    /// The id of that reference, as text.
    pub reference_id: Option<String>,
}

/// Credit, debit, reverse and read wallets backed by a ledger:
/// `WalletLedger`.
///
/// Both repositories run on one connection, so a balance update and its
/// ledger line commit together or not at all. Each move opens a
/// transaction on it; on a caller's [`DatabaseTransaction`] that is a
/// savepoint, so the move commits or rolls back with the caller's own
/// writes, the re-entrant `transaction()` of Python.
pub struct WalletLedger<'c, U, W, C = DatabaseConnection>
where
    U: TempestModel,
    W: BaseWalletEntryModel,
{
    /// Repository of the model that holds the balance (usually the user).
    pub balances: BaseRepository<'c, U, C>,
    /// Repository of the ledger table.
    pub entries: BaseRepository<'c, W, C>,
    /// The balance column's name.
    pub balance_attribute: String,
    balance_column: U::Column,
}

impl<U: TempestModel, W: BaseWalletEntryModel, C> fmt::Debug for WalletLedger<'_, U, W, C> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WalletLedger")
            .field("balances", &U::MODEL_NAME)
            .field("entries", &W::MODEL_NAME)
            .field("balance_attribute", &self.balance_attribute)
            .finish_non_exhaustive()
    }
}

/// The ledger line of a stored row.
fn entry_schema<W: BaseWalletEntryModel>(row: &W::Model) -> Result<WalletEntrySchema, WalletError> {
    let missing = |name: &str| {
        WalletError::App(AppError::from(DbErr::Custom(format!(
            "{} has no readable column {name}",
            W::MODEL_NAME
        ))))
    };
    Ok(WalletEntrySchema {
        id: read_column::<W, Uuid>(row, "id").ok_or_else(|| missing("id"))?,
        user_id: read_column::<W, Uuid>(row, "user_id").ok_or_else(|| missing("user_id"))?,
        kind: read_column::<W, String>(row, "kind").ok_or_else(|| missing("kind"))?,
        amount_cents: read_column::<W, i64>(row, "amount_cents")
            .ok_or_else(|| missing("amount_cents"))?,
        balance_after_cents: read_column::<W, i64>(row, "balance_after_cents")
            .ok_or_else(|| missing("balance_after_cents"))?,
        available_at: read_column::<W, DateTime<Utc>>(row, "available_at")
            .ok_or_else(|| missing("available_at"))?,
        description: read_column::<W, String>(row, "description").unwrap_or_default(),
        reference_type: read_column::<W, String>(row, "reference_type"),
        reference_id: read_column::<W, String>(row, "reference_id"),
        created_at: read_column::<W, DateTime<Utc>>(row, "created_at")
            .ok_or_else(|| missing("created_at"))?,
    })
}

/// One `i64` column read back from a statement.
#[derive(FromQueryResult)]
struct Cents {
    cents: Option<i64>,
}

/// One timestamp read back from a statement.
#[derive(FromQueryResult)]
struct Moment {
    moment: Option<DateTime<Utc>>,
}

/// Refuse an amount at or below zero.
fn positive(amount_cents: i64) -> Result<(), WalletError> {
    if amount_cents <= 0 {
        return Err(WalletError::Invalid(
            "amount_cents must be positive".to_owned(),
        ));
    }
    Ok(())
}

impl<'c, U, W, C> WalletLedger<'c, U, W, C>
where
    U: TempestModel,
    U::Model: IntoActiveModel<U::ActiveModel> + Send + Sync,
    U::ActiveModel: ActiveModelTrait<Entity = U> + ActiveModelBehavior + Send,
    W: BaseWalletEntryModel,
    W::Model: IntoActiveModel<W::ActiveModel> + Send + Sync,
    W::ActiveModel: ActiveModelTrait<Entity = W> + ActiveModelBehavior + Send,
    C: ConnectionTrait + TransactionTrait<Transaction = DatabaseTransaction>,
{
    /// A ledger over `connection`, which both repositories share.
    ///
    /// # Errors
    ///
    /// [`WalletError::Invalid`] when the balance model has no
    /// `balance_attribute` column, with Python's message.
    pub fn new(connection: &'c C, options: WalletLedgerOptions) -> Result<Self, WalletError> {
        Self::build(
            BaseRepository::new(connection),
            BaseRepository::new(connection),
            options,
        )
    }

    /// A ledger that owns `connection` (a pool handle), for a service
    /// built per request.
    ///
    /// # Errors
    ///
    /// As [`new`](Self::new).
    pub fn owned(connection: C, options: WalletLedgerOptions) -> Result<Self, WalletError>
    where
        C: Clone,
    {
        Self::build(
            BaseRepository::owned(connection.clone()),
            BaseRepository::owned(connection),
            options,
        )
    }

    fn build(
        balances: BaseRepository<'c, U, C>,
        entries: BaseRepository<'c, W, C>,
        options: WalletLedgerOptions,
    ) -> Result<Self, WalletError> {
        let balance_column: U::Column =
            column_named::<U>(&options.balance_attribute).ok_or_else(|| {
                WalletError::Invalid(format!(
                    "{} has no attribute '{}'",
                    U::MODEL_NAME,
                    options.balance_attribute
                ))
            })?;
        Ok(Self {
            balances,
            entries,
            balance_attribute: options.balance_attribute,
            balance_column,
        })
    }

    /// Add `amount_cents` to a wallet and write the ledger line.
    ///
    /// `hold` is how long before the credit is withdrawable; zero releases
    /// it at once.
    ///
    /// # Errors
    ///
    /// [`WalletError::Invalid`] when `amount_cents` is not positive or
    /// `hold` is negative; [`WalletError::NoWallet`] when no balance row
    /// has `user_id`.
    pub async fn credit(
        &self,
        user_id: Uuid,
        amount_cents: i64,
        kind: &str,
        details: WalletMove,
        hold: TimeDelta,
    ) -> Result<WalletEntrySchema, WalletError> {
        positive(amount_cents)?;
        if hold < TimeDelta::zero() {
            return Err(WalletError::Invalid("hold must not be negative".to_owned()));
        }
        let transaction: DatabaseTransaction = self.entries.connection().begin().await?;
        let Some(balance_after) = self
            .apply(&transaction, user_id, amount_cents, None)
            .await?
        else {
            return Err(WalletError::NoWallet(user_id));
        };
        let now: DateTime<Utc> = Utc::now();
        let entry: WalletEntrySchema = self
            .write_entry(
                &transaction,
                user_id,
                kind,
                amount_cents,
                balance_after,
                now + hold,
                details,
            )
            .await?;
        transaction.commit().await?;
        Ok(entry)
    }

    /// Take `amount_cents` out of the withdrawable part of a wallet.
    ///
    /// The hold is enforced **inside** the `UPDATE`: the statement only
    /// matches when `balance - amount` stays at or above the sum of credits
    /// not yet released. Computing "available" first and then debiting
    /// lets two concurrent withdrawals both pass and drain held money.
    ///
    /// # Errors
    ///
    /// [`WalletError::Invalid`] when `amount_cents` is not positive; the
    /// [`InsufficientBalanceException`] when the available balance is
    /// smaller (or there is no wallet).
    pub async fn debit_available(
        &self,
        user_id: Uuid,
        amount_cents: i64,
        kind: &str,
        details: WalletMove,
    ) -> Result<WalletEntrySchema, WalletError> {
        positive(amount_cents)?;
        let transaction: DatabaseTransaction = self.entries.connection().begin().await?;
        let now: DateTime<Utc> = Utc::now();
        let floor: Expr = Expr::SubQuery(None, Box::new(Self::held_query(user_id, now).into()));
        let Some(balance_after) = self
            .apply(&transaction, user_id, -amount_cents, Some(floor))
            .await?
        else {
            return Err(AppError::from(InsufficientBalanceException::default()).into());
        };
        let entry: WalletEntrySchema = self
            .write_entry(
                &transaction,
                user_id,
                kind,
                -amount_cents,
                balance_after,
                now,
                details,
            )
            .await?;
        transaction.commit().await?;
        Ok(entry)
    }

    /// Take back a credit, held or not, if the balance still covers it.
    ///
    /// For a refund to the payer after the payee was credited: money on
    /// hold counts, it is exactly what a reversal reaches first. `None`
    /// when the balance no longer covers the amount (the payee already
    /// withdrew it): a loss for the platform, to escalate; nothing changed.
    ///
    /// # Errors
    ///
    /// [`WalletError::Invalid`] when `amount_cents` is not positive.
    pub async fn reverse(
        &self,
        user_id: Uuid,
        amount_cents: i64,
        details: WalletMove,
    ) -> Result<Option<WalletEntrySchema>, WalletError> {
        positive(amount_cents)?;
        let transaction: DatabaseTransaction = self.entries.connection().begin().await?;
        let Some(balance_after) = self
            .apply(&transaction, user_id, -amount_cents, Some(Expr::val(0_i64)))
            .await?
        else {
            return Ok(None);
        };
        let entry: WalletEntrySchema = self
            .write_entry(
                &transaction,
                user_id,
                WalletEntryKindEnum::Reversal.value(),
                -amount_cents,
                balance_after,
                Utc::now(),
                details,
            )
            .await?;
        transaction.commit().await?;
        Ok(Some(entry))
    }

    /// Split a wallet into held and available at `now` (default: the
    /// current time).
    ///
    /// # Errors
    ///
    /// [`WalletError::NoWallet`] when no balance row has `user_id`.
    pub async fn balance(
        &self,
        user_id: Uuid,
        now: Option<DateTime<Utc>>,
    ) -> Result<WalletBalanceSchema, WalletError> {
        let moment: DateTime<Utc> = now.unwrap_or_else(Utc::now);
        let connection: &C = self.entries.connection();
        let backend = connection.get_database_backend();
        let mut total_query: SelectStatement = Query::select();
        total_query
            .expr_as(Expr::col(self.balance_column), "cents")
            .from(U::default())
            .and_where(Expr::col(<U as TempestModel>::id_column()).eq(user_id));
        let total: i64 = Cents::find_by_statement(backend.build(&total_query))
            .one(connection)
            .await?
            .and_then(|row| row.cents)
            .ok_or(WalletError::NoWallet(user_id))?;
        let held: i64 = Cents::find_by_statement(backend.build(&Self::held_query(user_id, moment)))
            .one(connection)
            .await?
            .and_then(|row| row.cents)
            .unwrap_or(0);
        let mut release_query: SelectStatement = Query::select();
        release_query
            .expr_as(Func::min(Expr::col(W::available_at_column())), "moment")
            .from(W::default())
            .and_where(Expr::col(W::user_id_column()).eq(user_id))
            .and_where(Expr::col(W::amount_cents_column()).gt(0))
            .and_where(Expr::col(W::available_at_column()).gt(moment));
        let next_release_at: Option<DateTime<Utc>> =
            Moment::find_by_statement(backend.build(&release_query))
                .one(connection)
                .await?
                .and_then(|row| row.moment);
        let held_cents: i64 = Ord::min(held, total);
        Ok(WalletBalanceSchema {
            user_id,
            total_cents: total,
            held_cents,
            available_cents: total - held_cents,
            next_release_at,
        })
    }

    /// One page of a wallet's ledger, newest first.
    ///
    /// # Errors
    ///
    /// The repository's pagination errors.
    pub async fn statement(
        &self,
        user_id: Uuid,
        page: i64,
        page_size: i64,
    ) -> Result<BasePaginationSchema<WalletEntrySchema>, WalletError> {
        let mut filters: Filters = Filters::new();
        filters.insert("user_id".to_owned(), json!(user_id.to_string()));
        let result = self
            .entries
            .paginate(
                &filters,
                PaginateOptions {
                    order_by: None,
                    page,
                    page_size,
                    ascending: false,
                    where_: None,
                },
            )
            .await?;
        Ok(BasePaginationSchema {
            items: result
                .items
                .iter()
                .map(entry_schema::<W>)
                .collect::<Result<Vec<WalletEntrySchema>, WalletError>>()?,
            total: result.total,
            page: result.page,
            page_size: result.page_size,
            pages: result.pages,
        })
    }

    /// The cents of `user_id` not yet released at `now`: `0` when nothing
    /// is held. Executed alone, or as the floor of a debit.
    fn held_query(user_id: Uuid, now: DateTime<Utc>) -> SelectStatement {
        let mut query: SelectStatement = Query::select();
        query
            .expr_as(
                Func::coalesce([
                    Func::sum(Expr::col(W::amount_cents_column())).into(),
                    Expr::val(0_i64),
                ]),
                "cents",
            )
            .from(W::default())
            .and_where(Expr::col(W::user_id_column()).eq(user_id))
            .and_where(Expr::col(W::amount_cents_column()).gt(0))
            .and_where(Expr::col(W::available_at_column()).gt(now));
        query
    }

    /// Move a balance by `delta_cents` in one conditional `UPDATE`, then
    /// read the new balance in the same transaction: the new balance, or
    /// `None` when no row matched (unknown user, or the floor would be
    /// crossed). The `UPDATE` holds the row until the commit, so the read
    /// sees this move's value, as Python's `RETURNING` does; SeaORM
    /// refuses `UPDATE ... RETURNING` on SQLite. Stamps `updated_at`, as
    /// SQLAlchemy's `onupdate` does on a Core update.
    async fn apply(
        &self,
        transaction: &DatabaseTransaction,
        user_id: Uuid,
        delta_cents: i64,
        floor: Option<Expr>,
    ) -> Result<Option<i64>, WalletError> {
        let column: U::Column = self.balance_column;
        let mut update = U::update_many()
            .col_expr(column, Expr::col(column).add(delta_cents))
            .col_expr(
                <U as TempestModel>::updated_at_column(),
                Expr::val(Utc::now()),
            )
            .filter(<U as TempestModel>::id_column().eq(user_id));
        if let Some(floor) = floor {
            update = update.filter(Expr::col(column).add(delta_cents).gte(floor));
        }
        if update.exec(transaction).await?.rows_affected == 0 {
            return Ok(None);
        }
        let mut query: SelectStatement = Query::select();
        query
            .expr_as(Expr::col(column), "cents")
            .from(U::default())
            .and_where(Expr::col(<U as TempestModel>::id_column()).eq(user_id));
        Ok(
            Cents::find_by_statement(transaction.get_database_backend().build(&query))
                .one(transaction)
                .await?
                .and_then(|row| row.cents),
        )
    }

    /// Insert a ledger line inside the move's transaction.
    #[expect(clippy::too_many_arguments, reason = "one per ledger column")]
    async fn write_entry(
        &self,
        transaction: &DatabaseTransaction,
        user_id: Uuid,
        kind: &str,
        amount_cents: i64,
        balance_after_cents: i64,
        available_at: DateTime<Utc>,
        details: WalletMove,
    ) -> Result<WalletEntrySchema, WalletError> {
        let mut row: W::ActiveModel = W::ActiveModel::default();
        set_column::<W, _>(&mut row, "user_id", user_id);
        set_column::<W, _>(&mut row, "kind", kind.to_owned());
        set_column::<W, _>(&mut row, "amount_cents", amount_cents);
        set_column::<W, _>(&mut row, "balance_after_cents", balance_after_cents);
        set_column::<W, _>(&mut row, "available_at", available_at);
        set_column::<W, _>(&mut row, "description", details.description);
        set_column::<W, _>(&mut row, "reference_type", details.reference_type);
        set_column::<W, _>(&mut row, "reference_id", details.reference_id);
        let stored: W::Model = BaseRepository::<W, DatabaseTransaction>::new(transaction)
            .add(row)
            .await?;
        entry_schema::<W>(&stored)
    }
}
