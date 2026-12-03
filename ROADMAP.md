# Roadmap

Meta: **paridade com o `tempest-fastapi-sdk`**, com os mesmos nomes, a mesma
semântica e o mesmo contrato HTTP, na tradução fortemente tipada descrita em
[`docs/internal/decisions.md`](./docs/internal/decisions.md) (D3). O mapa por
módulo, com tamanho, feature e crates, está em
[`docs/internal/parity-map.md`](./docs/internal/parity-map.md).

O roteiro repete o do `tempest-express-sdk`: primeiro a fundação, depois uma
fatia por release, com o fora de escopo escrito. O express chegou à paridade
na 0.20.0.

## Critério de pronto de cada fase

Uma fase só fecha quando entrega tudo isto:

1. `make check` verde. A partir da 0.1 isso inclui `cargo hack --each-feature`.
2. Rustdoc em inglês em todo item público, garantido pelo `missing_docs = "deny"`.
3. Página no site MkDocs, em PT-BR e EN-US, com exemplo completo que compila.
4. **Teste de contrato contra o Python**: o mesmo request nos dois SDKs
   devolve o mesmo status, o mesmo corpo e o mesmo envelope de erro. Paridade
   que não é testada vira folclore.
5. Entrada no `CHANGELOG.md`.

## 0.1.0 — Fundação

O mínimo para escrever um serviço router → controller → service →
repository igual ao do Python:

- **crate de macros** (`tempest-rust-sdk-macros`): `#[tempest::schema]`,
  `#[tempest::model]`, `#[derive(AppException)]`, `#[derive(Settings)]`.
- **core**: logging `tracing` em JSON, request id em contexto, redaction.
- **exceptions**: o trait `AppException` e o tipo apagado `AppError`; as
  exceções HTTP genéricas (`NotFound`, `Conflict`, `Unauthorized`,
  `Forbidden`, `Validation`, `TooManyRequests`); o `MessageCatalog` com
  `Accept-Language`; envelope `{"detail","code"}` idêntico ao Python.
- **schemas**: `BaseSchema`; as quatro paginações (offset, compact, cursor,
  sync); `BaseSearchSchema`; os mixins de resposta; `build_pagination_link_header`.
- **settings**: `BaseAppSettings`, `EnvironmentSettings` com
  `production_violations()`, `ServerSettings`, `DatabaseSettings`,
  `CorsSettings`, `LogSettings`.
- **db** (`sqlite`, `postgres`): `AsyncDatabaseManager`; mixins de model;
  `BaseRepository` com `get`, `get_or_none`, `get_by_id`, `exists`, `first`,
  `list`, `search`, `paginate`, `cursor_paginate`, `add`, `add_all`,
  `update`, `delete`, `delete_many`, `soft_delete`, `restore`, `count`;
  `Filters` + `Q`; `transaction` e `savepoint`.
- **services / controllers**: `BaseService`, `BaseController`.
- **api**: app factory + `run_server` (bind `127.0.0.1` por default);
  `TempestApiRouter` com `raises`/`error_responses` no OpenAPI (utoipa +
  Scalar); exception handlers; `RequestIdMiddleware`; `AccessLogMiddleware`;
  CORS; `make_health_router`.
- **testing** (`tests`): banco SQLite em memória por teste e `ModelFactory`.
- **docs**: site bilíngue com o tutorial "primeiro serviço".

## 0.2.0 — Auth e segurança HTTP

`auth`: JWT, hash de senha, signup/ativação/reset e MFA TOTP. `authz`.
Extractors `JwtUser`, `require_role` e `require_permission`. Rate limit em
memória e no Redis, body size, CSRF, idempotência, honeypot, graceful
shutdown, cookies e URL assinada.

## 0.3.0 — Infra de request

`cache`, `sessions`, `sse`, `websockets`, `flags`, `storage` (local,
S3/MinIO, tus, criptografia), email (`lettre` + `minijinja`), cliente HTTP
com retry e circuit breaker, e webhooks (sender, verifier, inbox).

## 0.4.0 — Mensageria e consistência

`queue` (RabbitMQ, Kafka, NATS, Redis), `tasks` (apalis), outbox + relay,
audit log, `eventsourcing` (SQL + KurrentDB).

## 0.5.0 — Operação

Prometheus, OpenTelemetry, router de logs, `checks`, explain, slow query,
backup, sync de enum nas migrations e a CLI `tempest` (`new`, `db`, `user`,
`check`).

## 0.6.0 — Admin

Painel server-rendered (askama): CRUD derivado do model, filtros, ações em
lote, export/import, RBAC e trilha de auditoria.

## 0.7.0 — Identidade e notificação

OAuth2/OIDC (Google, GitHub, OIDC genérico), WebAuthn, `push` (FCM),
`webpush` (VAPID), `privacy` (LGPD/GDPR) e `app_errors`.

## 0.8.0 — Módulos de domínio

`chat`, `rooms`, `reviews`, `wallet`, `share`, `text`, `artifacts`,
`spreadsheet`, `asyncapi` e `pdf` (ou registro de fora de escopo, se HTML →
PDF não tiver par maduro).

## 0.9.0 — Integrações

Uma feature por provedor: messaging (Zap, Telegram, Twilio), payment
(OpenPix, Mercado Pago, RevenueCat), places, scraping, social, storage
(Google Drive) e subscriptions.

## 0.10.0 — IA

`mcp` (rmcp), `vision` e `faces` (ort, que hoje só tem RC), `genai` (só
provedores hospedados e Ollama), `agents` e `geo`.

## Fora de escopo

| Módulo | Motivo |
| --- | --- |
| `ui`, `ssr` | Componentes Python renderizados em HTML. Reabrir só com demanda real. |
| `openapi` | Gera cliente Python a partir de spec. No Rust, o `progenitor` já faz isso. |
| `slides` | Não existe lib madura de pptx em Rust. |
| `modelops` | Export e quantização de modelo são tooling Python. |
| `genai` local (HuggingFace, Coqui, diarização) | Ecossistema Python. Fica a inferência via `ort`/Ollama. |
| `core.typed` / `strict_types` / `require_annotations`, `mypy.py` | Tipagem em runtime/plugin. O compilador Rust já garante isso. |
| `hostbridge` | Em avaliação: decidir com caso de uso. |
