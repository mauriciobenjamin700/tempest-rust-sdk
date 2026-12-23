# Mercado Pago: Pix e cartão pelo contrato

Os adapters ligam o Mercado Pago ao [contrato de pagamento](payment.md): o seu
código cobra com `PixProvider` e `CardProvider`, sem conhecer a API de Orders.
Em desenvolvimento, os mesmos adapters rodam sobre um simulador em memória.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.3", features = ["mercado-pago", "api"] }

[features]
simulate = ["tempest-rust-sdk/testing"]
```

`api` monta a rota do webhook. `testing` traz o simulador: deixe-o atrás de uma
feature sua, como a `simulate` acima, e o build de produção nem o compila. Em
desenvolvimento, `cargo run --features simulate`.

## 1. Um pagamento inteiro, sem conta no Mercado Pago

```rust
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use tempest_rust_sdk::integrations::payment::adapters::{
    MercadoPagoOrderDelivery, MercadoPagoPixProvider, MercadoPagoProviderForOptions,
    MercadoPagoRouterOptions, MercadoPagoSimulationSource, make_mercado_pago_router,
    mercado_pago_provider_for,
};
use tempest_rust_sdk::integrations::payment::{
    PaymentStatusEnum, PixChargeRequest, PixConfirmationOutcomeEnum, PixPayer, PixProvider,
    confirm_pix_payment,
};
use tempest_rust_sdk::settings::{
    AppEnvironment, BaseAppSettings, MercadoPagoSettings, SettingsSources,
};
use tower::ServiceExt;

# tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
let settings = MercadoPagoSettings::load_from(
    SettingsSources::new().with_env("MERCADOPAGO_WEBHOOK_SECRET", "segredo-local"),
)
.unwrap();
let environment = Some(AppEnvironment::Development);

let provider: MercadoPagoPixProvider = mercado_pago_provider_for(
    Some(&settings),
    MercadoPagoProviderForOptions {
        simulate: true,
        environment,
        ..MercadoPagoProviderForOptions::default()
    },
)
.unwrap();

let app: Router = make_mercado_pago_router(
    Arc::new(provider.clone()),
    Arc::new(|delivery: MercadoPagoOrderDelivery| {
        Box::pin(async move {
            println!("{:?}", delivery.order_status());
            Ok(())
        })
    }),
    MercadoPagoRouterOptions {
        settings: Some(settings),
        environment,
        simulation: Some(MercadoPagoSimulationSource::Provider),
        ..MercadoPagoRouterOptions::default()
    },
)
.unwrap();

let mut request = PixChargeRequest::new(1990, "pedido-1").unwrap();
request.payer = Some(PixPayer {
    email: Some("comprador@example.com".to_owned()),
    ..PixPayer::default()
});
let charge = provider.create_pix_charge(&request).await.unwrap();
assert_eq!(charge.status, PaymentStatusEnum::Pending);

let pay = Request::post("/dev/mercado-pago/orders/pedido-1/pay")
    .body(Body::empty())
    .unwrap();
assert_eq!(app.oneshot(pay).await.unwrap().status(), 200);

let id = &charge.provider_charge_id;
let paid = confirm_pix_payment(&provider, id, "pedido-1", 1990).await.unwrap();
assert_eq!(paid.outcome, PixConfirmationOutcomeEnum::Paid);
# });
```

O `POST .../pay` move o pedido no simulador, assina a notificação e a entrega
na sua rota `/webhooks/mercado-pago`, que confere a assinatura e relê o pedido.
É o caminho de produção, menos o Mercado Pago.

Em produção, tire o `simulate` e o `simulation` (com
`#[cfg(feature = "simulate")]`, na mesma função). O resto do código não muda:

```rust
use tempest_rust_sdk::integrations::payment::adapters::{
    MercadoPagoCardProvider, MercadoPagoPixProvider, MercadoPagoProviderForOptions,
    mercado_pago_provider_for,
};
use tempest_rust_sdk::settings::{BaseAppSettings, MercadoPagoSettings, SettingsSources};

let settings = MercadoPagoSettings::load_from(
    SettingsSources::new().with_env("MERCADOPAGO_ACCESS_TOKEN", "TEST-token"),
)
.unwrap();
let options = MercadoPagoProviderForOptions::default;
let pix: MercadoPagoPixProvider = mercado_pago_provider_for(Some(&settings), options()).unwrap();
let card: MercadoPagoCardProvider = mercado_pago_provider_for(Some(&settings), options()).unwrap();
# let _ = (pix, card);
```

Sem `settings` (`None`), as variáveis `MERCADOPAGO_*` vêm do ambiente e do
`.env`.

## 2. Recusa não é dúvida

Toda chamada que move dinheiro termina de um destes jeitos:

| Resultado | O que aconteceu | O que fazer |
| --- | --- | --- |
| `Ok` | A resposta foi lida. | Seguir o `status`. |
| `PaymentError::Status` | O provedor recusou. Nada mudou. | Mostrar o erro. |
| `PaymentError::Failed` | **Ninguém sabe.** | Ler o pedido antes de agir. |

`Failed` cobre timeout, conexão perdida, `2xx` ilegível, `408`, `425`, `429`,
`5xx` e um `409` que não diz que recusou. Também cobre a operação feita cuja
releitura falhou.

!!! warning "Criar um Pix é diferente"
    A chave da criação sai da `reference`, então repetir a mesma cobrança é
    seguro. Por isso o adapter devolve o `Status` como veio, até num `5xx`.

- **Mesma referência, outro valor**: `409`. O Mercado Pago amarra a chave ao
  corpo inteiro: valor, pagador, descrição e validade.
- **Sem o email do pagador**: `400`.
- **Estado que o SDK não conhece**: `Unknown`, nunca `Paid`. Um Pix pago com
  menos do que o pedido também é `Unknown`.

