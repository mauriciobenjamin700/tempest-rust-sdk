# Roadmap

Meta: **paridade com o `tempest-fastapi-sdk`**, com os mesmos nomes, a mesma
semântica e o mesmo contrato HTTP, na tradução fortemente tipada descrita em
[`docs/internal/decisions.md`](./docs/internal/decisions.md) (D3). O mapa por
módulo, com tamanho, feature e crates, está em
[`docs/internal/parity-map.md`](./docs/internal/parity-map.md).
A base do contrato é o `tempest-fastapi-sdk` **v1.0.0** (D73, 13/12/2026):
toda fixture é gravada nessa tag.

O roteiro repete o do `tempest-express-sdk`: primeiro a fundação, depois uma
fatia por release. O express chegou à paridade na 0.20.0. Módulo cuja lib
não passa na regra de suporte (D9, `make audit-crates`) não entra aqui.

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
  `CorsSettings`, `LogSettings`, `AuthSettings`, `OAuthSettings`; a
  configuração das integrações (só configuração, sem cliente):
  `WebPushSettings`, `FirebaseSettings`, `PushSettings`, `StorageSettings`,
  `GenAiSettings`, `HostedGenAiSettings`, `OpenPixSettings`,
  `MercadoPagoSettings`, `RevenueCatSettings`, `HostBridgeSettings`, Apify,
  LinkedIn, Zap, Google Drive/Places e GmapsScraper, com os `*_kwargs()`.
- **db** (`sqlite`, `postgres`): `AsyncDatabaseManager`; mixins de model;
  `BaseRepository` com `get`, `get_or_none`, `get_by_id`, `exists`, `first`,
  `list`, `search`, `paginate`, `cursor_paginate`, `add`, `add_all`,
  `update`, `delete`, `delete_many`, `soft_delete`, `restore`, `count`;
  `Filters` + `Q`; `transaction` e `savepoint`. Escrita em lote, `F` e
  signals (D61); webhook inbox e `parse_integrity_error` (D62); `resolve`,
  `exists_excluding`, `changes_since` e `full_text_search` (D63);
  `TenantScopedRepository` (D64); `explain_queries` e `SlowQueryLogger`
  (D65); `DatabaseBackup` (D66); `EnumSync` (D67), adiantados.
- **services / controllers**: `BaseService`, `BaseController`.
- **api**: `run_server` (bind `127.0.0.1` por default; o Python não tem app
  factory, então o Rust também não);
  `TempestApiRouter` com `raises`/`error_responses` no OpenAPI (utoipa +
  Scalar); exception handlers; `RequestIdMiddleware`; `AccessLogMiddleware`;
  CORS; `make_health_router`.
- **testing** (`tests`): banco SQLite em memória por teste e `ModelFactory`.
- **docs**: site bilíngue com o tutorial "primeiro serviço".

**Estado em 05/12/2026** (`[Unreleased]` do `CHANGELOG.md`): tudo acima
entrou, com teste de contrato contra fixture gravada do Python, menos o
tutorial "primeiro serviço". Mudou no caminho: o OpenAPI usa `Raises<...>` +
`error_responses` sobre o `utoipa` e serve o Swagger UI/ReDoc do FastAPI byte
a byte, sem Scalar; CORS é o `CorsLayer` próprio (port do `CORSMiddleware`).

## 0.2.0 — Auth e segurança HTTP

`auth`: JWT, hash de senha, signup/ativação/reset e MFA TOTP. `authz`.
Extractors `JwtUser`, `require_role` e `require_permission`. Rate limit em
memória e no Redis, body size, CSRF, idempotência, honeypot, graceful
shutdown, cookies e URL assinada.

