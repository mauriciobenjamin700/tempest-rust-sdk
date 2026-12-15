# Wallet: balance, statement and Pix withdrawal

`tempest_rust_sdk::wallet` ports `tempest_fastapi_sdk.wallet` from 1.0.0:
a balance in integer cents, a statement (the ledger), credits on hold and
Pix withdrawals.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1", features = ["sqlite", "api"] }
```

The arithmetic and the schemas are in every build; the tables, the ledger
and the service need `db`; the router needs `api` too.

## The decisions that go wrong the same way in every product

- **A balance read in the application and written back loses credits**
  under concurrency. Every move is a single
  `UPDATE ... SET balance = balance + :delta`, with its ledger line in the
  same transaction.
- **A hold checked before the debit** lets two concurrent withdrawals
  drain held money. The hold is part of the debit's `WHERE`.
- **A withdrawal that failed ambiguously keeps its debit.** Giving it back
  could pay twice.
- **Money is never a float.**

## Fees and splits in basis points

```rust
use tempest_rust_sdk::wallet::{OPENPIX_FEE_TIERS, openpix_fee_cents, split_net};

let fee = openpix_fee_cents(10_000, &OPENPIX_FEE_TIERS).unwrap();
assert_eq!(fee, 180);

let split = split_net(10_000, 1_000, fee, "producer", &[("affiliate", 3_333)]).unwrap();
assert_eq!(split.platform_cents, 1_000);
assert_eq!(split.shares["affiliate"], 2_939);
assert_eq!(split.shares["producer"], 5_881);
```

1 bp = 0.01 %. The platform takes its bp of the **gross** total; the fee
comes off next; each payee takes its bp of the **net**, rounded down; the
`residual_recipient` keeps the rest, so the rounding lands on a known payee
instead of disappearing.

## The tables

The balance lives on the user's own row: `#[model(..., wallet_balance)]`
adds `wallet_cents` (`BIGINT`, default `0`). A model that already has the
column under another name passes `WalletLedgerOptions { balance_attribute }`.
Each move becomes a row of `#[model(..., wallet_entry)]`.

```rust
mod user {
    use sea_orm::entity::prelude::*;
    use tempest_rust_sdk::db::model;

    #[model(name = "UserModel", user, wallet_balance)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "users")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod entry {
    use sea_orm::entity::prelude::*;
    use tempest_rust_sdk::db::model;

    #[model(name = "WalletEntryModel", wallet_entry)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "wallet_entries")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}
```

!!! note "The ledger's foreign key is `RESTRICT`"
    Declare the `user_id` `Relation` to the user table with
    `ON DELETE RESTRICT`: `CASCADE` would erase the money history with the
    user. Deactivate or anonymize the user instead of deleting it.

## The ledger