## 3. Estornar um Pix

```rust
use tempest_rust_sdk::integrations::payment::{PaymentError, PixRefund, PixRefundProvider};

async fn refund_ticket(
    provider: &dyn PixRefundProvider,
    charge_id: &str,
) -> Result<Option<PixRefund>, PaymentError> {
    match provider.refund_pix_charge(charge_id, Some(500), "ticket-7").await {
        Ok(refund) => Ok(Some(refund)),
        Err(PaymentError::RefundExceedsBalance(_)) => Ok(None),
        Err(error) => Err(error),
    }
}
# let _ = refund_ticket;
```

- A chave sai do pedido e da referência do estorno. Depois de um `Failed`,
  repita com **a mesma referência e o mesmo valor**: o provedor devolve o
  primeiro estorno.
- A mesma referência com outro valor é `RefundReferenceConflict`. `None` e o
  valor exato que faltava são corpos diferentes, logo também conflitam.
- Espaço nas pontas da referência não conta, e referência em branco é recusada.

## 4. Cartão

`MercadoPagoCardProvider` cobra, captura, cancela e estorna. Cartão recusado é
um `CardCharge` com status `Failed`, não um erro.

!!! danger "Cada chamada é uma cobrança"
    Um cartão recusado é tentado de novo com outro token, então a chave é nova
    a cada `create_card_charge` e a cada `refund_card_charge`. Depois de um
    `Failed`, procure o pedido antes de repetir, ou dê a sua chave em
    `MercadoPagoProviderOptions::idempotency_key`.

## 5. A rota do webhook

`make_mercado_pago_router` monta `POST /webhooks/mercado-pago`. O handler
recebe a notificação verificada e o pedido como a API o responde **agora**.

- `delivery.order` é `None` quando a notificação não é de um pedido ou quando a
  API responde `404`, como no teste do painel do Mercado Pago.
- Devolver `Err` faz o Mercado Pago entregar de novo. A mesma entrega pode
  chegar mais de uma vez.
- `parse_webhook` traduz a entrega em `PixPaymentEvent`; para cartão, use
  `MercadoPagoCardProvider::charge_from_delivery`.
- `withdraw` monta também a rota de saque da carteira (feature `db`).

## 6. Simular em desenvolvimento

| Rota | O que faz |
| --- | --- |
| `GET /dev/mercado-pago/orders` | Lista os pedidos. |
| `GET /dev/mercado-pago/orders/{id}` | Um pedido, pelo id ou pela sua referência. |
| `POST /dev/mercado-pago/orders/{id}/{move}` | `pay`, `expire`, `fail`, `cancel`, `capture` ou `refund`. |

`?amount_cents=500` estorna uma parte.

!!! danger "Essas rotas marcam pedido como pago"
    Nunca as deixe chegar em produção. Duas travas cuidam disso.

1. **Compilação.** Sem a feature `testing`, nada disso existe. Não a ligue
   no build de produção.
2. **`ENV`.** Só `development` e `test` passam. Sem `ENV`, é produção.

Passe em `environment` o `env` do seu `EnvironmentSettings`. Se o processo
tem uma variável `ENV`, ela também precisa ser `development` ou `test`:
basta um dos dois dizer produção para a montagem falhar.

Passou só `settings`, sem `environment`? Aí vale apenas a variável do processo.
Sem nenhum dos dois, o SDK lê também o `.env`.

### Mais de um processo

O simulador em memória vive num processo só. Com um worker à parte, sirva a API
simulada e aponte todos para ela:

```bash
tempest mercado-pago fake-api --port 8090 --state-file orders.db
export MERCADOPAGO_BASE_URL=http://127.0.0.1:8090
```

O comando pede as features `cli`, `mercado-pago`, `api` e `testing`. O
`--state-file` guarda os pedidos entre reinícios, no mesmo formato do Python.
No serviço, use
`MercadoPagoSimulationSource::Backend(Arc::new(RemoteMercadoPagoSimulation::new(url, None)?))`.

### Botões no painel

Com `admin`, `mercado_pago_simulation_actions::<Entidade>` devolve as ações
"Simular pagamento", "Simular expiração" e "Simular estorno" para o
`AdminModel` das suas cobranças. Elas precisam de um `MercadoPagoSimulator` com
`target`.

!!! warning "Uma conexão não basta"
    A ação entrega o webhook com a transação do painel aberta. Num pool de uma
    conexão, a sua rota espera por ela até o pool desistir. Use pelo menos duas.

## O que muda em relação ao Python

- O simulador exige a feature `testing`. No Python, só o `ENV`.
- `ENV` do processo fora de `development` e `test` recusa sempre, mesmo com
  `environment` dizendo o contrário.
- `408`, `425`, `429`, `5xx` e `409` sem recusa clara são `Failed` em estorno,
  captura e cobrança de cartão. No Python parecem recusa, e um estorno acima do
  saldo vira "saldo insuficiente" mesmo quando o status foi `503`.
- Falha ao reler o pedido depois da operação é `Failed`.
- Pix pago com menos do que o pedido é `Unknown`. No Python é pago.
- Referência de estorno com espaço nas pontas usa a chave da referência limpa.
  No Python, repetir com a referência que ele devolve estorna duas vezes.
- Estorno de cartão com valor zero ou negativo é recusado antes do envio.
- A entrega em processo vai para um `Router` que você passa.
- `tags`, `include_in_schema` e `docs_locale` não existem.

## Recapitulando

- `mercado_pago_provider_for` monta o adapter; `simulate` troca só o transporte.
- `Status` é recusa. `Failed` é dúvida: leia antes de repetir.
- O webhook avisa; o pedido relido decide.
- Sem `testing` ou com `ENV` de produção, não há simulação.