**Adiantado em 05/12/2026:** hash bcrypt, política e geração de senha,
`JwtUtils` (HS256/384/512, tokens byte a byte do `PyJWT`), `token_types`,
os extractors `BearerToken`/`MfaToken` (D15), o `BodySizeLimitMiddleware`,
CSRF, honeypot e graceful shutdown (D17),
o `IdempotencyMiddleware`, URL assinada e cookies, o rate limit
(middleware e por rota, D19) e o `AttemptThrottle`, com os stores em memória
e, com a feature `cache`, no Redis. O fluxo de conta (D31) e a fatia de
senha e e-mail (D35: redefinição, troca de senha, troca, verificação e
recuperação de e-mail) também. As cotas (`quota.py`: token bucket,
`PlanRateLimitPolicy`, `MemoryQuotaStore`/`RedisQuotaStore`) entraram em
10/12/2026 (D68).
O MFA TOTP do fluxo de conta (enroll, desafio no login, recuperação,
`reauthenticate`) entrou em 06/12/2026 (D36).
O login social OAuth2/OIDC (Google, GitHub, OIDC genérico; callback, token
em mãos, vínculo por e-mail verificado) entrou em 06/12/2026 (D37),
adiantado da 0.7; o `token_verifier` offline (`OidcTokenVerifier`, JWK Set
com RS/PS/ES256/EdDSA, feature `oidc`) entrou em 10/12/2026 (D69).
As passkeys WebAuthn (registro com senha e MFA, login sem senha, lista e
remoção de credenciais, `revoke_user_passkeys` na recuperação de conta)
entraram em 06/12/2026 (D41), adiantadas da 0.7; atestação ficou de fora,
como no Python.
As páginas de login no servidor (login, MFA, cadastro, ativação, reenvio e
logout em HTML, mais as páginas dos links do e-mail com
`AUTH_BACKEND_LINKS`), o `FormCsrf`, a introspecção (`IntrospectionAuth`) e
o Firebase (`FirebaseAuth`, ID token RS256 contra o JWKS do Google)
entraram em 06/12/2026 (D48); o `check_revoked` do Firebase (`accounts:lookup`
com a conta de serviço) entrou em 10/12/2026 (D70).
Falta o resto da lista acima.

## 0.3.0 — Infra de request

`cache` (adiantado em 05/12/2026: `AsyncRedisManager`, `cached`,
`CacheInvalidator` e os stores Redis, D27/D28), `sessions` (adiantado em
05/12/2026, D33), `sse` (adiantado em 06/12/2026: `ServerSentEvent`, `EventStream`, `SseBroker` e `make_sse_router`, D29), `websockets` (adiantado em 06/12/2026: `heartbeat`, `WebSocketHub`, `make_websocket_router` e `make_jwt_bearer_resolver`, D29), `flags` (adiantado em 05/12/2026: backends,
`FeatureFlags` e `make_flag_dependency`, D32), `storage` (local,
criptografia em repouso e `local_router` adiantados em 05/12/2026, D34; S3/MinIO
com presign SigV4 e `bucket_router` adiantados em 06/12/2026, D38; tus com
`LocalTusStore`, `S3TusStore` e `make_tus_router` adiantado em 06/12/2026, D40), email (`lettre` + `minijinja`), cliente HTTP
com retry e circuit breaker, e webhooks (sender, verifier, inbox).

## 0.4.0 — Mensageria e consistência

`queue` (RabbitMQ, Kafka, NATS, Redis; RabbitMQ adiantado em 06/12/2026, D42; os
transportes Redis, Kafka e NATS ficaram de fora, D42), `tasks` (TaskIQ byte a byte;
memória, RabbitMQ e Redis Streams, cron e agendador com lease adiantados em 06/12/2026,
D44; `JobStore`, estágios e `TaskMetrics` ficaram de fora, D44), outbox + relay,
audit log, `eventsourcing` (outbox + relay, audit log e `eventsourcing` SQL
adiantados em 06/12/2026, D39; o KurrentDB ficou de fora, D39).

## 0.5.0 — Operação

Prometheus (adiantado em 06/12/2026, feature `prometheus`, formato do
`prometheus_client` escrito à mão, D43), OpenTelemetry, router de logs e
`checks` (adiantados em 06/12/2026, D43), explain e slow query (adiantados
em 10/12/2026, D65), backup (adiantado em 10/12/2026, D66, sem o `tempest
db backup`), sync de enum (adiantado em 10/12/2026, D67, sobre o schema
sync) nas migrations e a CLI `tempest` (adiantada em
06/12/2026, D45: `new`, `generate`, `secrets`, `check-config`, `doctor` e
`user`; `db` ficou de fora, o schema vem do `sync-schema`).

