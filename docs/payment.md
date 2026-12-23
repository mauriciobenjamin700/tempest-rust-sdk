# Pagamentos: Pix e cartão

`tempest_rust_sdk::integrations::payment` é o porte de
`tempest_fastapi_sdk.integrations.payment` da 1.0.0: um contrato só para
cobrar, estornar e transferir, seja qual for o provedor.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.2", features = ["api"] }
```

O contrato está em todo build. Cada provedor entra pela sua feature. O da OpenPix é o
[`OpenPixPixProvider`](openpix.md#5-cobrar-pelo-contrato-comum); nos testes, use o
[`FakePixProvider`](testing-fakes.md#pagamentos).

O seu serviço depende de `PixProvider` e recebe `PixCharge`. O JSON do
provedor nunca chega à regra de negócio, então trocar de provedor não mexe
nela.

!!! tip "Dinheiro é inteiro"
    Todo valor é `i64` em **centavos**. R$ 19,90 é `1_990`. Float nem
    compila.

## 1. Cobrar

```rust
use tempest_rust_sdk::integrations::payment::{
    PaymentError, PixCharge, PixChargeRequest, PixProvider,
};
use tempest_rust_sdk::schemas::ValidateError;

async fn open_charge(
    provider: &dyn PixProvider,
    request: &PixChargeRequest,
) -> Result<PixCharge, PaymentError> {
    provider.create_pix_charge(request).await
}

let mut request = PixChargeRequest::new(1_990, "order-1042")?;
request.description = Some("Pedido 1042".to_owned());

assert!(PixChargeRequest::new(0, "order-1042").is_err());
# let _ = open_charge;
# Ok::<(), ValidateError>(())
```

`reference` é o **seu** identificador e a chave de idempotência: repetir a
criação com a mesma referência devolve a cobrança que já existe.

Guarde com o pedido, na mesma linha, `charge.provider` **e**
`charge.provider_charge_id`. Os dois são necessários para ler a cobrança
depois.

`status` é o vocabulário fechado (`PaymentStatusEnum`). A palavra do provedor
continua em `provider_status`, para log e suporte.

## 2. Confirmar antes de liberar

Um webhook é um **aviso**, não uma autorização. O que autoriza a entrega é o
provedor responder, agora, que a cobrança que você guardou está paga, para
aquele pedido, naquele valor:

```rust
use tempest_rust_sdk::integrations::payment::{
    PaymentError, PixConfirmationOutcomeEnum, PixProvider, confirm_pix_payment,
};

async fn settle(provider: &dyn PixProvider, stored_charge_id: &str) -> Result<bool, PaymentError> {
    let confirmation = confirm_pix_payment(provider, stored_charge_id, "order-1042", 1_990).await?;
    match confirmation.outcome {
        PixConfirmationOutcomeEnum::Paid => Ok(true),
        PixConfirmationOutcomeEnum::NotPaid => Ok(false),
        other => {
            eprintln!("pedido precisa de revisão: {other}");
            Ok(false)
        }
    }
}
# let _ = settle;
```

| Resultado | O que significa |
| --- | --- |
| `Paid` | A única resposta que libera o pedido. |
| `ReferenceMismatch` | A cobrança é de outro pedido. |
| `NotPaid` | O provedor não diz que está paga. |
| `AmountMismatch` | Paga, mas em outro valor. |

!!! warning "Libere uma vez só"
    Nada é gravado aqui. O mesmo aviso chega mais de uma vez: libere o pedido
    com `wallet::claim_once`, dentro da mesma transação.

Erro do provedor sobe como `PaymentError`. Pergunta sem resposta não é "não".

## 3. Estornar

Estorno tem a própria referência, e ela é a chave de idempotência. Se a
resposta se perdeu num timeout, repita com a **mesma** referência: volta o
estorno que já existe, e o dinheiro não sai duas vezes.

```rust
use tempest_rust_sdk::integrations::payment::{PaymentError, PixRefund, PixRefundProvider};

