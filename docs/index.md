# tempest-rust-sdk

O `tempest-rust-sdk` é uma biblioteca para construir **APIs web em Rust**. Ela
trabalha junto com o [axum](https://docs.rs/axum), que cuida das rotas HTTP, e
o [SeaORM](https://www.sea-ql.org/SeaORM/), que cuida do banco de dados, e traz
pronto o que quase toda API precisa em volta deles: validação dos dados que
chegam, erro sempre no mesmo formato, paginação, login, cache, fila, upload de
arquivo e pagamento.

Você escreve a regra do seu negócio. O resto vem do SDK, já testado.

!!! tip "Nunca usou Rust?"
    Comece por **[Instale o Rust](install-rust.md)** e siga para
    **[Sua primeira API](first-project.md)**: criar o projeto com o `cargo` e
    responder a primeira requisição, um comando de cada vez.

## Como fica o código

Uma rota que recebe um produto. As regras ficam na própria `struct`: nome com
pelo menos um caractere e preço que não é negativo.

```rust
use axum::routing::post;
use axum::{Json, Router};
use serde::Serialize;
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::api::{ExceptionHandlerOptions, ValidJson, register_exception_handlers};

#[derive(Serialize, Schema)]
struct ProductSchema {
    #[schema(min_length = 1)]
    name: String,
    #[schema(ge = 0)]
    price: i64,
}

async fn create_product(ValidJson(product): ValidJson<ProductSchema>) -> Json<ProductSchema> {
    Json(product)
}

pub fn build_app() -> Router {
    let routes: Router = Router::new().route("/products", post(create_product));
    register_exception_handlers(routes, ExceptionHandlerOptions::default())
}
```

Mande um produto errado, com `{"price": -1}`. A função `create_product` nem é
chamada, e a resposta é um `422` que diz tudo o que está errado:

```json
{"detail": [
  {"type": "missing", "loc": ["body", "name"], "msg": "Field required", "input": {"price": -1}},
  {"type": "greater_than_equal", "loc": ["body", "price"], "msg": "Input should be greater than or equal to 0", "input": -1, "ctx": {"ge": 0}}
]}
```

## O que vem pronto

| Você precisa de | Use | Página |
| --- | --- | --- |
| recusar dado inválido e responder erro num formato só | `Schema`, `ValidJson`, `AppError` | [API](api.md), [Exceções](exceptions.md) |
| tabelas, filtros e paginação | `#[model]`, `BaseRepository` | [Banco de dados](db.md), [Schemas](schemas.md) |
| camadas de serviço sem código repetido | `BaseService`, `BaseController` | [Services e controllers](services.md) |
| cadastro, login e permissões | `UserAuthService`, `make_auth_router` | [Cadastro e login](auth-flows.md), [Autorização](authz.md) |
| configuração por variável de ambiente | `#[derive(Settings)]` | [Configuração](settings.md) |
| cache no Redis | `cached` | [Cache](cache.md) |
| tarefas e mensagens em segundo plano | `MessageBroker` | [Fila](queue.md), [Tarefas](tasks.md) |
| receber arquivos | storage local ou S3 | [Armazenamento](storage.md), [S3](storage-s3.md) |
| cobrar por Pix e cartão | `PixProvider`, `CardProvider` | [Pagamentos](payment.md) |
| log, métricas e rastreamento | `configure_logging`, `Timed` | [Logging](core.md), [Operação](observability.md), [OpenTelemetry](otel.md) |
| testar o app inteiro | `make_test_database` | [Testes](testing.md) |

O menu tem todas as páginas, e a referência de cada item está no
[docs.rs](https://docs.rs/tempest-rust-sdk).

## Instalação

Dentro de um projeto criado com `cargo new`, com Rust 1.94 ou mais novo:

```bash
cargo add tempest-rust-sdk --features api,sqlite
```

O crate base é enxuto. Cada recurso é uma *feature* do Cargo que você liga
quando precisa, como `api`, `sqlite`, `postgres`, `auth`, `cache` ou `email`.
Cada página diz qual é a dela. No `Cargo.toml`:

```toml
[dependencies]
tempest-rust-sdk = { version = "0.3", features = ["api", "sqlite"] }
```

## Por onde seguir

1. [Instale o Rust](install-rust.md): o compilador e o `cargo`.
2. [Sua primeira API](first-project.md): criar o projeto e responder a
   primeira requisição.
3. [Primeiro serviço](tutorial.md): banco de dados, validação, camadas e
   teste, num serviço completo.
4. [CLI `tempest`](cli.md): gerar um projeto já dividido em camadas.

## Se você conhece o tempest-fastapi-sdk

Este crate é a versão em Rust do
[`tempest-fastapi-sdk`](https://pypi.org/project/tempest-fastapi-sdk/), o SDK
Python da mesma família. Não é preciso conhecê-lo para usar este.

**Mesmos nomes, mesma semântica e o mesmo contrato HTTP** do SDK Python,
traduzidos para o sistema de tipos do Rust. Um cliente React não distingue
qual dos dois SDKs responde: envelope de erro, paginação e status são
idênticos. Cada página prova isso com teste de contrato contra o Python.

| No Python | No Rust |
| --- | --- |
| classe base genérica | trait com tipos associados |
| `filters: dict` | o mesmo dicionário em JSON, validado contra as colunas |
| kwargs opcionais | struct com `Default` e os mesmos nomes de campo |
| extra (`[auth]`) | Cargo feature com o mesmo nome |

Cada feature do Cargo tem o nome do extra do Python que ela porta.

## Módulo a módulo

- [Core](core.md): logging JSON igual ao do Python, redação de segredos e o
  request id em toda linha.
- [Exceções](exceptions.md): o envelope de erro, as exceções prontas, o
  derive para as suas e o catálogo de mensagens PT-BR/EN-US.
- [Schemas](schemas.md): paginação por página, cursor e sincronização, busca,
  campos de resposta, datas UTC no formato do Pydantic e o Link header.
- [Banco de dados](db.md): a conexão, o `#[model]` com as colunas do
  `BaseModel`, os filtros com as convenções do Python, o `Q` e o `BaseRepository`.
- [Services e controllers](services.md): `BaseService` e `BaseController`,
  com a resposta mapeada por `From<Model>`.
- [API](api.md): o envelope de erro para toda falha, mensagens traduzidas,
  request id, access log, IP do cliente, rotas de health e `run_server`.
- [Configuração](settings.md): `#[derive(Settings)]` lendo ambiente e
  `.env` como o `pydantic-settings`, os fragmentos de servidor, banco, CORS e
  log, o guard de produção e as variáveis renomeadas.
- [Cache e stores Redis](cache.md): `cached` com invalidação por namespace e
  tag, e os stores Redis do rate limit, do honeypot, da idempotência e do
  throttle, com as mesmas chaves do Python.
- [Feature flags](flags.md): `FeatureFlags` sobre backends em memória, de
  ambiente, Redis e em camadas, e a guarda de rota `make_flag_dependency`.
- [Pagamentos](payment.md): o contrato de Pix, cartão e saque, com a
  [Stripe](stripe.md), a [OpenPix](openpix.md) e o
  [Mercado Pago](mercado-pago.md), e um
  [simulador](mercado-pago-adapter.md) para testar sem credenciais.
