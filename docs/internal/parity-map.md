# Mapa de paridade: `tempest-fastapi-sdk` → `tempest-rust-sdk`

Base: `tempest-fastapi-sdk` **v1.0.0**, 52 módulos e
350.149 linhas de Python. Em Rust, cada extra do `pyproject.toml` vira uma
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
| 0.1 | `db` | 20175 | 147 | sqlite / postgres | sea-orm, sea-orm-migration | DatabaseManager, mixins, BaseRepository (CRUD, filtros, paginate, transaction/savepoint, soft delete) na 0.1; audit e outbox entregues (D39); escrita em lote, `F` e signals entregues (D61); webhook inbox e integrity entregues (D62); resolve, exists_excluding, changes_since e full-text entregues (D63); TenantScopedRepository entregue (D64); explain e slow_query entregues (D65); DatabaseBackup entregue (D66); EnumSync entregue (D67) |
| 0.1 | `api` | 19259 | 136 | (base) / http / prometheus / otel / oidc | axum, tower, http-body, utoipa, opentelemetry, opentelemetry_sdk, opentelemetry-otlp | app factory, run_server, TempestAPIRouter + raises/error_responses, handlers, RequestId, AccessLog, CORS, health, setup_tracing (`otel`) na 0.1; segurança HTTP na 0.2; Prometheus (`prometheus`, texto do `prometheus_client` escrito à mão) e router de logs entregues (D43); cotas (token bucket, plano) entregues (D68); clientes OAuth (Google, GitHub, OIDC) adiantados com o login social (D37), com o `token_verifier` offline (`OidcTokenVerifier`, feature `oidc`) entregue (D69) |
| 0.1 | `utils` | 12878 | 0 | (base) | — | porta sob demanda, junto com quem usa |
| 0.1 | `settings` | 9891 | 80 | settings | serde, fancy-regex (parser `.env` próprio, D5; D14) | BaseAppSettings, Environment/Server/Database/CORS/Log e os de infraestrutura (Redis, RabbitMQ, JWT, Upload, Token, Kafka, TaskIQ, Session, WebSocket) na 0.1, Auth/OAuth e a configuração das integrações (push, storage, genai, pagamentos, hostbridge, scraping); o cliente de cada integração chega com ela |
| 0.1 | `testing` | 6907 | 26 | tests | sea-orm (sqlite memory) | test database + ModelFactory na 0.1; `admin`, `schemas` (sobre o documento OpenAPI), `privacy` e os fakes de apify, e-mail, geo, Google Maps, LinkedIn, push, storage, RevenueCat e zap (D125), `genai` e `search` (D129); fakes de pagamento do contrato comum (D136, sem feature além de `testing`) e do Mercado Pago (D137) |
| 0.1 | `exceptions` | 4036 | 91 | (base) | thiserror, axum | base + HTTP genéricas + MessageCatalog/i18n na 0.1; as de domínio chegam com o módulo dono |
| 0.1 | `core` | 3396 | 56 | (base) | tracing, tracing-subscriber (JSON) | logging, request_id, redaction, layer timings, `alerting`, `sentry` (`before_send` sem depender do crate `sentry`, D23), trace_id/span_id e span do `Timed` (feature `otel`). `typed`/`strict_types`/`require_annotations` ficam fora: o compilador já faz |
| 0.1 | `schemas` | 1494 | 23 | (base) | serde, chrono, uuid, utoipa | BaseSchema, 4 paginações, busca, mixins de resposta, Link header, cursor |
| 0.1 | `services` | 659 | 4 | (base) | — | BaseService |
| 0.1 | `controllers` | 276 | 2 | (base) | — | BaseController |
| 0.2 | `auth` | 15791 | 96 | auth / mfa / webauthn / firebase | jsonwebtoken, argon2/bcrypt, totp-rs, p256, ed25519-dalek, rsa | JWT, hash, signup/activation/reset, MFA, login social OAuth/OIDC (D37), passkeys WebAuthn (CBOR/COSE do `fido2` portados, D41), páginas HTML, `FormCsrf`, introspecção e Firebase (JWKS, D48; `check_revoked`, D70) |
| 0.2 | `authz` | 1452 | 18 | (base) | — | autorização por objeto |
| 0.3 | `storage` | 8031 | 35 | storage (+ alias storage-encryption) / minio | aes-gcm, md-5, multer (via axum); S3: SigV4 próprio + quick-xml (D38) | local + criptografia em repouso + `local_router` entregues (D34); S3/MinIO com presign SigV4 byte a byte e `bucket_router` entregues (D38); tus (`LocalTusStore`, `S3TusStore`, `make_tus_router`) entregue (D40) |
| 0.3 | `sessions` | 2171 | 19 | sessions | redis | adiantado (D33): stores em memória e Redis (chave, valor e TTL do Python), `SessionAuth`, middleware, extractors e router; o usuário vem por `SessionUserLoader` |
| 0.3 | `sse` | 1518 | 12 | sse | axum (frames próprios, D29) | EventStream, SseBroker (memória ou AsyncRedisManager via trait SsePubSub), make_sse_router |
| 0.3 | `websockets` | 1159 | 8 | websocket | axum ws, tokio-tungstenite (dev) | heartbeat, hub, router, resolver JWT; opções com From<&WebSocketSettings> (D29) |
| 0.3 | `cache` | 939 | 5 | cache | redis | — |
| 0.3 | `flags` | 667 | 8 | (base) / cache / api | redis | adiantado (D32): backends em memória, ambiente, Redis e em camadas, `FeatureFlags`, guarda `make_flag_dependency` como `Layer`; sem rollout, como no Python |
| 0.4 | `tasks` | 8186 | 90 | tasks / tasks-redis | lapin, redis (já no crate; sem crate de cron, D44) | TaskQueue compatível com o TaskIQ byte a byte (memória, RabbitMQ sobre o `lapin`, Redis Streams), cron (porte do `pycron`, D44), agendador com lease do `redis-py`, retentativa, dead-letter, cancelamento, progresso e heartbeat entregues (D44); `JobStore`, estágios, `TaskDef`, `TaskMetrics`, hooks de ciclo de vida e as fachadas legadas fora (D44) |
| 0.4 | `queue` | 4776 | 30 | queue / queue-kafka / queue-nats / queue-redis | lapin (sem TLS, D42), futures-core | RabbitMQ entregue: publish, topologia, retry com atraso, dead-letter, dedup (memória e Redis), trace e replay, contrato contra RabbitMQ descartável (D42); transportes Redis, Kafka e NATS e `QueueMetrics` fora (D42) |
| 0.4 | `eventsourcing` | 2619 | 23 | db (SQL) / kurrentdb | sea-orm | store SQL, agregados, projeções e snapshots entregues (D39); KurrentDB fora: cliente gRPC, contrato sem servidor impossível (D39) |
| 0.5 | `cli` | 22691 | 0 | cli | clap, p256, rpassword | entregue (D45): `new`/`generate` (serviço axum em camadas), `secrets`, `check-config`, `doctor` e `user` (prompt de senha sem eco pelo `rpassword`) no builder `Tempest`; `mercado-pago simulate-webhook` (D135) e `fake-api` (D137); fora: `db` (Alembic; o schema vem do `sync-schema`), `permissions` (D20), `lint`, `openapi`, `serve`, `routes`, `shell` |
| 0.5 | `checks` | 719 | 16 | (base) | — | entregue (D43): registry, os cinco checks embutidos e `run_system_checks` sobre o trait `CheckContext` (settings ou objeto JSON); o `tempest check-config` entregue com a CLI (D45) |
| 0.6 | `admin` | 22058 | 122 | admin | minijinja, hmac, sha1, axum, sqlparser | núcleo entregue (D51): login com senha e TOTP, sessão em cookie assinado (`itsdangerous` byte a byte), dashboard, busca global, lista (busca, filtros, ordenação, paginação, ações em massa), export CSV/JSON, detalhe, criação, edição com versão otimista e exclusão, escopo de linha (D71) e chave estrangeira (select, autocomplete, filtro e validação no escopo do alvo, D72) e inlines (D74, formset editável D75) e muitos-para-muitos (D76) filtro de data (D77) `display_timezone` (D78) ações customizadas (D79), export XLSX (D81), `choices` (D83), `readonly_fields_for`/`validate_edit` (D84), duplicar registro (D85), `related_counts` (D86), `lenses` (D87), edição em massa (D88), `password_fields` (D89), impersonation (D90), o carimbo `created_by`/`updated_by` (D91) e o histórico `audit_model` com restauração (D92) a gravação de auditoria da edição em massa e do impersonation (D93) as ações com `schema=` (D94) e o `create_handler` (D95) e a importação CSV (D96) e XLSX (D97) e os campos de upload (D98) e as métricas (D99) e o console SQL (D100, `sqlparser` na feature `admin-sql`) e as páginas de tarefas e logs (D101) e o navegador de storage (D102, feature `storage`) e os mapas de localização (D104, feature `geo`) e o preset `manual_payout_admin` (D106) e as ações `mercado_pago_simulation` (D137), com os templates Jinja do Python no minijinja |
| 0.7 | `webpush` | 1967 | 11 | webpush | p256, aes-gcm, hmac (VAPID e `aes128gcm` próprios, D47) | reaberto e adiantado (D47): o `web-push` reprova na D9, VAPID ES256 e RFC 8291 escritos sobre RustCrypto; dispatcher com guard de egress, service, model e router |
| 0.7 | `push` | 1489 | 15 | webpush / firebase | rsa (RS256 do FCM), `HttpClient` | adiantado (D47): `DeviceService`, `make_push_router`, `WebPushTransport` e `FcmTransport` (FCM HTTP v1 sem SDK do Google, token OAuth RS256 próprio); APNs direto fora, como no Python |
| 0.7 | `privacy` | 1367 | 6 | db / storage | — | adiantado (D46): `SubjectGraph` sobre `TableMetadata` lido da entidade (export, count, erase, violations) e `SubjectObjectStorage` sobre o trait `SubjectStorageClient` |
| 0.7 | `alerts` | 1199 | 26 | (base) | — | feito (D23, D52): notifier, canal de e-mail sobre `AdminMailer`, `static_recipients`, `admin_recipients`, alerta de 5xx via `on_server_error` e `app_error_alert` |
| 0.7 | `app_errors` | 968 | 16 | db / api | — | feito (D52): schemas em todo build, tabela por `#[model(app_error)]`, `AppErrorService` e `make_app_error_router`; sem `make_app_error_model` (a entidade é um tipo) |
| 0.8 | `chat` | 4380 | 40 | db / api (+ sse) | — | feito (D59, D60): tabelas por `#[model]`, schemas, `ChatService` e `make_chat_router` com o stream SSE por membro; sem `make_*_model` (a entidade é um tipo) |
| 0.8 | `spreadsheet` | 2800 | 42 | spreadsheet (+ http) | rust_xlsxwriter, zip, quick-xml | feito (D56, D57, D58): `formats`, `styles`, `SheetWriter`, `reader` e o Google Sheets (`SheetExportClient`, `reqwest::Client` com `http`) |
| 0.8 | `wallet` | 2465 | 34 | db / api | — | feito (D54, D55): aritmética, `#[model(wallet_entry)]`/`wallet_balance`, `WalletLedger`, `WalletService::withdraw`, `claim_once`, `make_wallet_router` e o payout manual; ações do painel (D82) e o preset `manual_payout_admin` (D106) |
| 0.8 | `rooms` | 2365 | 47 | rooms | — | adiantado (D50): `RoomRegistry`, `RoomSession` sobre o trait `RoomPeer` e o servidor TCP; o router WebSocket e `make_jwt_room_identity_resolver` chegam com `websockets` |
| 0.8 | `share` | 2066 | 19 | share | — | adiantado (D50): schemas, página Open Graph e router com `og.png`, `ETag` e `304` sobre o trait `ShareCardRenderer`; o desenho do Pillow (card, frame, QR) fica fora |
| 0.8 | `reviews` | 779 | 11 | db / api | — | adiantado (D49): tabelas por `#[model(comment)]`/`#[model(rating)]`, `ReviewService` e `make_reviews_router`; sem `make_*_model` (a entidade é um tipo) |
| 0.8 | `artifacts` | 540 | 7 | db / minio | sha2 | feito (D53): `#[model(artifact_version)]`, `ArtifactRegistry`, manifesto e digests; `make_activate_artifact_action` com a feature `admin` (D80) |
| 0.8 | `text` | 466 | 10 | (base) | unicode-normalization | adiantado (D49): normalização com a tabela Unicode do Python, Levenshtein OSA e `FuzzyIndex` |
| 0.9 | `integrations` | 57227 | 7 | feature do extra Python do provedor | reqwest | subscriptions/revenuecat entregue (D108, feature `http`); places entregue (D116, features `geo` + `http`): `google_places` e `gmaps_scraper`; storage/google_drive entregue (D119, feature `google-drive`); scraping/apify (D117) e social/linkedin (D118) entregues, feature `http`; payment: contrato canônico (D121, sempre compilado) e stripe (D122, feature `http`) entregues; messaging/zap e messaging/zap_ws entregues (D120 e D126; `zap` com `http`, `ZapStream` com `http` + `websocket`); payment/openpix entregue (D134, feature `openpix`); payment/mercado_pago entregue (D135, feature `mercado-pago`); payment/adapters/openpix (D136) e payment/adapters/mercado_pago entregues (D137; rota com `api`, saque com `db`, simulação com `testing`) |
| 0.10 | `genai` | 32289 | 168 | genai-hosted / genai-ollama | reqwest | contratos (mensagens, traits, saída estruturada, tokens, cache, `BatchScheduler`, spans; sempre compilados) e provedores hospedados (`AnthropicGenerator`, `OpenAiCompatGenerator`, feature `genai-hosted`) entregues (D123); `genai.rag` entregue (D124; `http` para a web, `db` para o pgvector), menos `chroma`, `pdf` e o reranker local; `ollama` entregue (D127, feature `genai-ollama`); uso (`AiUsageStore`, `db`) e métricas (`GenAiMetrics`, `prometheus`) entregues (D129); pipeline de chat e router de texto, embeddings e RAG entregues (D131; `api`+`sse` para as rotas), menos as rotas de imagem, áudio e inventário e o `make_voice_router`; fala por HTTP entregue (D132: `OpenAiCompatSpeech` com `genai-hosted`, `OllamaSpeech` com `genai-ollama`, rotas `/tts` e, com `storage`, `/transcribe`); inferência local removida (D9) |
| 0.10 | `geo` | 19516 | 175 | geo (+ http / cache / sse / db) | geo | núcleo offline (D103, D105), sem crate nova: haversine, geometria, polyline, municípios do IBGE, `uf_centroid`/`extract_cep`, o mapa do Brasil em SVG, a grade decimal (`GridCellSchema`) e a estimativa de viagem offline; `BRLocationMixin`, `BRLocationSchema` e `br_location_distribution` com o mapa do admin (D104); `GeoPointMixin` e a busca por raio (`GeoRepositoryMixin`, `PostGISRepositoryMixin`, `haversine_distance_sql`, D107); roteamento OSRM, geocodificação Nominatim, cache (memória e Redis) e `cep_to_coordinate`/`resolve_br_coordinate` (D109); pedido de viagem em português (`parse_trip_intent`, `trip_vocabulary`, D110); posição ao vivo (`LivePositionStore`, `make_live_position_router`, D111); rede viária e casamento de GPS (`RoadGraph`, `load_road_graph`, `match_to_roads`, D112); trânsito da frota (`TrafficAggregator`, `make_traffic_router`, `MatchQualityTracker`, D113); ruas inferidas (`OffRoadDensity`, `infer_road_candidates`, D114); pontos de interesse (`PlacesBackend`, `OverpassPlacesBackend`, D115) |
| 0.10 | `agents` | 6891 | 81 | genai | — | laço, ferramentas tipadas, prontas e de busca em listas, saída estruturada, delegação, skills, memória, storage, router e ajudantes de teste entregues (D128; núcleo sem feature, `db` e `cache` para o que persiste, `api`+`sse` para o router, `geo` para a busca de municípios) |
| 0.10 | `mcp` | 1670 | 9 | fastmcp → mcp | rmcp | servidor (`McpServer`, `mount_mcp`, `McpAccess`, `mcp_principal`, `add_agent_tools`, `add_axum_routes`) e cliente (`McpToolset`, HTTP e subprocesso) entregues (D130, feature `mcp`); fora: resources, prompts e sessões |
| removido | `modelops` | 11112 | 125 | — | — | tooling Python de export/quantização (D9) |
| removido | `openapi` | 5519 | 16 | — | — | codegen de cliente Python, sem par no escopo Rust (D9) |
| removido | `ui` | 5430 | 1 | — | — | componentes Python → HTML, sem par em Rust (D9) |
| removido | `slides` | 3416 | 27 | — | — | sem crate madura de pptx (D9) |
| removido | `pdf` | 3039 | 56 | — | — | sem crate madura de HTML → PDF (D9) |
| removido | `hostbridge` | 2908 | 51 | — | — | sem caso de uso que justifique (D9) |
| removido | `ssr` | 2357 | 23 | — | — | idem `ui` (D9) |
| removido | `faces` | 1382 | 24 | — | — | `ort` sem versão estável (D9) |
| removido | `asyncapi` | 1348 | 11 | — | — | codegen de cliente WebSocket Python sobre o `openapi`, sem par no escopo Rust (D49) |
| removido | `vision` | 773 | 14 | — | — | `ort` sem versão estável (D9) |

## Peso por fase

- 0.1: 10 módulos, 78971 linhas
- 0.2: 2 módulos, 17243 linhas
- 0.3: 6 módulos, 14485 linhas
- 0.4: 3 módulos, 15581 linhas
- 0.5: 2 módulos, 23410 linhas
- 0.6: 1 módulos, 22058 linhas
- 0.7: 5 módulos, 6990 linhas
- 0.8: 8 módulos, 15861 linhas
- 0.9: 1 módulos, 57227 linhas
- 0.10: 4 módulos, 60366 linhas
- removido: 10 módulos, 37284 linhas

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
| `UFEnum` | `UfEnum` |
| `StateBR` | `StateBr` |
| `BRMapPoint` | `BrMapPoint` |
| `BRMapLegendEntry` | `BrMapLegendEntry` |
| `BRStateCountSchema` | `BrStateCountSchema` |
| `BRCityCountSchema` | `BrCityCountSchema` |
| `BRLocationDistributionSchema` | `BrLocationDistributionSchema` |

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
