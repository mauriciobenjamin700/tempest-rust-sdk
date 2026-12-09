# Carteira: saldo, extrato e saque Pix

`tempest_rust_sdk::wallet` é o porte de `tempest_fastapi_sdk.wallet` da
0.385.0: saldo em centavos inteiros, extrato (ledger), crédito com carência
e saque Pix.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1", features = ["sqlite", "api"] }
```

A aritmética e os schemas estão em todo build; tabela, ledger e serviço
pedem `db`; o router, também `api`.

## As decisões que dão errado do mesmo jeito em todo produto

- **Saldo lido na aplicação e escrito de volta perde crédito** sob
  concorrência. Todo movimento é um `UPDATE ... SET saldo = saldo + :delta`
  só, com o extrato na mesma transação.
- **Carência conferida antes do débito** deixa dois saques simultâneos
  levarem dinheiro retido. A carência entra no `WHERE` do débito.
- **Saque que falhou de forma ambígua mantém o débito.** Devolver poderia
  pagar duas vezes.
- **Dinheiro nunca é float.**

## Taxa e divisão em basis points

```rust
use tempest_rust_sdk::wallet::{OPENPIX_FEE_TIERS, openpix_fee_cents, split_net};

let fee = openpix_fee_cents(10_000, &OPENPIX_FEE_TIERS).unwrap();
assert_eq!(fee, 180);

let split = split_net(10_000, 1_000, fee, "producer", &[("affiliate", 3_333)]).unwrap();
assert_eq!(split.platform_cents, 1_000);
assert_eq!(split.shares["affiliate"], 2_939);
assert_eq!(split.shares["producer"], 5_881);
```

1 bp = 0,01 %. A plataforma leva os bp do **bruto**; a taxa sai em seguida;
cada participante leva os bp do **líquido**, arredondando para baixo; o
`residual_recipient` fica com o resto, então o arredondamento cai num
recebedor conhecido em vez de sumir.

## As tabelas

O saldo mora na linha do próprio usuário: `#[model(..., wallet_balance)]`
acrescenta `wallet_cents` (`BIGINT`, padrão `0`). Um model que já tem a
coluna com outro nome passa `WalletLedgerOptions { balance_attribute }`.
Cada movimento vira uma linha de `#[model(..., wallet_entry)]`.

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

!!! note "A chave estrangeira do extrato é `RESTRICT`"
    Declare a `Relation` de `user_id` para a tabela de usuários com
    `ON DELETE RESTRICT`: `CASCADE` apagaria o histórico de dinheiro junto
    com o usuário. Desative ou anonimize o usuário em vez de apagar.

## O ledger

`WalletLedger` é a camada de dados: recebe a conexão (ou a transação do
chamador, onde cada movimento vira um savepoint e comita junto com as
escritas dele).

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

- `credit`: soma ao saldo; `hold` diz quando o crédito fica sacável.
- `debit_available`: tira só do disponível; sem saldo, `409
  WALLET_INSUFFICIENT_BALANCE`.
- `reverse`: estorno que alcança também o retido; `None` quando o saldo já
  não cobre (perda da plataforma, para escalar).
- `balance`: total, retido, disponível e a próxima liberação.
- `statement`: o extrato paginado, do mais novo para o mais antigo.

`claim_once::<E, _>(conexão, id, "coluna")` carimba uma coluna de data só
se ela ainda for `NULL`: o guarda que faz uma liquidação rodar uma vez só,
mesmo com o webhook repetido.

## O saque

`WalletService::withdraw` debita **antes** de chamar o provedor
(`PayoutProvider`). Recusa definitiva (`PayoutError::Rejected`) devolve o
débito como `WITHDRAW_REFUND` e responde `502 WALLET_PAYOUT_REJECTED`.
Qualquer outra falha mantém o débito, loga para conciliação e responde
`502 WALLET_PAYOUT_UNCERTAIN`.

## O router

`make_wallet_router` monta, para o usuário autenticado,
`GET /api/wallet/balance`, `GET /api/wallet/statement` e
`POST /api/wallet/withdraw`. Nenhuma rota recebe chave Pix ou id de usuário
do corpo: o usuário vem de `current_user_id` e a chave vem de
`pix_destination` (o perfil). Uma rota que aceitasse qualquer um dos dois
deixaria alguém sacar da carteira de outro, ou para uma chave que o dono
nunca cadastrou.

## O que ficou diferente

- Os métodos do `WalletService` que só repassam ao ledger (`credit`,
  `balance`...) não existem: chame `service.ledger`.
- O `UPDATE ... RETURNING` vira `UPDATE` com guarda seguido de `SELECT` na
  mesma transação: o SeaORM recusa `RETURNING` em `UPDATE` no SQLite.
- O payout manual (`ManualPayoutProvider`, `ManualPayoutService`) chega
  numa fatia seguinte.

## Recapitulando

- Dinheiro em centavos inteiros, divisão em basis points.
- Todo movimento é um `UPDATE` com o extrato na mesma transação.
- O saque debita antes, devolve só na recusa definitiva.
