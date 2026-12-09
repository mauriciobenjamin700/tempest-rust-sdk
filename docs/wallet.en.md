# Wallet: balance, statement and Pix withdrawal

`tempest_rust_sdk::wallet` ports `tempest_fastapi_sdk.wallet` from 0.385.0:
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

## The router

`make_wallet_router` mounts, for the authenticated user,
`GET /api/wallet/balance`, `GET /api/wallet/statement` and
`POST /api/wallet/withdraw`. No route takes a Pix key or a user id from the
body: the user comes from `current_user_id` and the key from
`pix_destination` (the profile). A route that accepted either would let
someone withdraw from another's wallet, or to a key the owner never
registered.

## What differs

- The `WalletService` methods that only forward to the ledger (`credit`,
  `balance`...) do not exist: call `service.ledger`.
- `UPDATE ... RETURNING` becomes a guarded `UPDATE` followed by a `SELECT`
  in the same transaction: SeaORM refuses `RETURNING` on an `UPDATE` in
  SQLite.
- The manual payout (`ManualPayoutProvider`, `ManualPayoutService`) arrives
  in a later slice.

## Recap

- Money in integer cents, splits in basis points.
- Every move is one `UPDATE` with its ledger line in the same transaction.
- A withdrawal debits first and gives back only on a definitive refusal.