## 0.6.0 — Admin

Painel server-rendered (`minijinja` sobre os templates do Python): CRUD
derivado do model, filtros, ações em lote, export/import, RBAC e trilha de
auditoria. **Núcleo adiantado em 06/12/2026 (D51):** login com senha e TOTP,
sessão em cookie assinado, dashboard, busca global, lista (busca, filtros,
ordenação, paginação, ações em massa), detalhe, criação, edição com versão
otimista, exclusão e política de acesso por model; o export CSV/JSON da
lista veio na segunda fatia, o escopo de linha (`row_scope`, D71) em
10/12/2026 e as chaves estrangeiras (select, autocomplete, filtro e
validação no escopo do alvo, D72) em 13/12/2026, e os inlines (só leitura,
D74, e formset editável, D75) e o muitos-para-muitos (D76) o filtro de data (D77) e o
`display_timezone` (D78) e as ações customizadas (D79) em
13/12/2026, e o export XLSX (D81, com a feature `spreadsheet`), `choices`
(D83), as travas por linha (D84), duplicar registro (D85) e a contagem de
filhos `related_counts` (D86), as abas `lenses` (D87) e a edição em massa
`bulk_edit_fields` (D88), as senhas `password_fields` (D89), o "entrar
como" `impersonate` (D90), o carimbo `created_by`/`updated_by` (D91) e o
histórico `audit_model` com restauração (D92) e a gravação de auditoria
pela edição em massa e pelo impersonation (D93) e as ações com formulário
de entrada `schema=` (D94) e o `create_handler` (D95) e a importação CSV
(D96), a importação XLSX (D97), os campos de upload (D98), as métricas
(cartões do dashboard e áreas de indicadores, D99), o console SQL (D100,
feature `admin-sql`), as páginas de tarefas e logs (D101) e o navegador
de storage (D102, feature `storage`) e os mapas de localização (D104,
feature `geo`) em 14/12/2026.
Falta: nada do mapa da D51.

## 0.7.0 — Identidade e notificação

OAuth2/OIDC (Google, GitHub, OIDC genérico; adiantado em 06/12/2026, D37), WebAuthn (adiantado em 06/12/2026, D41), `push` e `webpush` (Web Push e FCM; adiantados em 06/12/2026, D47),
`privacy` (LGPD/GDPR; adiantado em 06/12/2026, D46), `app_errors` e `alerts`.

**Adiantado em 05/12/2026:** `alerts` (D23): `AlertNotifier` (deduplicação
por *fingerprint* e teto por origem sobre o `ThrottleBackend`, com queda para
a memória), `EmailAlertChannel` sobre o trait `AdminMailer`,
`static_recipients`, `server_error_alert` / `make_server_error_alert` e o
`on_server_error` do `register_exception_handlers`; `AlertSettings`; no
`core`, `AppErrorSeverityEnum` e o `make_sentry_before_send`. Ficam para
depois: `app_error_alert` (com o `app_errors`), `admin_recipients` (com o
model de usuário) e o `EmailUtils` concreto que implementa o `AdminMailer`.

**Fechado em 09/12/2026 (D52):** `app_errors` (schemas, `#[model(app_error)]`,
`AppErrorService`, `make_app_error_router`), `app_error_alert` e
`admin_recipients`. Com isso a 0.7 está completa.

## 0.8.0 — Módulos de domínio

`chat`, `rooms`, `reviews`, `wallet`, `share`, `text`, `artifacts` e
`spreadsheet`.

**Adiantado em 06/12/2026 (D49):** `text` (normalização com a tabela
Unicode do Python, Levenshtein OSA, `FuzzyIndex`) e `reviews` (tabelas por
`#[model]`, `ReviewService`, `make_reviews_router`). `asyncapi` saiu do
roadmap: o módulo Python gera código de cliente WebSocket Python, como o
`openapi` (D9, D49).