async fn refund(provider: &dyn PixRefundProvider, charge_id: &str) -> Result<PixRefund, PaymentError> {
    provider
        .refund_pix_charge(charge_id, Some(500), "ticket-42-refund")
        .await
}
# let _ = refund;
```

`None` no valor estorna o que resta. As recusas são respostas prontas:

| Erro | HTTP | Código |
| --- | --- | --- |
| `RefundExceedsBalance` | 409 | `PIX_REFUND_EXCEEDS_BALANCE` |
| `RefundReferenceConflict` | 409 | `PIX_REFUND_REFERENCE_CONFLICT` |

`PaymentError` implementa `IntoResponse`: num handler, `?` basta. Todo o resto
vira um 500 com log, sem o corpo que o provedor mandou.

## 4. Trocar de provedor aos poucos

`PixProviderRouter` manda uma fatia das cobranças **novas** para o candidato.
As que já existem continuam onde nasceram:

```rust
use std::sync::Arc;

use tempest_rust_sdk::integrations::payment::{
    PixProvider, PixProviderRouter, PixProviderRouterConfigError, PixProviderRouterOptions,
};

fn rollout(
    current: Arc<dyn PixProvider>,
    next: Arc<dyn PixProvider>,
) -> Result<PixProviderRouter, PixProviderRouterConfigError> {
    let candidate: String = next.provider_name().to_owned();
    let primary: String = current.provider_name().to_owned();
    PixProviderRouter::new(
        [current, next],
        &primary,
        PixProviderRouterOptions {
            candidate: Some(candidate),
            candidate_percent: 10,
        },
    )
}
# let _ = rollout;
assert!(PixProviderRouter::bucket("order-1042") < 100);
```

A fatia sai do hash da referência: a mesma em todo processo, e a mesma do SDK
Python. Subir o percentual só acrescenta pedidos ao candidato. Voltar para `0`
é o botão de emergência. Para mudar o percentual, monte outro router com os
mesmos provedores.

Leitura, cancelamento e estorno recebem o nome do provedor que você guardou:
`router.get_pix_charge(&order.provider, &order.charge_id)`.

!!! warning "Não tire o provedor antigo cedo demais"
    Enquanto houver cobrança aberta nele, ele fica registrado. Sem isso, a
    leitura responde `UnknownProvider`.

## 5. Cartão

`CardProvider` cobra um **token** gerado no navegador ou no app. O número do
cartão nunca passa pelo seu serviço, e o token não aparece no `Debug`:

```rust
use tempest_rust_sdk::integrations::payment::CardChargeRequest;
use tempest_rust_sdk::schemas::ValidateError;

let mut request = CardChargeRequest::new(1_990, "order-1042", "tok_123", "visa")?;
request.installments = 3;
request.capture = false;

assert!(!format!("{request:?}").contains("tok_123"));
# Ok::<(), ValidateError>(())
```

`capture = false` só reserva o valor. Depois, `capture_card_charge` cobra e
`cancel_card_charge` solta a reserva.

Cartão recusado **não é erro**: é um `CardCharge` com status `Failed` e o
motivo em `status_detail`.

## Escrever um provedor

Implemente `PixProvider`. Quem estorna implementa também `PixRefundProvider`
e responde `Some(self)` em `refund_provider`. Quem recebe webhook implementa
`PixWebhookProvider`, cujo `Event` é o tipo que o verificador do provedor
produz: corpo não verificado não compila.

## O que muda em relação ao Python

- `PixChargeRequest::new` devolve o erro de validação, em vez de lançar.
- O percentual do router não muda depois de montado.
- Os erros são um `PaymentError` só; o `KeyError` do router é
  `UnknownProvider` e o `TypeError` é `CannotRefund`.
- Para cartão internacional, há a página da [Stripe](stripe.md); o cliente, o
  dinheiro e o webhook da OpenPix estão em [OpenPix](openpix.md) e os do
  Mercado Pago em [Mercado Pago](mercado-pago.md).
- Os adapters prontos: [OpenPix](openpix.md#5-cobrar-pelo-contrato-comum) e
  [Mercado Pago](mercado-pago-adapter.md).

## Recapitulando

- Centavos em `i64`, sempre.
- Guarde provedor e id da cobrança juntos.
- Webhook avisa; `confirm_pix_payment` autoriza.
- Estorno repetido com a mesma referência não paga duas vezes.
