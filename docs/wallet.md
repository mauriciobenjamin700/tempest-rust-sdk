# Carteira: saldo, extrato e saque Pix

`tempest_rust_sdk::wallet` é o porte de `tempest_fastapi_sdk.wallet` da
1.0.0: saldo em centavos inteiros, extrato (ledger), crédito com carência
e saque Pix.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.2", features = ["sqlite", "api"] }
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

## O payout manual

Quando o provedor não tem saque automático liberado para a conta,
`ManualPayoutProvider` cumpre o mesmo `PayoutProvider` mandando e-mail aos
administradores com o Pix a fazer à mão. O saque continua debitando antes;
o resultado é sempre `pending` com `provider_status = "manual_review"`.

Com uma conexão, cada pedido também vira uma linha `pending` de
`#[model(..., manual_payout)]` **antes** do e-mail, com a chave mascarada
(`mask_pix_key`). Linha que não grava recusa o saque sem mandar e-mail;
e-mail que não entrega (`EmailDeliveryException`,
`IntegrationDisabledException`) marca a linha `canceled` e devolve o
débito; qualquer outra falha mantém o débito (`502
WALLET_PAYOUT_UNCERTAIN`).

`ManualPayoutService` fecha a linha: `mark_paid` (`completed`, com o
end-to-end id e quem pagou) ou `reject` (`rejected` e o estorno
`WITHDRAW_REFUND` na carteira). As duas saem de `pending` com um `UPDATE`
condicional: dois administradores agindo juntos movem a linha uma vez, e o
segundo recebe `409 WALLET_MANUAL_PAYOUT_NOT_PENDING`.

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
`on_rejected`) roda na transação de cada transição: o que o hook grava
comita junto, e um `Err` desfaz a transição inteira.

## O router

`make_wallet_router` monta, para o usuário autenticado,
`GET /api/wallet/balance`, `GET /api/wallet/statement` e
`POST /api/wallet/withdraw`. Nenhuma rota recebe chave Pix ou id de usuário
do corpo: o usuário vem de `current_user_id` e a chave vem de
`pix_destination` (o perfil). Uma rota que aceitasse qualquer um dos dois
deixaria alguém sacar da carteira de outro, ou para uma chave que o dono
nunca cadastrou.

## No painel admin

Com a feature `admin`, `manual_payout_admin::<Payout>(storage, options)`
registra a tabela de saques com tudo pronto: filtro por `status`
(`STATUS_LABELS`), busca por `correlation_id`, colunas financeiras e
`is_active` somente leitura, upload somente PDF em `receipt_key` bloqueado
após a finalização, `rejection_reason` bloqueado fora de `pending`, e as
ações "Marcar como pago" (`make_mark_paid_action`) e "Recusar e devolver"
(`make_reject_action`, quando `ManualPayoutAdminOptions::ledger` é
informado). Cada linha selecionada passa pelo `ManualPayoutService` num
savepoint próprio: uma linha recusada ou com erro não desfaz as outras.

- "Marcar como pago" exige comprovante (`require_receipt`); quem marcou vai
  para `completed_by` (o id do principal do painel).
- "Recusar e devolver" usa o motivo que o operador escreveu em
  `rejection_reason`; linha sem motivo fica de fora.
- O flash diz quantas linhas mudaram e, em `error`, as que ficaram de fora
  por grupo: sem comprovante (ou sem motivo), já finalizados, falharam.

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

## O que ficou diferente

- Os métodos do `WalletService` que só repassam ao ledger (`credit`,
  `balance`...) não existem: chame `service.ledger`.
- O `UPDATE ... RETURNING` vira `UPDATE` com guarda seguido de `SELECT` na
  mesma transação: o SeaORM recusa `RETURNING` em `UPDATE` no SQLite.
- `ManualPayoutService::reject` recebe os tipos da carteira
  (`reject::<User, Entry>`) e monta o ledger sobre a própria transação: o
  estorno e a mudança de status não têm como comitar separados.
- No painel admin, `make_reject_action` recebe os tipos da carteira e as
  opções do ledger (D82), e `manual_payout_admin` recebe o ledger opcional
  via `ManualPayoutLedger::new::<User, Entry>(...)` no lugar do
  `ledger_factory` do Python (D106).

## Recapitulando

- Dinheiro em centavos inteiros, divisão em basis points.
- Todo movimento é um `UPDATE` com o extrato na mesma transação.
- O saque debita antes, devolve só na recusa definitiva.
- O payout manual grava a linha antes do e-mail e fecha com um `UPDATE`
  condicional.