**Adiantado em 06/12/2026:** `rooms` e `share` (D50). `rooms` com o
registry, o protocolo e o servidor TCP; o endpoint WebSocket chega com o
porte de `websockets`. `share` com schemas, página e router; o desenho do
Pillow (cartão, moldura, QR) ficou de fora.

**Em 09/12/2026:** `artifacts` (D53): tabela por `#[model(artifact_version)]`,
`ArtifactRegistry`, manifesto e digests memorizados. A ação de admin
`make_activate_artifact_action` chegou em 14/12/2026 (D80).
`wallet` (D54, D55), completo: aritmética em basis points, ledger, saque Pix,
router e payout manual; as ações do painel (D82) e o preset
`manual_payout_admin` (D106). `spreadsheet` (D56–D58), completo: formatos,
tema, `SheetWriter`, a leitura (`read_xlsx` e família) e o Google Sheets.
`chat` (D59, D60), completo: as cinco tabelas por `#[model]`, schemas,
`ChatService` e `make_chat_router` com o stream SSE por membro.

## 0.9.0 — Integrações

Uma feature por provedor: messaging (Zap, Telegram, Twilio), payment
(OpenPix, Mercado Pago, RevenueCat), places, scraping, social, storage
(Google Drive) e subscriptions.

**Em 15/12/2026:** `integrations::subscriptions::revenuecat` (D108), atrás da
feature `http` (o extra do Python): os cinco enums, os sete schemas com `extra` e
exclusão de `subscriber_attributes`, `normalize` / `SubscriptionSnapshot`,
autenticação `Authorization` e HMAC (`verify_authorization`, `verify_signature`,
`sign_payload`, `parse_signature_header`, `parse_webhook`), extractor
`RevenueCatWebhookDelivery` + `RevenueCatWebhookVerification` (`api`),
`make_revenuecat_webhook_router` sobre `WebhookInbox` (`api` + `db`) e
`RevenueCatClient` (`GET /v1/subscribers/{app_user_id}`). Contrato em
`tests/revenuecat_contract.rs`.

**Em 22/12/2026:** `integrations::places` (D116), atrás de `geo` + `http`:
Google Places (`GooglePlacesClient`) e o scraper do Google Maps
(`GmapsScraperClient`), os dois um `PlacesBackend`; e
`integrations::storage::google_drive` (D119), feature `google-drive`: upload
numa pasta do Drive por conta de serviço (`GoogleDriveUploadStorage`); e, com
`http`, `integrations::scraping::apify` (D117: `ApifyClient`,
`InstagramApifyScraper`) e `integrations::social::linkedin` (D118:
`LinkedInOAuthClient`, `LinkedInClient`); e o contrato de pagamento em
`integrations::payment` (D121: `PixProvider`, `PixRefundProvider`,
`CardProvider`, `PixProviderRouter`, `confirm_pix_payment`), sempre compilado,
com `integrations::payment::stripe` (D122: `StripeClient`) atrás de `http`; e o
WhatsApp em `integrations::messaging::zap` (D120: `ZapClient`, `ZapInbox`,
routers), com `http`, `api` e `db`.

O WebSocket do zap-api, `ZapStream` (D126), veio em seguida, com `http` +
`websocket`.

Os pagamentos ficaram para a versão 0.3.0 do crate. `integrations::payment::openpix`
(D134), feature `openpix`: `OpenPixClient` com as 125 operações, gerado do Python,
mais dinheiro, eventos e webhook. `integrations::payment::mercado_pago` (D135), feature
`mercado-pago`: `MercadoPagoClient` com as 132 operações, do mesmo gerador, e o comando
`tempest mercado-pago simulate-webhook`.

Os adapters da OpenPix no contrato comum (D136: `OpenPixPixProvider`,
`OpenPixPayoutProvider`) e os fakes `FakePixProvider`, `FakeCardProvider` e
`FakePayoutProvider`.

Os adapters do Mercado Pago (D137: `MercadoPagoPixProvider`,
`MercadoPagoCardProvider`, `make_mercado_pago_router`), o simulador, as ações do
painel e o `tempest mercado-pago fake-api`. Com isso os pagamentos estão completos.

