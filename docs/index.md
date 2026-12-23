# tempest-rust-sdk

Blocos compartilhados **axum + SeaORM**: o porte Rust das convenções do
[`tempest-fastapi-sdk`](https://pypi.org/project/tempest-fastapi-sdk/).

## Instalação

```bash
cargo add tempest-rust-sdk --features api,sqlite
```

Ou direto no `Cargo.toml`:

```toml
[dependencies]
tempest-rust-sdk = { version = "0.3", features = ["api", "sqlite"] }
```

Precisa do Rust 1.94 ou mais novo.

Cada feature do Cargo tem o nome do extra do Python que ela porta (`auth`,
`cache`, `email`, ...), e o crate base não puxa nenhuma. A referência da API
fica no [docs.rs](https://docs.rs/tempest-rust-sdk).

## A promessa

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

## O que já existe

- [Primeiro serviço](tutorial.md): um serviço de produtos do zero, do model
  ao teste que sobe o app inteiro.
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
