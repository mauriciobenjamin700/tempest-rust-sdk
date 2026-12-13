# Mapa de paridade: `tempest-fastapi-sdk` → `tempest-rust-sdk`

Base: `tempest-fastapi-sdk` **v0.383.0** (commit `333a40f0`), 50 módulos e
338.551 linhas de Python. Em Rust, cada extra do `pyproject.toml` vira uma
Cargo feature com o mesmo nome; a regra de tradução de cada construção está em
[`decisions.md`](./decisions.md#d3--regras-de-tradução-da-interface-python--rust-2026-12-03).

**Como a tabela foi medida** (rodar dentro de
`tempest-fastapi-sdk/tempest_fastapi_sdk`):

- *Linhas*: soma de `len(read_text().splitlines())` de todo `*.py` do módulo,
  com teste e docstring incluídos.
- *Exports*: número de `from x import Y as Y` no `__init__.py` do módulo. É a
  superfície pública, pela forma de re-export do pacote.

Comando que gerou a tabela e o peso por fase:

```bash
python3 scripts/parity_table.py ../tempest-fastapi-sdk/tempest_fastapi_sdk
```

A fase, a feature e as crates de cada módulo moram no dict `MAPPING` do
script. Mudou o plano? Edite o dict e regenere, não a tabela à mão.

**A coluna Linhas mede o módulo Python inteiro.** A fase indica quando o
módulo *entra*; módulos grandes (`db`, `api`, `settings`) entram na 0.1 só com
o núcleo, e o resto chega na fase citada na nota.

## Tabela

| Fase | Módulo Python | Linhas | Exports | Feature Rust | Crates | Nota |
| --- | --- | ---: | ---: | --- | --- | --- |
| 0.1 | `db` | 19042 | 143 | sqlite / postgres | sea-orm, sea-orm-migration | DatabaseManager, mixins, BaseRepository (CRUD, filtros, paginate, transaction/savepoint, soft delete) na 0.1; audit e outbox entregues (D39); escrita em lote, `F` e signals entregues (D61); webhook inbox e integrity entregues (D62); resolve, exists_excluding, changes_since e full-text entregues (D63); TenantScopedRepository entregue (D64); explain e slow_query entregues (D65); DatabaseBackup entregue (D66); EnumSync entregue (D67) |
| 0.1 | `api` | 17345 | 133 | (base) / http / prometheus / otel / oidc | axum, tower, http-body, utoipa, opentelemetry, opentelemetry_sdk, opentelemetry-otlp | app factory, run_server, TempestAPIRouter + raises/error_responses, handlers, RequestId, AccessLog, CORS, health, setup_tracing (`otel`) na 0.1; segurança HTTP na 0.2; Prometheus (`prometheus`, texto do `prometheus_client` escrito à mão) e router de logs entregues (D43); cotas (token bucket, plano) entregues (D68); clientes OAuth (Google, GitHub, OIDC) adiantados com o login social (D37), com o `token_verifier` offline (`OidcTokenVerifier`, feature `oidc`) entregue (D69) |
| 0.1 | `utils` | 12297 | 0 | (base) | — | porta sob demanda, junto com quem usa |
| 0.1 | `settings` | 9099 | 81 | settings | serde, fancy-regex (parser `.env` próprio, D5; D14) | BaseAppSettings, Environment/Server/Database/CORS/Log e os de infraestrutura (Redis, RabbitMQ, JWT, Upload, Token, Kafka, TaskIQ, Session, WebSocket) na 0.1, Auth/OAuth e a configuração das integrações (push, storage, genai, pagamentos, hostbridge, scraping); o cliente de cada integração chega com ela |
| 0.1 | `testing` | 6714 | 28 | tests | sea-orm (sqlite memory) | test database + ModelFactory na 0.1; fakes de integração chegam com a integração |
| 0.1 | `exceptions` | 3863 | 87 | (base) | thiserror, axum | base + HTTP genéricas + MessageCatalog/i18n na 0.1; as de domínio chegam com o módulo dono |
| 0.1 | `core` | 2912 | 54 | (base) | tracing, tracing-subscriber (JSON) | logging, request_id, redaction, layer timings, `alerting`, `sentry` (`before_send` sem depender do crate `sentry`, D23), trace_id/span_id e span do `Timed` (feature `otel`). `typed`/`strict_types`/`require_annotations` ficam fora: o compilador já faz |
| 0.1 | `schemas` | 1479 | 23 | (base) | serde, chrono, uuid, utoipa | BaseSchema, 4 paginações, busca, mixins de resposta, Link header, cursor |
| 0.1 | `services` | 658 | 4 | (base) | — | BaseService |
| 0.1 | `controllers` | 272 | 2 | (base) | — | BaseController |
| 0.2 | `auth` | 14293 | 96 | auth / mfa / webauthn / firebase | jsonwebtoken, argon2/bcrypt, totp-rs, p256, ed25519-dalek, rsa | JWT, hash, signup/activation/reset, MFA, login social OAuth/OIDC (D37), passkeys WebAuthn (CBOR/COSE do `fido2` portados, D41), páginas HTML, `FormCsrf`, introspecção e Firebase (JWKS, D48; `check_revoked`, D70) |
| 0.2 | `authz` | 1451 | 18 | (base) | — | autorização por objeto |
| 0.3 | `storage` | 7271 | 35 | storage (+ alias storage-encryption) / minio | aes-gcm, md-5, multer (via axum); S3: SigV4 próprio + quick-xml (D38) | local + criptografia em repouso + `local_router` entregues (D34); S3/MinIO com presign SigV4 byte a byte e `bucket_router` entregues (D38); tus (`LocalTusStore`, `S3TusStore`, `make_tus_router`) entregue (D40) |
| 0.3 | `sessions` | 2114 | 19 | sessions | redis | adiantado (D33): stores em memória e Redis (chave, valor e TTL do Python), `SessionAuth`, middleware, extractors e router; o usuário vem por `SessionUserLoader` |
| 0.3 | `sse` | 1299 | 12 | sse | axum (frames próprios, D29) | EventStream, SseBroker (memória ou AsyncRedisManager via trait SsePubSub), make_sse_router |
| 0.3 | `websockets` | 1033 | 8 | websocket | axum ws, tokio-tungstenite (dev) | heartbeat, hub, router, resolver JWT; opções com From<&WebSocketSettings> (D29) |
| 0.3 | `cache` | 873 | 5 | cache | redis | — |
| 0.3 | `flags` | 544 | 8 | (base) / cache / api | redis | adiantado (D32): backends em memória, ambiente, Redis e em camadas, `FeatureFlags`, guarda `make_flag_dependency` como `Layer`; sem rollout, como no Python |
| 0.4 | `tasks` | 7287 | 84 | tasks / tasks-redis | lapin, redis (já no crate; sem crate de cron, D44) | TaskQueue compatível com o TaskIQ byte a byte (memória, RabbitMQ sobre o `lapin`, Redis Streams), cron (porte do `pycron`, D44), agendador com lease do `redis-py`, retentativa, dead-letter, cancelamento, progresso e heartbeat entregues (D44); `JobStore`, estágios, `TaskDef`, `TaskMetrics`, hooks de ciclo de vida e as fachadas legadas fora (D44) |
| 0.4 | `queue` | 4309 | 31 | queue / queue-kafka / queue-nats / queue-redis | lapin (sem TLS, D42), futures-core | RabbitMQ entregue: publish, topologia, retry com atraso, dead-letter, dedup (memória e Redis), trace e replay, contrato contra RabbitMQ descartável (D42); transportes Redis, Kafka e NATS e `QueueMetrics` fora (D42) |
| 0.4 | `eventsourcing` | 2617 | 23 | db (SQL) / kurrentdb | sea-orm | store SQL, agregados, projeções e snapshots entregues (D39); KurrentDB fora: cliente gRPC, contrato sem servidor impossível (D39) |
| 0.5 | `cli` | 21990 | 0 | cli | clap, p256, rpassword | entregue (D45): `new`/`generate` (serviço axum em camadas), `secrets`, `check-config`, `doctor` e `user` (prompt de senha sem eco pelo `rpassword`) no builder `Tempest`; fora: `db` (Alembic; o schema vem do `sync-schema`), `permissions` (D20), `lint`, `openapi`, `serve`, `routes`, `shell` |
| 0.5 | `checks` | 718 | 16 | (base) | — | entregue (D43): registry, os cinco checks embutidos e `run_system_checks` sobre o trait `CheckContext` (settings ou objeto JSON); o `tempest check-config` entregue com a CLI (D45) |
| 0.6 | `admin` | 19286 | 116 | admin | minijinja, hmac, sha1, axum | núcleo entregue (D51): login com senha e TOTP, sessão em cookie assinado (`itsdangerous` byte a byte), dashboard, busca global, lista (busca, filtros, ordenação, paginação, ações em massa), export CSV/JSON, detalhe, criação, edição com versão otimista e exclusão, escopo de linha (D71) e chave estrangeira (select, autocomplete, filtro e validação no escopo do alvo, D72), com os templates Jinja do Python no minijinja; inlines, M2M, upload, auditoria, impersonation, ações custom, export XLSX, import, filtro de data, métricas, SQL shell, storage, tasks e logs ficam para a próxima fatia (D51) |
| 0.7 | `webpush` | 1866 | 11 | webpush | p256, aes-gcm, hmac (VAPID e `aes128gcm` próprios, D47) | reaberto e adiantado (D47): o `web-push` reprova na D9, VAPID ES256 e RFC 8291 escritos sobre RustCrypto; dispatcher com guard de egress, service, model e router |
| 0.7 | `push` | 1431 | 14 | webpush / firebase | rsa (RS256 do FCM), `HttpClient` | adiantado (D47): `DeviceService`, `make_push_router`, `WebPushTransport` e `FcmTransport` (FCM HTTP v1 sem SDK do Google, token OAuth RS256 próprio); APNs direto fora, como no Python |
| 0.7 | `privacy` | 1325 | 6 | db / storage | — | adiantado (D46): `SubjectGraph` sobre `TableMetadata` lido da entidade (export, count, erase, violations) e `SubjectObjectStorage` sobre o trait `SubjectStorageClient` |
| 0.7 | `app_errors` | 967 | 16 | db / api | — | feito (D52): schemas em todo build, tabela por `#[model(app_error)]`, `AppErrorService` e `make_app_error_router`; sem `make_app_error_model` (a entidade é um tipo) |
| 0.7 | `alerts` | 959 | 23 | (base) | — | feito (D23, D52): notifier, canal de e-mail sobre `AdminMailer`, `static_recipients`, `admin_recipients`, alerta de 5xx via `on_server_error` e `app_error_alert` |
| 0.8 | `chat` | 4253 | 40 | db / api (+ sse) | — | feito (D59, D60): tabelas por `#[model]`, schemas, `ChatService` e `make_chat_router` com o stream SSE por membro; sem `make_*_model` (a entidade é um tipo) |
| 0.8 | `spreadsheet` | 2757 | 42 | spreadsheet (+ http) | rust_xlsxwriter, zip, quick-xml | feito (D56, D57, D58): `formats`, `styles`, `SheetWriter`, `reader` e o Google Sheets (`SheetExportClient`, `reqwest::Client` com `http`) |
| 0.8 | `wallet` | 2456 | 34 | db / api | — | feito (D54, D55): aritmética, `#[model(wallet_entry)]`/`wallet_balance`, `WalletLedger`, `WalletService::withdraw`, `claim_once`, `make_wallet_router` e o payout manual; as ações do painel vêm com o admin |
| 0.8 | `share` | 2066 | 19 | share | — | adiantado (D50): schemas, página Open Graph e router com `og.png`, `ETag` e `304` sobre o trait `ShareCardRenderer`; o desenho do Pillow (card, frame, QR) fica fora |
| 0.8 | `rooms` | 2061 | 43 | rooms | — | adiantado (D50): `RoomRegistry`, `RoomSession` sobre o trait `RoomPeer` e o servidor TCP; o router WebSocket e `make_jwt_room_identity_resolver` chegam com `websockets` |
| 0.8 | `reviews` | 774 | 11 | db / api | — | adiantado (D49): tabelas por `#[model(comment)]`/`#[model(rating)]`, `ReviewService` e `make_reviews_router`; sem `make_*_model` (a entidade é um tipo) |
| 0.8 | `artifacts` | 535 | 7 | db / minio | sha2 | feito (D53): `#[model(artifact_version)]`, `ArtifactRegistry`, manifesto e digests; `make_activate_artifact_action` chega com as ações customizadas do admin |
| 0.8 | `text` | 466 | 10 | (base) | unicode-normalization | adiantado (D49): normalização com a tabela Unicode do Python, Levenshtein OSA e `FuzzyIndex` |
| 0.9 | `integrations` | 57075 | 7 | uma feature por provedor | reqwest | messaging, payment, places, scraping, social, storage, subscriptions |
| 0.10 | `genai` | 32032 | 168 | genai-hosted / genai-ollama | reqwest | só provedores hospedados e Ollama; inferência local removida (D9) |
| 0.10 | `geo` | 19516 | 175 | geo | geo, h3o | — |
| 0.10 | `agents` | 6888 | 81 | genai | — | depende de genai |
| 0.10 | `mcp` | 1670 | 9 | fastmcp → mcp | rmcp | — |
| removido | `modelops` | 10999 | 125 | — | — | tooling Python de export/quantização (D9) |
| removido | `ui` | 5430 | 1 | — | — | componentes Python → HTML, sem par em Rust (D9) |
| removido | `openapi` | 5425 | 16 | — | — | codegen de cliente Python, sem par no escopo Rust (D9) |
| removido | `slides` | 3416 | 27 | — | — | sem crate madura de pptx (D9) |
| removido | `pdf` | 3039 | 56 | — | — | sem crate madura de HTML → PDF (D9) |
| removido | `hostbridge` | 2908 | 51 | — | — | sem caso de uso que justifique (D9) |
| removido | `ssr` | 2356 | 23 | — | — | idem `ui` (D9) |
| removido | `faces` | 1382 | 24 | — | — | `ort` sem versão estável (D9) |
| removido | `asyncapi` | 1346 | 11 | — | — | codegen de cliente WebSocket Python sobre o `openapi`, sem par no escopo Rust (D49) |
| removido | `vision` | 773 | 14 | — | — | `ort` sem versão estável (D9) |

- 0.1: 10 módulos, 73681 linhas
- 0.2: 2 módulos, 15744 linhas
- 0.3: 6 módulos, 13134 linhas
- 0.4: 3 módulos, 14213 linhas
- 0.5: 2 módulos, 22708 linhas
- 0.6: 1 módulos, 19286 linhas
- 0.7: 5 módulos, 6548 linhas
- 0.8: 8 módulos, 15368 linhas
- 0.9: 1 módulos, 57075 linhas
- 0.10: 4 módulos, 60106 linhas
- removido: 10 módulos, 37074 linhas

## Peso por fase

- 0.1: 10 módulos, 73681 linhas
- 0.2: 2 módulos, 15744 linhas
- 0.3: 6 módulos, 13134 linhas
- 0.4: 3 módulos, 14213 linhas
- 0.5: 2 módulos, 22708 linhas
- 0.6: 1 módulos, 19286 linhas
- 0.7: 5 módulos, 6548 linhas
- 0.8: 8 módulos, 15368 linhas
- 0.9: 1 módulos, 57075 linhas
- 0.10: 4 módulos, 60106 linhas
- removido: 10 módulos, 37074 linhas

A fase `removido` não está no roadmap: os motivos estão em
[`decisions.md`](./decisions.md) (D9).

## Renomes por casing (D3)

Só muda o casing do acrônimo. Lista completa preenchida conforme cada
módulo for portado:

| Python | Rust |
| --- | --- |
| `RequestIDMiddleware` | `RequestIdMiddleware` |
| `JWTSettings` | `JwtSettings` |
| `RabbitMQSettings` | `RabbitMqSettings` |
| `TaskIQSettings` | `TaskIqSettings` |
| `CORSSettings` | `CorsSettings` |
| `MFARequiredException` | `MfaRequiredException` |
| `OIDCProvider` | `OidcProvider` |
| `CSRFMiddleware` | `CsrfMiddleware` |
| `JWTUtils` | `JwtUtils` |
| `InvalidSignedURLException` | `InvalidSignedUrlException` |
| `ExpiredSignedURLException` | `ExpiredSignedUrlException` |
| `GenAISettings` | `GenAiSettings` |
| `HostedGenAISettings` | `HostedGenAiSettings` |
| `MinIOSettings` | `MinioSettings` |
| `HTTPClientKwargs` | `HttpClientKwargs` |
| `OpenAIKwargs` | `OpenAiKwargs` |
| `OpenAISpeechKwargs` | `OpenAiSpeechKwargs` |
| `HostedGenAIKwargs` | `HostedGenAiKwargs` |
| `LinkedInHTTPKwargs` | `LinkedInHttpKwargs` |
| `GooglePlacesHTTPKwargs` | `GooglePlacesHttpKwargs` |
| `GmapsScraperHTTPKwargs` | `GmapsScraperHttpKwargs` |
| `TCPRoomPeer` | `TcpRoomPeer` |

## Fábrica de dependência → extractor (D3, D15)

| Python | Rust |
| --- | --- |
| `Depends(make_bearer_token_dependency(jwt, **kw))` | `BearerToken` + `Extension(BearerTokenAuth::new(jwt, BearerTokenOptions { .. }))` |
| `make_bearer_token_dependency(..., soft=True)` | `Option<BearerToken>` |
| `Depends(make_mfa_required_dependency(jwt, **kw))` | `MfaToken` + `Extension(MfaRequiredAuth::new(jwt, MfaRequiredOptions { .. }))` |
| `Depends(db.session_dependency)` / `session_dependency_for(get_db)` | `Db` (estado com `FromRef<_> for DatabaseConnection`) |
| `Depends(get_<domínio>_controller)` | `Inject<T>` com `T: FromConnection` (D16) |
| `Depends(make_csrf_token_dependency(**kw))` | `CsrfToken` (devolvido na resposta) + `Extension(CsrfTokenOptions { .. })` opcional (D17) |
| `Depends(make_signed_path_dependency(secret=, purpose=))` | `SignedPath` + `Extension(SignedPathAuth::new(secret, purpose)?)` |
| `dependencies=[Depends(make_flag_dependency(flags, name, **kw))]` | `.route_layer(make_flag_dependency(flags, name, FlagDependencyOptions { .. }))` (D32) |
| `token_type_allowed(p, a, strict=, legacy_claims=)` | `token_type_allowed(p, a, TokenTypeOptions { strict, legacy_claims })` |