**Em 22/12/2026:** os fakes de `testing` (D125) para apify, e-mail, geo, Google
Maps, LinkedIn, push, storage, RevenueCat e zap, com `admin_login` e as
verificações `assert_schema_metadata` e `assert_subject_graph_valid`.

## 0.10.0 — IA

`mcp` (rmcp), `genai` (provedores hospedados e Ollama), `agents` e `geo`.

**Em 22/12/2026:** os contratos de `genai` e os provedores hospedados (D123):
Anthropic e a API de chat da OpenAI (OpenAI, Gemini, DeepSeek, vLLM), com a
feature `genai-hosted`; e `genai::rag` (D124): divisão de texto, busca híbrida,
busca na web e, com `db`, os vetores e a memória de chat em pgvector. O
`genai::ollama` (D127, feature `genai-ollama`) usa um daemon Ollama para texto,
ferramentas e embeddings. O
`agents` (D128) conduz qualquer um desses backends com ferramentas, orçamento,
busca em listas, memória e router. O consumo tem dois registros (D129): a
tabela de uso por chamada (`AiUsageStore`, `db`) e as métricas do Prometheus
(`GenAiMetrics`, `prometheus`). O
`AiChatPipeline` (D131) junta moderação, memória, web e ferramentas num turno de
chat, e `make_ai_chat_router` e `make_genai_router` levam tudo ao HTTP.
A fala por HTTP (D132) transcreve e sintetiza na API da OpenAI
(`OpenAiCompatSpeech`) e no Ollama (`OllamaSpeech`),
e o `make_genai_router` a publica em `/transcribe` e `/tts`.
O `mcp` (D130, feature `mcp`) serve essas
ferramentas e rotas escolhidas num endpoint, e traz as de outro servidor para um
agente.

**Adiantado em 14/12/2026:** o núcleo offline de `geo` (D103), feature
`geo`: `haversine_km`, a geometria esférica, o codec de *polyline*, os 5571
municípios do IBGE (código, nome, busca tolerante a erro e em texto livre,
`resolve_br_municipality`), `uf_centroid`, `extract_cep` e o mapa do Brasil
por estado (`render_br_map_svg`, `br_map_legend`, `uf_at`), mais os estados de
`utils.locations` em `tempest_rust_sdk::locations`; depois, a grade decimal
(`GridCellSchema`, `generate_grid`, `neighbor_cells`) e a estimativa de
viagem offline (`estimate_travel`, `estimate_route_through`) (D105);
`BRLocationMixin`, `BRLocationSchema` e `br_location_distribution` vieram com
o mapa de localização do admin (D104), e o `GeoPointMixin` com a busca por
raio (`GeoRepositoryMixin`, `PostGisRepositoryMixin`, `haversine_distance_sql`)
em 20/12/2026 (D107). **Em 20/12/2026 (D109):** roteamento (OSRM:
`RoutingBackend`, `OsrmBackend`), geocodificação (Nominatim:
`GeocodingBackend`, `NominatimBackend`, `GeocodeAddress`, `GeocodeResult`),
cache de geocodificação (`CachedGeocodingBackend`, `GeocodeCacheStore`,
`InMemoryGeocodeCacheStore`, `RedisGeocodeCacheStore`) e os helpers BR
(`cep_to_coordinate`, `resolve_br_coordinate`). **Em 21/12/2026
(D110):** o pedido de viagem em português (`parse_trip_intent`,
`TripCityIndex`, `build_trip_city_index`, `trip_vocabulary`) e **(D111):** a
posição ao vivo (`LivePositionStore`, `make_live_position_router`, com
`cache` + `sse`) e **(D112):** a rede viária e o casamento de GPS (`osm`,
`road_graph`, `map_matching`) e **(D113):** o trânsito da frota (`traffic`,
`traffic_router`, `match_quality`) e **(D114):** as ruas inferidas da frota
(`road_inference`) e **(D115):** os pontos de interesse (`places`), que fecham
o módulo.