`WalletLedger` is the data layer: it takes the connection (or the caller's
transaction, where each move becomes a savepoint and commits with the
caller's own writes).

```rust
# mod user {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "UserModel", user, wallet_balance)]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "users")]
#     pub struct Model {}
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
# mod entry {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "WalletEntryModel", wallet_entry)]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "wallet_entries")]
#     pub struct Model {}
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
use chrono::TimeDelta;
use sea_orm::DatabaseConnection;
use tempest_rust_sdk::wallet::{WalletError, WalletLedger, WalletLedgerOptions, WalletMove};
use uuid::Uuid;

async fn settle(db: &DatabaseConnection, driver: Uuid, order: Uuid) -> Result<(), WalletError> {
    let ledger = WalletLedger::<user::Entity, entry::Entity>::new(db, WalletLedgerOptions::default())?;
    ledger
        .credit(
            driver,
            4_500,
            "SALE",
            WalletMove {
                description: "Corrida".to_owned(),
                reference_type: Some("order".to_owned()),
                reference_id: Some(order.to_string()),
            },
            TimeDelta::days(7),
        )
        .await?;
    Ok(())
}
```

- `credit`: adds to the balance; `hold` says when the credit becomes
  withdrawable.
- `debit_available`: takes only from the available part; without it,
  `409 WALLET_INSUFFICIENT_BALANCE`.
- `reverse`: a take-back that also reaches held money; `None` when the
  balance no longer covers it (a loss for the platform, to escalate).
- `balance`: total, held, available and the next release.
- `statement`: the paginated ledger, newest first.

`claim_once::<E, _>(connection, id, "column")` stamps a date column only
if it is still `NULL`: the guard that makes a settlement run once, even
when the webhook is retried.

## The withdrawal

`WalletService::withdraw` debits **before** calling the provider
(`PayoutProvider`). A definitive refusal (`PayoutError::Rejected`) gives
the debit back as `WITHDRAW_REFUND` and answers
`502 WALLET_PAYOUT_REJECTED`. Any other failure keeps the debit, logs it
for reconciliation and answers `502 WALLET_PAYOUT_UNCERTAIN`.

## The manual payout

When the provider has no automated payout enabled for the account,
`ManualPayoutProvider` fulfils the same `PayoutProvider` by e-mailing the
administrators the Pix to send by hand. The withdrawal still debits first;
the result is always `pending` with `provider_status = "manual_review"`.

With a connection, each request is also a `pending` row of
`#[model(..., manual_payout)]` written **before** the e-mail, with the key
masked (`mask_pix_key`). A row that cannot be written refuses the
withdrawal with no e-mail; an e-mail that is not delivered
(`EmailDeliveryException`, `IntegrationDisabledException`) turns the row
`canceled` and gives the debit back; any other failure keeps the debit
(`502 WALLET_PAYOUT_UNCERTAIN`).

`ManualPayoutService` settles the row: `mark_paid` (`completed`, with the
end-to-end id and who paid) or `reject` (`rejected`, and the
`WITHDRAW_REFUND` line in the wallet). Both leave `pending` with one
conditional `UPDATE`: two administrators acting at once move the row once,
and the second gets `409 WALLET_MANUAL_PAYOUT_NOT_PENDING`.

```rust
# mod user {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "UserModel", user, wallet_balance)]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "users")]
#     pub struct Model {}
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
# mod entry {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "WalletEntryModel", wallet_entry)]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "wallet_entries")]
#     pub struct Model {}
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
mod payout {
    use sea_orm::entity::prelude::*;
    use tempest_rust_sdk::db::model;

    #[model(name = "ManualPayoutModel", manual_payout)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "manual_payouts")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

use std::sync::Arc;

use sea_orm::DatabaseConnection;
use tempest_rust_sdk::alerts::AdminMailer;
use tempest_rust_sdk::db::BaseRepository;
use tempest_rust_sdk::wallet::{
    ManualPayoutProvider, ManualPayoutProviderOptions, ManualPayoutService,
    ManualPayoutServiceOptions, MarkPaidOptions, WalletError,
};
use uuid::Uuid;

fn provider(
    mailer: Arc<dyn AdminMailer>,
    db: &DatabaseConnection,
) -> Result<ManualPayoutProvider<payout::Entity>, WalletError> {
    ManualPayoutProvider::new(
        mailer,
        ["financeiro@example.com"],
        Some(db.clone()),
        ManualPayoutProviderOptions {
            record_url: Some("https://api.example.com/admin/m/manual_payouts/{id}".to_owned()),
            ..ManualPayoutProviderOptions::default()
        },
    )
}

async fn settle(db: &DatabaseConnection, paid: Uuid, refused: Uuid) -> Result<(), WalletError> {
    let service = ManualPayoutService::new(
        BaseRepository::<payout::Entity>::new(db),
        ManualPayoutServiceOptions::default(),
    );
    service
        .mark_paid(
            paid,
            MarkPaidOptions {
                end_to_end_id: Some("E123".to_owned()),
                actor: Some("admin-1".to_owned()),
                require_receipt: false,
            },
        )
        .await?;
    service
        .reject::<user::Entity, entry::Entity>(refused, "chave inválida", Some("admin-1".to_owned()))
        .await?;
    Ok(())
}
```

`ManualPayoutHooks` (`on_requested`, `on_canceled`, `on_paid`,
`on_rejected`) runs in each transition's transaction: what the hook writes
commits with it, and an `Err` rolls the whole transition back.

## The router

`make_wallet_router` mounts, for the authenticated user,
`GET /api/wallet/balance`, `GET /api/wallet/statement` and
`POST /api/wallet/withdraw`. No route takes a Pix key or a user id from the
body: the user comes from `current_user_id` and the key from
`pix_destination` (the profile). A route that accepted either would let
someone withdraw from another's wallet, or to a key the owner never
registered.

## In the admin panel

With the `admin` feature, `manual_payout_admin::<Payout>(storage, options)`
registers the payout table ready to use: `status` select filter
(`STATUS_LABELS`), search by `correlation_id`, read-only financial columns
and `is_active`, PDF-only `receipt_key` uploads locked once the row leaves
`pending`, `rejection_reason` locked on final rows, and the "Marcar como
pago" (`make_mark_paid_action`) and "Recusar e devolver"
(`make_reject_action`, when `ManualPayoutAdminOptions::ledger` is set)
actions. Each selected row goes through `ManualPayoutService` in its own
savepoint: a refused or failed row never undoes the others.

- "Marcar como pago" needs a receipt (`require_receipt`); who marked it
  goes to `completed_by` (the panel principal's id).
- "Recusar e devolver" uses the reason the operator wrote in
  `rejection_reason`; a row without one is left alone.
- The flash says how many rows moved and, as `error`, the ones left alone
  by group: no receipt (or no reason), already final, failed.

```rust
use std::sync::Arc;

mod user {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "User", wallet_balance)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "users")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod entry {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "WalletEntry", wallet_entry)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "wallet_entries")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod payout {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ManualPayout", manual_payout)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "manual_payouts")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

use tempest_rust_sdk::admin::{
    LocalUploadStorage, MARK_PAID_ACTION, ManualPayoutAdminOptions, ManualPayoutLedger,
    REJECT_ACTION, manual_payout_admin,
};
use tempest_rust_sdk::wallet::WalletLedgerOptions;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("tempest-wallet-doc-{}", uuid::Uuid::new_v4()));
    let storage = Arc::new(LocalUploadStorage::new(&dir)?);
    let payouts = manual_payout_admin::<payout::Entity>(
        storage,
        ManualPayoutAdminOptions {
            ledger: Some(ManualPayoutLedger::new::<user::Entity, entry::Entity>(
                WalletLedgerOptions::default(),
            )),
            ..ManualPayoutAdminOptions::default()
        },
    )?;
    assert!(payouts.get_action(MARK_PAID_ACTION).is_some());
    assert!(payouts.get_action(REJECT_ACTION).is_some());
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}
```

## What differs

- The `WalletService` methods that only forward to the ledger (`credit`,
  `balance`...) do not exist: call `service.ledger`.
- `UPDATE ... RETURNING` becomes a guarded `UPDATE` followed by a `SELECT`
  in the same transaction: SeaORM refuses `RETURNING` on an `UPDATE` in
  SQLite.
- `ManualPayoutService::reject` takes the wallet's types
  (`reject::<User, Entry>`) and builds the ledger on its own transaction:
  the refund and the status change cannot commit apart.
- In the admin panel, `make_reject_action` takes the wallet's types and
  ledger options (D82), and `manual_payout_admin` takes the optional
  ledger via `ManualPayoutLedger::new::<User, Entry>(...)` instead of
  Python's `ledger_factory` (D106).

## Recap

- Money in integer cents, splits in basis points.
- Every move is one `UPDATE` with its ledger line in the same transaction.
- A withdrawal debits first and gives back only on a definitive refusal.
- The manual payout writes its row before the e-mail and settles with one
  conditional `UPDATE`.
