# Changelog

Formato [Keep a Changelog](https://keepachangelog.com/pt-BR/1.1.0/). Versão
segue [SemVer](https://semver.org/lang/pt-BR/).

## [Unreleased]

### Alterado

- `scripts/python_sdk.sh` passa a fixar `TAG="v1.14.0"` do `tempest-fastapi-sdk`
  (antes `v1.0.0`), com os scripts de geração e gravação de fixtures ajustados
  para os módulos extraídos para `tempest-common`, `tempest-workers`,
  `tempest-integrations`, `tempest-agents` e `tempest-geo`.
- `scripts/geo_roads_fixtures` (`scripts/python_geo_roads_fixtures.py`) passa a
  ler a cópia versionada `scripts/data/map_matching_parity.json` (idêntica à do
  `tempest-fastapi-sdk` `v1.0.0` e do `tempest-geo` `v0.3.0`), já que o arquivo
  saiu do `tempest-fastapi-sdk` na `v1.3.5`.
- `docs/internal/decisions.md` (D37) atualiza o caminho de
  `tempest_fastapi_sdk/api/oauth.py` para `tempest-common`
  (`tempest_common/security/oauth/clients.py` e `oidc.py`).
- As fixtures commitadas em `crates/tempest-rust-sdk/tests/fixtures/` e os
  assets gerados continuam em `v1.0.0` até que as mudanças de comportamento e
  schema da `v1.1..v1.14` do SDK Python sejam portadas para o Rust.

## [0.3.0] — 2026-12-23

Base do contrato: `tempest-fastapi-sdk` v1.0.0. Entram os pagamentos pela OpenPix
e pelo Mercado Pago. Continua fora o que roda modelo de IA dentro do processo (D9).

**Atualizar da 0.2.0 não exige mudança no código.**

**OpenPix e Mercado Pago não foram testados contra uma conta real**: a paridade é
com as requisições e respostas do SDK Python. Teste com valor baixo antes de
produção.

### Adicionado

- `integrations::payment::openpix` (D134, feature nova `openpix`, que liga a `http`):
  `OpenPixClient` com as 125 operações da API e os 686 tipos do documento,
  `OpenPixEnvironmentEnum`, `OpenPixEventEnum`, `to_cents`, `reais_to_cents`,
  `cents_to_reais`, `webhook_verifier`, `decode_public_key`, `parse_event` e, com `api`, o
  extrator `OpenPixWebhookEvent` com `Extension(OpenPixWebhookVerification)`. Escrita que pode
  ser aplicada duas vezes sai uma vez só, qualquer que seja a `RetryPolicy`. Novos:
  `PaymentClientError` e `RsaWebhookSignatureVerifier` (`RSAWebhookSignatureVerifier`, em
  `webhooks`, com a mesma feature).
- `integrations::payment::mercado_pago` (D135, feature nova `mercado-pago`, que liga a `http` e `settings`):
  `MercadoPagoClient` com as 132 operações da API e seus tipos; conversão
  exata entre centavos e os reais do Mercado Pago (`to_cents`, `from_cents`,
  `format_amount`), tópicos (`MercadoPagoEventEnum`) e webhook verificado:
  `verify_signature`, `sign_manifest`, `parse_notification` e, com `api`, o
  extrator `MercadoPagoWebhookEvent`.
- `tempest mercado-pago simulate-webhook` (features `cli` e `mercado-pago`):
  assina uma entrega e a manda para o serviço local.
- `integrations::payment::adapters` (D136, feature `openpix`): `OpenPixPixProvider` (cobrança,
  estorno e webhook pelo contrato `PixProvider`) e `OpenPixPayoutProvider` (saque da carteira).
  Em `testing::fakes`, sem feature além de `testing`: `FakePixProvider`, `FakePixWebhookEvent`,
  `FakeCardProvider` e `FakePayoutProvider`. Webhook ou resposta da OpenPix com metade de um
  emoji (`"\ud83d"` sozinho) agora é lido, com `U+FFFD` no lugar.
- `integrations::payment::adapters` (D137, feature `mercado-pago`):
  `MercadoPagoPixProvider` e `MercadoPagoCardProvider` pelo contrato de
  pagamento, `mercado_pago_provider_for` e, com `api`,
  `make_mercado_pago_router` (webhook e, com `db`, saque).
- Mercado Pago simulado, com `testing`: `FakeMercadoPagoOrdersApi`,
  `MercadoPagoSimulator`, as rotas `/dev/mercado-pago`, as ações
  `mercado_pago_simulation_actions` do painel (`admin`) e
  `tempest mercado-pago fake-api` (`cli` e `api`). Recusado fora de
  `ENV=development` e `ENV=test`.

### Alterado

- Um campo `dict[str, Any]` de schema perde os espaços nas pontas das chaves,
  como no Python.
- O texto do erro de UUID, e-mail e enum das integrações não repete mais o valor
  recebido.

## [0.2.0] — 2026-12-22

Base do contrato: `tempest-fastapi-sdk` v1.0.0. Fora desta versão: OpenPix e
Mercado Pago, e o que roda modelo de IA dentro do processo (D9).

**Atualizar da 0.1.0 exige mudança no código.** As quebras estão marcadas com
**Quebra** nos itens abaixo. As que mais aparecem:

- a feature `minio` virou `s3`, os tipos `*Minio*` viraram `*S3*`, e uma
  variável `MINIO_*` ainda definida impede a carga dos settings;
- os segredos dos settings são `SecretStr`, não `String`;
- `StorageError::S3` saiu: use `Refused`, `Unavailable` ou `ObjectNotFound`;
- `AdminEntity` tem métodos obrigatórios novos, e várias structs de opções
  têm campos novos: complete o literal com `..Default::default()` onde houver.

### Alterado

- O `Debug` de `AnthropicKwargs`, `OpenAiKwargs`, `OpenAiSpeechKwargs`,
  `DeepSeekKwargs`, `GeminiKwargs` e `HostedGenAiKwargs` não mostra mais a chave.
- `HostedProvider` e `GOOGLE_EFFORT_VALUES` moram em `genai`; os caminhos em
  `settings` continuam valendo.
- `ManualPayoutServiceOptions` ganha `clock: Option<UtcClock>`, usado pelas
  ações do admin para carimbar `completed_at`, `rejected_at` e `updated_at`
  com o relógio do painel; `edit_submit` passa o nome dos arquivos enviados
  em `upload_fields` no `FormValues` de `validate_edit`; `#[model]` ordena
  as colunas dos tipos de tabela antes das colunas de `BaseModel`, como o
  mapper do SQLAlchemy (D106).
- `AdminColumn` ganha `unique` (lido do `ColumnDef` do SeaORM).
- `AdminActionContext` ganha `uuid_factory`; `AdminEntity` ganha o
  método obrigatório `count_in`; `AdminModel::creates()` também conta o
  `create_handler`.
- `#[derive(Schema)]` também implementa `SchemaFields`, e `FromInput`
  ganha `input_kind` e `input_text` (com default).
- `AdminEntity` ganha os métodos obrigatórios `count_by`, `update_many` e
  `audit_redacted`; `update_many` recebe `audit: Option<AdminAuditWrite>`.
- `admin::build_form_fields` e `admin::parse_submission` ganham `only`,
  as colunas que o formulário lê (`None` para todas), como o Python.

### Adicionado

- `integrations::messaging::zap` (D120, feature `http`): o gateway de WhatsApp
  zap-api. `ZapClient` com os 27 métodos do Python, `zap_http_client`, todos os
  schemas com as restrições do documento OpenAPI, `webhook_verifier` e
  `is_forward_transition`. Com `api`, o extractor `ZapWebhookDelivery` e o
  `make_zap_webhook_router`. Com `db`, o `ZapInbox` sobre as tabelas
  `#[model(..., zap_inbound_message)]` e `#[model(..., zap_delivery)]`; com
  `api` e `db`, o `make_zap_inbox_router`. `ZapSendFailedException`
  (`502 ZAP_SEND_FAILED`). Em `messaging::zap_ws`, os frames do WebSocket. O `Debug` de `ZapHttpKwargs` não mostra mais a chave.
- `genai` (D123): os contratos de geração, sempre compilados. Mensagens e
  chamadas de ferramenta em tipos fechados (`ChatMessage`, `ToolCall`), os
  traits `ChatBackend`, `ToolCallingBackend`, `TextBackend`,
  `ChatStreamingBackend`, `ToolStreamingBackend`, `StructuredTextBackend`,
  `StructuredCompletionBackend`, `SupportsEmbed` e `SupportsRetrieve`,
  `GenerationConfig`, `TokenUsage` e `truncate_messages`, `parse_structured`,
  `generate_structured_list`, `HostedApiError`, `cached_generate`,
  `BatchScheduler` e `GenAiSpan`. O `RedisGenerationCache` pede `cache`; os
  spans saem com `otel`.
- Feature `genai-hosted` (D123): `AnthropicGenerator`, `OpenAiCompatGenerator`
  (OpenAI, Gemini, DeepSeek, vLLM), `OpenAiCompatEmbedder` e `hosted_generator`,
  que escolhe o provedor pelo id do modelo. Os `*Kwargs` de `HostedGenAiSettings`
  viram as opções com `.into()`.
- `Schema::model_json_schema()` e `Schema::schema_name()`: o `derive(Schema)`
  gera o JSON Schema do struct, igual ao do Pydantic, com o atributo novo
  `description = "..."`. `FromInput` ganha `json_schema` e `json_default`, com
  padrão.
- `genai::rag` (D124): a camada de RAG que não roda modelo. Sem feature:
  `chunk_text`, `build_context`, `reciprocal_rank_fusion`, `Bm25Okapi`,
  `Retriever`, `HybridRetriever`, `InMemoryVectorStore`, `SemanticNameIndex`,
  `HybridNameIndex`, `rank_hits`, os traits `SupportsRerank` e `VectorStore`, e
  `RagError`, que vira `AppError`. Em `genai::`, `cosine_similarity`,
  `EmbeddingPrefixes`, `NOMIC_EMBED_TEXT_PREFIXES` e
  `MULTILINGUAL_E5_PREFIXES`. Com `http`:
  `SearxngBackend`, `WebSearch` e `ContentExtractor`, que recusa endereço
  privado também depois de um redirecionamento. Com `db`: `PgVectorStore` e
  `PgChatMemory` sobre pgvector. `SupportsEmbed` ganha `model_id` (com default)
  e `GenAiSpan::attribute` aceita número e booleano, além de texto.
- `genai::ollama`, feature `genai-ollama` (D127): `OllamaGenerator` (texto,
  conversa, stream, ferramentas e resposta em struct) e `OllamaEmbedder` (com
  prefixos e lotes) sobre um daemon Ollama. `think`, `truncate` e `images` por
  chamada em `OllamaCallOptions`; os erros são `OllamaError`, em
  `GenAiError::Ollama`. Aviso no log quando o daemon corta o prompt.
- `agents` (D128): `Agent` conduz um `Arc<dyn ChatBackend>` com ferramentas até a
  resposta, com orçamento de passos, tempo e chamadas, stream de eventos e um
  `AgentRun` com o trace. Sem feature: `typed_tool` (struct com `Schema` e handler
  async), `text_tool`, `AgentTool`, as ferramentas prontas sobre traits,
  `name_search_tool` sobre qualquer índice de nomes,
  `run_structured`, `run_until`, `refine`, `agent_tool`, `team_tools`, `Skill`,
  `scratchpad_tools`, `fact_tools`, `facts_prompt`, `recall_prompt`, `PathRoot` e
  `InMemoryAgentRunSink`. Com `db`: `DbFactStore`, `DbAgentRunSink` e os kinds
  `agent_fact` e `agent_run` do `#[model]`. Com `cache`: `RedisFactStore`. Com
  `api` e `sse`: `make_agent_router`. Com `geo`: `municipality_search_tool`. O
  `WebSearch` entra direto em `web_search_tool` e o `PgChatMemory` em
  `recall_prompt`. Em `genai`: `Tool`, `ToolError`,
  `ModerationBackend`, `RuleModerator` (`new` devolve `Result`) e os traits de imagem, fala, visão e busca na
  web. Em `testing`: `ScriptedBackend`, `FailingBackend` e as verificações de
  execução.
- `genai::AiUsageStore` (D129, feature `db`): o custo de cada chamada numa tabela
  sua, declarada com `#[model(..., ai_usage)]`. `record` e `record_duration`
  gravam; `totals`, `by_service`, `per_day` e `top_subjects` somam, sobre um
  `UsageWindow` que diz de quem são as linhas. O preço não vai para o banco: o
  custo sai dos tokens na leitura.
- `genai::GenAiMetrics` (D129, feature `prometheus`): requisições, latência e
  tokens por modelo e operação, com os nomes, labels e buckets do Python. O
  `OpenAiCompatGenerator`, o `OllamaGenerator` e o `OllamaEmbedder` ganham a opção
  `metrics`; em volta de outra chamada, use `GenAiMetrics::track`.
- `testing::fakes` (D129): `FakeTextBackend`, `FakeToolStreamingBackend`,
  `FakeStructuredBackend` e `FakeModerationBackend` (só `testing`) e
  `FakeWebSearchBackend` (`http`), que implementam os traits do `genai`.
- `genai::AiChatPipeline` (D131): um turno de chat do começo ao fim. `respond` e
  `stream` filtram a mensagem e o histórico, lembram o que a pessoa já disse
  (`SupportsChatMemory`, que o `PgChatMemory` implementa), consultam a web, rodam
  ferramentas, filtram a resposta e guardam o turno. Com `api` e `sse`:
  `make_ai_chat_router`, com o dono da memória resolvido antes de o corpo ser lido,
  e `make_genai_router` (`/generate`, `/generate/stream`, `/chat`, `/embed` e
  `/rag`), com os tetos de `GenAiRequestLimits`.
- `mcp`, feature `mcp` (D130): Model Context Protocol dos dois lados.
  `mount_mcp` serve um `McpServer` num app axum, com `McpAccess` (quem entra),
  `mcp_principal`, `Host` e `Origin` conferidos e corpo limitado.
  `add_agent_tools` expõe as ferramentas de `agents` e `add_axum_routes`, rotas
  escolhidas do documento OpenAPI, com a credencial de quem chamou. `McpToolset`
  leva as ferramentas de outro servidor (HTTP ou subprocesso) a um `Agent`. Nova
  dependência opcional `rmcp`.
- `genai`, fala por HTTP (D132): `OpenAiCompatSpeech` (`genai-hosted`) transcreve
  (`transcribe`, com o tempo de cada palavra) e fala (`synthesize`,
  `synthesize_stream`) na API da OpenAI, e `ollama::OllamaSpeech` (`genai-ollama`), num
  daemon (`transcribe`, `synthesize`, `stream_speech`, `speech_response`, `voices`,
  `fix_streamed_wav_sizes`). Áudio acima de `max_upload_bytes` não é enviado, e áudio
  cortado é erro. Novos: `StreamingSpeechSynthesizer`, `PcmAligner`, `LanguageEnum`,
  `TranscribeOptions::filename` e `GenAiError::Refused`, que responde `422` ou `413`.
  `make_genai_router` ganha `/tts` (`text_to_speech`) e, com `storage`, `/transcribe`
  (`speech_to_text`), que para de ler o upload em `max_upload_bytes`
  (`UploadTooLargeException`, `413`).
- `testing::fakes` (D125): substitutos em memória para os terceiros de um serviço,
  porte de `tempest_fastapi_sdk.testing.fakes`: `FakeEmailUtils`,
  `FakeObjectStorageClient`, `FakePushDispatcher`, `FakeZapClient`,
  `FakeLinkedInClient`, `FakeRevenueCatClient`, `FakeApifyClient`,
  `FakeGeocodingBackend`, `FakeRoutingBackend`, `FakePlacesBackend` e
  `FakeGmapsScraperClient`, mais `make_zap_inbound`, `make_zap_status` e
  `sign_zap_webhook`. Onde a aplicação recebe um trait, o fake o implementa;
  onde recebe um cliente concreto, `client()` (ou `mailer()`) entrega o cliente
  real respondido dentro do processo. Em `testing` entram também `admin_login`,
  `admin_csrf_token`, `assert_schema_metadata`, `schema_metadata_findings` e
  `assert_subject_graph_valid`. `storage::download_overrides` passa a existir
  com a feature `storage`, sem precisar da `s3`.
- `integrations::messaging::zap_ws::ZapStream` (D126, features `http` +
  `websocket`): a conexão WebSocket do zap-api. `ZapStream::connect` abre com a
  chave no `x-api-key`, `send` manda um frame, `receive` e `next` leem os do
  gateway, e `close` (ou descartar o valor) fecha. Mesmos limites do Python:
  10 s para abrir, ping a cada 20 s, 1 MiB por mensagem, 16 na fila. Não
  reconecta. A chave não segue redirect, ao contrário do Python v1.0.0.
  `tokio-tungstenite` 0.29 passa a dependência direta e opcional, na versão que
  o axum já usa.
- `integrations::payment` (D121): o contrato canônico de pagamento. Cobrança Pix
  (`PixProvider`, `PixCharge`), estorno idempotente (`PixRefundProvider`),
  cartão (`CardProvider`), webhook (`PixWebhookProvider`), migração gradual de
  provedor (`PixProviderRouter`) e a confirmação que autoriza liberar o pedido
  (`confirm_pix_payment`). Exceções `PixRefundExceedsBalanceException` e
  `PixRefundReferenceConflictException`. O contrato de payout continua no mesmo
  caminho.
- `integrations::payment::stripe` (D122, feature `http`): `StripeClient` com nove
  recursos, chave de idempotência em toda escrita e paginação; `to_minor_units`
  e `from_minor_units` para qualquer moeda; webhook verificado pelo extrator
  `StripeWebhookEvent` (com `api`) e os 265 tipos de evento em `StripeEvent`.
- `decimal::Decimal`, sempre compilado: o `GridDecimal` do `geo` saiu de lá e
  continua exportado com o nome antigo.
- `http_client::form_encode`: corpo aninhado em notação de colchetes.
- `integrations::scraping::apify` (D117), feature `http`: execução síncrona de
  qualquer actor (`ApifyClient`, `ApifyClientProtocol`, `apify_http_client`,
  `ApifyHttpClientOptions`, `normalize_actor_id`), o scraper do Instagram
  (`InstagramApifyScraper`, `InstagramProfileSchema`, `InstagramPostSchema`) e
  a normalização de handle sem rede (`extract_instagram_username`,
  `instagram_profile_url`). `ApifyRequestException` (`502`).
- `integrations::social::linkedin` (D118), feature `http`: OAuth 2.0
  (`LinkedInOAuthClient`), posts e imagens (`LinkedInClient`,
  `linkedin_http_client`), os schemas e enums do Python e `LinkedInError`.
  `LinkedInApiException`, `LinkedInUnauthorizedException`,
  `LinkedInForbiddenException` (`502`) e `LinkedInRateLimitException` (`503`).
- Google Drive como destino de upload, feature `google-drive` (D119):
  `integrations::storage::google_drive` traz `GoogleDriveUploadStorage`
  (implementa `UploadStorage`), `GoogleDriveClient` (upload resumível com
  retomada, `Retry-After` e backoff), `ServiceAccountTokenProvider` e o trait
  `AccessTokenProvider`. Novas exceções: `GoogleDriveException`,
  `GoogleDriveFolderNotFoundException`, `InvalidFileTypeException` e
  `PresignedUrlUnsupportedException`. `UploadStorage` e `UploadResult` também
  saem por `integrations::storage`, sem exigir `admin`. Contrato em
  `tests/google_drive_contract.rs`.
- `integrations::places` (D116, features `geo` + `http`): Google Places API (New) v1
  (`GooglePlacesClient`, `google_places_http_client`, `parse_google_place`,
  `parse_google_places`) e o sidecar `gosom/google-maps-scraper`
  (`GmapsScraperClient`, `gmaps_scraper_http_client`, `parse_gmaps_csv`), os
  dois um `PlacesBackend`. `PlacesError` ganha `GooglePlaces` e
  `GmapsScraperJob` e se converte em `AppError`; `GooglePlacesException` e
  `GmapsScraperJobError` entram em `exceptions`. O `Debug` de
  `GooglePlacesHttpKwargs` passa a mascarar a chave. Contrato em
  `tests/places_integrations_contract.rs`, página `docs/places.md`.
- Pontos de interesse em `geo` (D115): `PlaceSchema`, os traits
  `PlacesBackend` e `BoundingBoxPlacesBackend`, `PlacesError` e
  `parse_overpass_places`; com `http`, `OverpassPlacesBackend`
  (`OverpassPlacesBackendOptions`, `OverpassNearbyOptions`) busca no
  OpenStreetMap por raio, por retângulo e por elemento. Contrato em
  `tests/geo_places_contract.rs`.
- Ruas que o mapa não tem, em `geo` (D114): `OffRoadDensity`
  (`OffRoadDensityOptions`, `OffRoadDensityError`), ligado ao agregador por
  `TrafficAggregatorOptions::density`, conta com k-anonimato onde a frota anda
  fora do grafo; `infer_road_candidates` (`InferRoadCandidatesOptions`) vira
  isso em `RoadCandidateSchema`, e `road_candidates_geojson` as exporta para
  revisão. Contrato em `tests/geo_inference_contract.rs`.
- Trânsito da frota em `geo` (D113): `TrafficAggregator`
  (`TrafficAggregatorOptions`, `TrafficPrivacy`, `TrafficError`,
  `TrafficDelivery` com `sse`) publica a velocidade por trecho só com k
  aparelhos (`TrafficSnapshotSchema`, `TrafficEdgeSchema`), nos stores
  `InMemoryTrafficSnapshotStore` e `RedisTrafficSnapshotStore` (`cache`). A
  qualidade do casamento (`MatchQualityOptions`, `MatchQualityTracker`,
  `QualityHistogram`, `match_quality_references`) sai por janela. Com `api`,
  `make_traffic_router` e `make_match_quality_router`; e
  `LivePositionRouterOptions::traffic` alimenta o agregador. Contrato em
  `tests/geo_traffic_contract.rs`.
- Rede viária e casamento de GPS em `geo` (D112): `RoadGraph` (`RoadEdge`,
  `RoadCandidate`, `ShortestPaths`, `RoadGraphError`), os leitores de
  OpenStreetMap `road_graph_from_overpass`, `road_graph_from_geojson`,
  `road_graph_from_osm_json` e `load_road_graph` (`OsmHighways`, `OsmError`)
  e `match_to_roads` (`RoadMatchOptions`, `ROAD_MATCH_DEFAULTS`,
  `RoadMatchResult`, `MatchedFix`, `MatchedRoute`, `RoadTraversal`). Contrato
  em `tests/geo_roads_contract.rs`.
- Posição ao vivo em `geo` (D111, `geo` + `cache` + `sse`):
  `LivePositionStore` (`publish`, `latest`, `clear`) guarda a última posição
  por canal no Redis, com throttle, distância mínima e TTL, e a entrega por
  `SseBroker` ao público que o serviço nomeia (`LivePositionDelivery`), com a
  ETA de cada um (`LivePositionEta`); `make_live_position_router` monta
  `POST <prefix>/{channel_id}/position`. Os schemas `LivePositionSchema`,
  `LivePositionEventSchema`, `LiveEtaSchema` e as constantes
  `DEFAULT_LIVE_POSITION_*` só pedem `geo`. Contrato em
  `tests/geo_live_contract.rs`.
- Pedido de viagem em português em `geo` (D110): `parse_trip_intent`
  (`TripIntent`, `CityMention`) lê origem, destino, data, período e "sair
  agora" de uma frase; `TripCityIndex` (`country()` ou
  `build_trip_city_index`), `spoken_names`, `vocalized_key`, `next_weekday`,
  `day_of_month` e o módulo `trip_vocabulary`. Contrato em
  `tests/geo_trip_intent_contract.rs`.
- Busca por raio no banco em `geo` (D107, `geo` + `db`): `#[model(...,
  geo_point)]` com as colunas `latitude`/`longitude`, o trait
  `GeoPointMixin` e `Model::coordinate`; `geo_point_index`,
  `haversine_distance_sql`, `GeoRepositoryMixin` (`nearby`,
  `paginate_nearby` com `NearbyMatch`), `PostGisRepositoryMixin`,
  `NearbyOptions`, `PaginateNearbyOptions`, `PostGisNearbyOptions` e
  `GeoDbError`. No SQLite, `paginate_nearby` pede o SQLite compilado com
  `SQLITE_ENABLE_MATH_FUNCTIONS` (`LIBSQLITE3_FLAGS`).
- Roteamento (OSRM), geocodificação (Nominatim), cache de geocodificação e
  helpers BR em `geo` (D109): `GeocodeAddress`, `GeocodeResult`,
  `RoutingBackend`, `RoutingError`, `RouteOptions`, `RouteThroughOptions`,
  `DEFAULT_OSRM_BASE_URL`, `DEFAULT_MODE_PROFILES`, `DEFAULT_OSRM_MAX_POINTS`,
  `GeocodingBackend`, `GeocodingError`, `DEFAULT_NOMINATIM_BASE_URL`,
  `GeocodeCacheStore`, `GeocodeCacheError`, `InMemoryGeocodeCacheStore`,
  `CachedGeocodingBackend`, `CachedGeocodingBackendOptions`,
  `DEFAULT_GEOCODE_CACHE_PRECISION`, `DEFAULT_GEOCODE_CACHE_TTL_SECONDS`,
  `DEFAULT_GEOCODE_CACHE_KEY_PREFIX`, `cep_to_coordinate` e
  `resolve_br_coordinate` sob `geo`; `OsrmBackend` e `NominatimBackend` sob
  `geo` + `http`; `RedisGeocodeCacheStore` sob `geo` + `cache`. Contrato
  `geo_routing_geocoding.json`.
- Preset `manual_payout_admin` no admin (D106): `manual_payout_admin`,
  `ManualPayoutAdminOptions` e `ManualPayoutLedger` em `admin`, com upload
  somente PDF em `receipt_key`, trava de comprovante (`validate_edit`) e de
  `rejection_reason` (`readonly_fields_for`) em linhas finalizadas, filtro
  por status, busca por `correlation_id`, auditoria, fuso horário e ações
  "Marcar como pago" e "Recusar e devolver". Contrato
  `admin_manual_payout_preset.json`.
- `integrations::subscriptions::revenuecat` (D108), feature `http`
  (o extra do Python): enums (`RevenueCatEventTypeEnum`,
  `RevenueCatPeriodTypeEnum`, `RevenueCatEnvironmentEnum`, `RevenueCatStoreEnum`,
  `RevenueCatReasonEnum`),
  schemas (`RevenueCatWebhook`, `RevenueCatEvent`, `RevenueCatExperiment`,
  `RevenueCatCustomerInfo`, `RevenueCatSubscriber`, `RevenueCatSubscription`,
  `RevenueCatEntitlement`, `StoreTransactionId`) com `extra` preservado e
  `subscriber_attributes` fora da serialização; `normalize`,
  `SubscriptionSnapshot` e `SubscriptionStatusEnum`; autenticação e parse de
  webhooks (`verify_authorization`, `parse_signature_header`, `sign_payload`,
  `verify_signature`, `VerifySignatureOptions`, `parse_webhook`,
  `RevenueCatWebhookDelivery`, `RevenueCatWebhookAck`), com o extractor
  `RevenueCatWebhookDelivery` / `RevenueCatWebhookVerification` /
  `SecretSource` sob `api` e `make_revenuecat_webhook_router` sobre
  `WebhookInbox` sob `api` + `db`; `RevenueCatClient`, `revenuecat_http_client`
  e `From<HttpClientKwargs> for HttpClientOptions` sob `settings`. Contrato em
  `tests/revenuecat_contract.rs` (`revenuecat.json`) e página bilíngue
  `docs/revenuecat.md`.
- Mapa de localização do admin (D104), com `admin` e `geo`:
  `AdminSiteOptions::location_maps` com `BrLocationMap`
  (`BrLocationMapOptions`, `BrLocationWhere`, `BrLocationCounter`,
  `BrLocationMapError`,
  `BR_LOCATION_MAP_CITY_LIMIT`), a página `/maps/{slug}` e a seção "Mapas"
  da barra lateral; `AdminSiteError::LocationMapSlug`. Em `geo`:
  `BrLocationSchema` e, com `db`, `BrLocationMixin`
  (`#[model(..., br_location)]`), `br_location_distribution` e
  `BrLocationDistributionOptions`.
- Grade decimal e estimativa de viagem offline em `geo` (D105):
  `GridDecimal`, `GridCellSchema` (com a validação do Pydantic),
  `DEFAULT_GRID_DECIMAL_PLACES`, `round_to_grid`, `cell_for`,
  `generate_grid`, `neighbor_cells`; `TravelEstimate`, `RouteThroughResult`,
  `DistanceMatrix`, `DEFAULT_CIRCUITY_FACTOR`, `DEFAULT_CAR_SPEED_KMH`,
  `DEFAULT_MODE_DURATION_FACTORS`, `duration_factor`, `estimate_travel` e
  `estimate_route_through`. Contrato `geo_grid.json`. `h3o` sai do
  `PLANNED_CRATES`: a grade do Python é decimal, não H3.
- Núcleo offline de `geo` (D103), atrás da feature `geo`: `Coordinate`,
  `BoundingBox`, `TravelModeEnum`, `TripRoleEnum`, `haversine_km`,
  `bounding_box`, `within_radius`, `nearest`, `initial_bearing`,
  `destination_point`, `point_in_polygon`, `polygon_area_km2`,
  `path_length_km`, `encode_polyline` / `decode_polyline`, `uf_centroid`,
  `extract_cep`, os 5571 municípios do IBGE (`br_municipalities`,
  `municipality_by_ibge_code`, `municipality_by_name`,
  `search_municipalities`, `find_municipalities_in_text`,
  `resolve_br_municipality`), o mapa do Brasil (`render_br_map_svg`,
  `br_map_legend`, `br_state_outlines`, `uf_at`, `project_br`) e os schemas
  de contagem por estado e cidade. `tempest_rust_sdk::locations` (sempre
  compilado) traz `UfEnum`, `RegionEnum`, `StateBr`, `list_states`,
  `get_state`, `normalize_uf` e afins. Contrato `geo.json`, com o SVG do
  mapa byte a byte.
- Navegador de storage no admin (D102, com `admin` e `storage`):
  `AdminRouterOptions` ganha `storage` (`StorageBrowserService` sobre um
  `AdminStorageClient`, que `LocalObjectStorageClient` e `AsyncS3Client`
  implementam) e a superfície `AdminSurface::Storage` entra no
  `surface_policy`; rotas `/storage` (pasta paginada), `/storage/object`
  (metadados, prévia e editor de texto), `/storage/raw` (`inline` só para
  tipo seguro, `Range` honrado) e `POST` de upload, substituição, edição,
  renomeação e exclusão. Os templates ganham os filtros `filesizeformat` e
  `urlencode` do Jinja2.
- Páginas de tarefas e logs no admin (D101): `AdminRouterOptions` ganha
  `tasks` (`TaskPanelService` sobre um `AdminJobStore` e, com a feature
  `tasks`, a agenda do `TaskQueue`), `show_logs` e `log_dir`, e as
  superfícies `AdminSurface::Tasks` e `AdminSurface::Logs` entram no
  `surface_policy` da D99; rotas `/tasks`, `/tasks/{job_id}`,
  `POST /tasks/{job_id}/cancel`, `/logs` e `/logs/export`. `tasks` ganha
  `task_inventory` e `TaskInfo`. O leitor de logs passa a pular registro
  que o `LogEntrySchema` recusa, como o Python v1.0.0.
- Console SQL no admin (D100), feature `admin-sql`:
  `AdminRouterOptions::sql_shell` com um `SqlShellService` monta
  `/sql`, com análise por `sqlparser` (`analyze_sql`, `check_policy`),
  `SqlShellPolicy` só de leitura por padrão (transação desfeita, um
  comando, limite de linhas, tabelas permitidas e negadas, `WHERE`
  obrigatório, timeout no PostgreSQL) e auditor de toda tentativa.
  A superfície `AdminSurface::Sql` entra no `surface_policy` da D99, que
  decide quem abre o console. Nova dependência opcional `sqlparser`.
- Campos de upload no admin (D98): `AdminModelOptions::upload_fields`,
  `upload_storage` e `upload_accept` desenham `<input type="file">`,
  gravam o arquivo no trait `UploadStorage` (`LocalUploadStorage`; e
  `S3UploadStorage` com a feature `s3`) com a chave
  `{slug}/{campo}/{uuid}{ext}`, recusam tipo fora da lista (declarado e
  pelos bytes) e servem o download em `/m/{slug}/{id}/upload/{campo}`.
  `FormField` ganha `accept`; a feature `admin` liga `tokio/fs`.
- Métricas no admin (D99): `AdminSiteOptions::dashboard_cards` com
  `MetricCard` (valor, tendência, partição e série em SVG inline) no topo do
  dashboard, e `AdminSiteOptions::metrics_areas` com `MetricsArea` em
  `/metrics/{slug}` (um cartão por `MetricField`, `Threshold` verde/amarelo/
  vermelho, unidades e filtro de período `DateRangeFilter` no
  `display_timezone`). Novo `AdminSurface` e
  `AdminRouterOptions::surface_policy`; `AdminSiteError::MetricsSlug`.
- Importação XLSX no admin (D97), com a feature `spreadsheet`: o upload de
  `/m/{slug}/import` aceita `.xlsx` (nome ou assinatura ZIP), lê a
  primeira aba com os limites do Python (32 768 linhas, 16 MiB
  descompactados) e a converte no CSV da prévia; fórmula sem valor
  calculado recusa o arquivo nomeando as células.
- Importação CSV no admin (D96): `AdminModelOptions::can_import` abre
  `/m/{slug}/import`, com prévia validada numa transação desfeita (linhas
  aceitas, erros por linha, conflito de unique e `row_scope`), token
  assinado de 1 h e confirmação que grava tudo ou nada. Corpo
  `multipart/form-data` lido pelo painel; `AdminEntity::insert_in` grava
  numa savepoint (`AdminInsert`). Nova dependência opcional `flate2` na
  feature `admin`.
- `create_handler` no admin (D95): `AdminCreateHandler::new::<S>()`
  (`with_label`) em `AdminModelOptions::create_handler` troca o
  formulário de colunas do "+ Novo" por um gerado do schema, com checagem
  de `row_scope` nas chaves estrangeiras e nas linhas gravadas, nonce de
  uso único e segredos uma vez. Contrato em `tests/admin_contract.rs`
  (`admin_create_handler.json`).

- Ação customizada com formulário de entrada (D94):
  `AdminAction::with_schema` abre um formulário gerado do schema antes de
  rodar, com erros do Pydantic por campo, nonce de uso único e o `Err` do
  handler na tela. `schema_form_fields` e `parse_schema_submission` no
  admin; `SchemaFields`, `SchemaField` e `InputKind` em `schemas`, com
  `#[schema(title = "...")]`. Contrato em `tests/admin_contract.rs`
  (`admin_action_schema.json`).

- Gravação de auditoria pelo admin (D93): a edição em massa grava uma
  entrada `update` por linha na mesma transação, e o impersonation grava
  `admin.impersonate` antes do handler e `admin.impersonate.failed` quando
  ele recusa. `AdminAuditLog::record`, `AdminAuditRecord`,
  `AdminAuditWrite` e `db::audit_update_changes`. Contrato em
  `tests/admin_contract.rs` (`admin_audit_writes.json`).

- Histórico de auditoria no admin (D92): `AdminModelOptions::audit_model`
  (`AdminAuditLog::new::<A>()`) mostra a linha do tempo da linha no
  detalhe, com o botão "Restaurar" (`GET .../restore/{entry_id}`), e
  recusa `exclude_fields` de coluna fora do `audit_redact`.
  `ADMIN_IMPERSONATION_EVENT`/`ADMIN_IMPERSONATION_FAILED_EVENT`.
  Contrato em `tests/admin_contract.rs` (`admin_audit.json`).

- Carimbo de autor no admin (D91): criação, edição, edição em massa e
  formset gravam `created_by`/`updated_by` quando o model tem as colunas,
  e o painel de auditoria do detalhe nomeia o autor dentro do `row_scope`
  do model de usuários (`AdminAuthBackend::principal_model_name`).
  Contrato em `tests/admin_contract.rs` (`admin_actors.json`).

- Impersonation no admin (D90): `AdminRouterOptions::impersonate` (handler
  por slug), página de confirmação com nonce de uso único, recusa de conta
  admin (`AdminAuthBackend::is_admin_account` e `is_admin_identity`) e
  `make_jwt_impersonation_handler` (token de acesso curto com a claim
  `act`). Contrato em `tests/admin_contract.rs` (`admin_impersonate.json`).

- `AdminModelOptions::password_fields` e `password_policy` (D89): caixa
  de senha que grava o hash bcrypt (em branco na edição mantém o hash),
  com política e coluna escondida de toda leitura;
  `admin::parse_password_submission` e `AdminModel::password_policy`.
  Contrato em `tests/admin_contract.rs` (`admin_passwords.json`).

- `AdminModelOptions::bulk_edit_fields` (D88): a ação em massa "Editar
  campo" grava um valor nas linhas marcadas (escolha da coluna, valor no
  widget dela, gravação num `UPDATE` só), com as regras do formulário de
  edição, travas por linha, escopo e nonce de uso único;
  `AdminEntity::update_many` e `AdminBulkUpdate`. Contrato em
  `tests/admin_contract.rs` (`admin_bulk_edit.json`).

- `AdminLens` e `AdminModelOptions::lenses` (D87): abas de filtro salvo
  acima da listagem (`?lens=<slug>`), com filtros somados aos do usuário e
  ordenação própria; `AdminModel::get_lens`. Contrato em
  `tests/admin_contract.rs` (`admin_lenses.json`).

- `AdminRelatedCount` e `AdminModelOptions::related_counts` (D86): coluna
  da listagem com a contagem de filhos (um `GROUP BY` por página, no
  `row_scope` do filho), link para a lista do filho filtrada pelo pai e o
  chip "Filtrado por"; `AdminEntity::count_by`. Contrato em
  `tests/admin_contract.rs` (`admin_related.json`).

- `AdminModelOptions::can_duplicate`, `admin::duplicate_values` e a rota
  `GET …/{identity}/duplicate` (D85): o botão "Duplicar" do detalhe abre o
  formulário de criação com a cópia da linha. Contrato em
  `tests/admin_contract.rs` (`admin_duplicate.json`).

- `AdminModelOptions::readonly_fields_for` (`AdminReadonlyFieldsFor`) e
  `AdminModelOptions::validate_edit` (`AdminEditValidator`) (D84): colunas
  travadas e regra de envio por linha no formulário de edição;
  `AdminModel::readonly_field_names_for` e `editable_field_names_for`.
  Contrato em `tests/admin_contract.rs` (`admin_locks.json`).

- `AdminModelOptions::choices` e `AdminModel::choices_for` (D83): coluna de
  texto restrita a pares `(valor, rótulo)`, com `<select>` no formulário e
  no filtro e erro `form.error.choice` fora da lista. Contrato em
  `tests/admin_contract.rs` (`admin_choices.json`).

- `admin::make_mark_paid_action` e `admin::make_reject_action` (D82): as
  ações "Marcar como pago" e "Recusar e devolver" do payout manual, uma
  linha por savepoint. Constantes `MARK_PAID_ACTION`, `REJECT_ACTION`,
  `STATUS_LABELS` e `RECEIPT_CONTENT_TYPES`. Contrato em
  `tests/admin_contract.rs` (`admin_payout.json`).

- Admin: export `.xlsx` da lista (D81), com a feature `spreadsheet`: botão
  "Export XLSX", uma aba com o slug, cabeçalho do `SheetWriter` congelado e
  as células do CSV sem a guarda de fórmula. Sem a feature continua o
  `303` do Python sem o extra.
- `spreadsheet::CellValue::Bool` e `From<bool>`: célula booleana.

- `artifacts::make_activate_artifact_action::<E>()` (D80), com a feature
  `admin`: a ação customizada que torna atual a versão selecionada,
  limpando as irmãs do mesmo `name`. Contrato em `tests/admin_contract.rs`
  (`admin_artifact.json`).

- `admin`, ações customizadas (D79): `AdminAction` (`new`, `.dangerous()`)
  em `AdminModelOptions::actions`, `AdminActionContext` (ids no escopo,
  transação, `principal_id`, `now`), `AdminActionResult` (flash ou `secrets`
  mostrados uma vez com `no-store`/`no-referrer`), `AdminSecret`,
  `AdminActionPolicy` em `AdminRouterOptions::action_policy`, nonce de uso
  único no formulário da lista e `ADMIN_SUBMISSION_NONCE_MAX_LENGTH`. Commit
  no `Ok`, rollback no `Err`. Contrato em `tests/admin_contract.rs`
  (`admin_actions.json`). **Quebra:** `AdminModelOptions` ganha `actions` e
  `AdminRouterOptions` ganha `action_policy`.

- `admin`, `display_timezone` (D78): no `AdminSiteOptions` (herdado no
  `register`) e no `AdminModelOptions`. Lista, detalhe e carimbos mostram a
  hora local com o offset; o formulário de edição preenche e lê o
  `datetime-local` no fuso (dica `form.timezone_hint`), valor sem offset é
  hora local; filtro de data e atalhos leem o dia no fuso. Export e inlines
  seguem em UTC. Fuso desconhecido é `AdminConfigError` /
  `AdminSiteError::Timezone`. Nova dependência opcional `jiff` na feature
  `admin` (base tz do host, como o `zoneinfo`). **Quebra:** `FormField`
  ganha `timezone`, `AdminSiteError` ganha `Timezone`, `AdminSite` ganha
  `display_timezone`.

- `admin`, filtro de data (D77): coluna `Date`/`DateTime` em `list_filter`
  vira o par "de/até" (`filter_<campo>_from`/`_to`) com os cinco atalhos do
  Python (hoje, 7 e 30 dias, este mês, mês passado) que mantêm o resto da
  query. O timestamp usa `>=` meia-noite e `<` meia-noite seguinte; a data,
  `>=`/`<=`. Vale para a lista e para o export. Contrato em
  `tests/admin_contract.rs` (`admin_dates.json`).

- `admin`, muitos-para-muitos (D76): `AdminManyToMany` (junção nomeada:
  tabela e as duas colunas), `AdminModelOptions::m2m_fields`, `AdminLinks`,
  multi-select nos formulários de criação e edição (opções no `row_scope`
  do alvo, até `FK_OPTION_CAP`), gravação do conjunto inteiro na mesma
  transação da linha mantendo os vínculos invisíveis, `form.error.fk_missing`
  para id fora das opções e a lista de vínculos no detalhe. Contrato em
  `tests/admin_contract.rs` (`admin_m2m.json`). **Quebra:**
  `AdminEntity::insert` e `update` recebem `links`, `AdminEntity` ganha
  `list_in_creation_order`, `FormField` ganha `selected` e serializa à mão
  (`value` vira lista no `multiselect`) e `AdminModelOptions` ganha
  `m2m_fields`.

- `admin`, formset editável dos inlines (D75): `AdminInline::editable` e
  `can_delete` (`with_editable`, `with_can_delete`) e a rota
  `POST /m/{slug}/{identity}/inlines/{child_slug}`. Atualiza, adiciona e
  exclui filhos no próprio detalhe do pai, com as permissões do admin do
  filho (`Edit`, `Create`, `Delete`), chave do pai vinda da URL, linhas de
  outro pai ou fora do escopo ignoradas e re-render `400` com o que foi
  digitado. Contrato em `tests/admin_contract.rs` (`admin_formset.json`).

- `admin`, inlines só leitura (D74): `AdminInline` (`new::<E>(fk_field)`,
  `from_entity`, `with_list_display`, `with_label`, `get_slug`,
  `get_label`), `AdminModelOptions::inlines` e `ADMIN_INLINE_ROW_LIMIT` (50).
  O detalhe do pai lista os filhos no `row_scope` do filho, com total,
  truncamento, link para o admin do filho e "Adicionar" com a chave
  pré-preenchida; filho sem admin registrado aparece sem link, e sem `View`
  o bloco some. Contrato em `tests/admin_contract.rs` (`admin_inline.json`).
  **Quebra:** `AdminEntity` ganha `equals_condition` e `AdminModelOptions`
  ganha `inlines`.

- `admin`, chave estrangeira (D72): `AdminForeignKey` em `AdminColumn` lido de
  `Relation` (`belongs_to` sem `skip_fk`), `fk_fields`, `fk_label`,
  `AdminModelOptions::autocomplete_fields`, `<select>` de FK nos formulários e
  em `list_filter` (até `FK_OPTION_CAP`), preservação do valor atual fora das
  opções, rota HTMX `GET /m/{slug}/autocomplete/{field}` (até
  `ADMIN_AUTOCOMPLETE_LIMIT`, `autocomplete.html` com filtro `tojson` seguro
  para HTML) e validação de FK contra o `row_scope` do model alvo na criação e
  na edição (`form.error.fk_missing`, mantendo valor inalterado na edição).
  Contrato em `tests/admin_contract.rs` (`admin_fk.json`). **Quebra:**
  `AdminColumn` ganha `foreign_key`, `FormField` ganha `autocomplete_url` e
  `display_label`, `build_form_fields` recebe `fk_options` e `AdminEntity`
  ganha `autocomplete_condition` e `list`.
- `admin`, escopo de linha (D71): `AdminRouterOptions::row_scope`
  (`AdminRowScope<P>`) restringe as linhas de cada model por principal na
  lista, contagem, export, busca, dashboard, detalhe, edição, exclusão e
  ações em massa; escrita que tira a linha do escopo é desfeita com
  `error.out_of_scope`. Contrato em `tests/admin_contract.rs`
  (`admin_scope.json`). **Quebra:** os métodos de escrita e o `find` de
  `AdminEntity` recebem o escopo, e `update` devolve `AdminUpdate`.
- `auth::firebase`, `check_revoked` (D70): `FirebaseOptions::check_revoked`
  pergunta ao Identity Toolkit (`accounts:lookup`, com o token da conta de
  serviço) se o usuário está desabilitado (`403 FIREBASE_USER_DISABLED`) ou
  se o token foi revogado (`401 FIREBASE_TOKEN_REVOKED`). A conta de
  serviço e o token OAuth do FCM passam a ser compartilhados. Contrato em
  `tests/firebase_revoked_contract.rs`.
- `api::oauth`, feature `oidc` (D69): `OidcTokenVerifier` confere o token
  de acesso offline contra o JWK Set do realm (RS256/384/512,
  PS256/384/512, ES256, EdDSA), com cache, cool-down e a taxonomia
  401/502 do Python; `OidcProviderOptions::token_verifier` liga o
  verificador ao `OidcProvider`. Contrato em
  `tests/oidc_verifier_contract.rs`.
- `api`, cotas (D68): `RateLimitRule` (janela ou token bucket com
  `burst`), `QuotaStore` com `MemoryQuotaStore` e, na feature `cache`,
  `RedisQuotaStore` (o Lua do Python), `PlanRateLimitPolicy`,
  `StaticRateLimitPolicy`, `plan_by_header`, `plan_by_jwt_claim` e
  `key_by_plan_principal`. `RateLimitOptions` ganha `policy` e
  `quota_store`. Contrato em `tests/quota_contract.rs`.
- `db`, `EnumSync` (D67): atualiza os tipos `ENUM` do PostgreSQL antes
  do schema sync do SeaORM (troca de tipo em transação, rename detectado),
  com `postgresql_replace_statements`, `apply_enum_change` e o trait
  `RegisterEntity`. O `tempest new` gera o `register` genérico e roda o
  `EnumSync` no `sync_schema`. Contrato em `tests/enum_sync_contract.rs`
  contra PostgreSQL real.
- `scripts/with_postgres.sh`: PostgreSQL descartável no `make test` e no
  `make fixtures` (`TEMPEST_TEST_POSTGRES_URL`).
- `db`, `DatabaseBackup` (D66): backup e restore com `pg_dump`,
  `pg_restore` e `psql` (local ou `docker exec`) ou cópia do arquivo
  SQLite, senha em `PGPASSWORD` e dump com modo `0o600`. Contrato em
  `tests/backup_contract.rs`, contra ferramentas falsas.
- `db`, diagnóstico de queries (D65): `SlowQueryLogger` (com
  `SlowQueryOptions` e `attach_to` no `AsyncDatabaseManager`) loga
  statement lento no formato do Python; `explain_queries` devolve o
  `ExplainReport` com um `QueryPlan` por statement do bloco. Contrato em
  `tests/explain_contract.rs`.
- `db`, repository multi-tenant (D64): `BaseRepository::for_tenant` e
  `for_tenant_field` (com o alias `TenantScopedRepository` e
  `TenantScope`) filtram toda leitura pelo tenant, gravam o tenant em todo
  insert, limitam o upsert ao próprio tenant e recusam update/delete de
  linha alheia. Contrato em `tests/tenant_contract.rs`.
- `db`, leituras do repository (D63): `BaseRepository::resolve` (com
  `ModelRef`), `exists_excluding`, `changes_since` (delta sync, com
  `ChangesSinceOptions` e `DEFAULT_SYNC_WATERMARK_LAG`) e
  `full_text_search`/`supports_full_text`; `full_text_condition`,
  `full_text_rank`, `TextSearchLanguageEnum`, `TextSearchWeightEnum` e
  `FullTextOptions`. Contrato em `tests/repository_reads_contract.rs`.
- `db`, webhook inbox e erros de integridade (D62): `WebhookInbox`
  (`record`, `claim`, `fail`, `process`, `due`, `reclaim_stale`,
  `drain_once`), `#[model(..., webhook_event)]` com `webhook_event_indexes`,
  e `parse_integrity_error`/`parse_integrity_message`/
  `describe_database_error` com `IntegrityFailure`. Contrato em
  `tests/inbox_contract.rs`.
- `db`, escrita em lote e signals (D61): `BaseRepository::update_many`,
  `bulk_update`, `update_returning`, `bulk_create_values`, `bulk_upsert`
  (com `UpsertConflict`) e `delete_batch`; `F` e `Values` para a conta
  feita no banco; `db::signals` (`RepositorySignalEnum`, `connect`,
  `disconnect`, `emit`, `handlers_for`, `has_handlers`, `clear_signals`),
  disparados por `add`, `add_all`, `update`, `update_many`,
  `soft_delete`, `restore` e `delete`; `RepositoryOptions` ganha
  `bulk_update_conflict_exception` e `bulk_update_conflict_message`.
  Contrato em `tests/repository_writes_contract.rs`.

- `chat`, router (D60): `make_chat_router` com `ChatRouterOptions`,
  `ChatServiceFactory` e `ChatCurrentUserId` (`db` + `api`), as dezessete
  rotas de `/api/chat` e o stream SSE por membro: fecha no
  `participant.removed` de quem o abriu, confere a participação a cada
  `MEMBERSHIP_RECHECK_SECONDS` e respeita a janela de histórico
  (`removed_user_id` e `scope_frame` com `sse`). Contrato em
  `tests/chat_router_contract.rs`; a página "Chat" ganha a seção do router.
- `chat`, serviço (D59): `#[model(..., conversation)]`,
  `conversation_participant`, `message`, `message_attachment` e
  `message_reaction` com os traits `BaseConversationModel` e afins e os
  índices compostos (`conversation_indexes` e afins); os enums
  `ConversationKindEnum`, `ParticipantRoleEnum`, `MessageKindEnum` e
  `SystemEventEnum`, os schemas e os limites em todo build; `ChatService`
  (conversas, mensagens, anexos, reações, encaminhamento, apagar para todos,
  lido e entregue, membros e papéis), `ChatMessageLike`,
  `ListMessagesOptions`, `NewAttachment`, `StartConversationOptions` e
  `PARTICIPANT_REMOVED_EVENT` com `db`, publicando no `SseBroker` com
  `sse`. Contrato em `tests/chat_contract.rs`. Página nova "Chat".
- `sse`: `From<SseBrokerError> for AppError`, um `500` com a causa no log.
- `app_errors` (D52): relato de erro do app cliente. Schemas
  (`AppPlatformEnum`, `AppErrorReportSchema`, `AppErrorCreateSchema`,
  `AppErrorResponseSchema`, `AppErrorFilterSchema`, `AppErrorDeviceSchema`)
  e constantes em todo build; `#[model(..., app_error)]` com o trait
  `BaseAppErrorModel` e `app_error_created_at_index`, `AppErrorService`
  (`truncate`, `report_error`, `list_errors`) e `AppErrorServiceOptions`
  com a feature `db`; `make_app_error_router` com `AppErrorRouterOptions`,
  `AppErrorServiceFactory` e `AppErrorsCurrentUserId` com `api` + `db`.
  Contrato contra o Python em `tests/app_errors_contract.rs`. Página nova
  "Erros do app cliente".
- `alerts`: `app_error_alert` (com `AppErrorAlertOptions`) e
  `admin_recipients`, os admins ativos da tabela de usuários seguidos dos
  endereços fixos (feature `db`).
- `artifacts` (D53): `#[model(..., artifact_version)]` com o trait
  `ArtifactVersionMixin`, `ArtifactRegistry` (`current`, `list_current`,
  `activate`) e `ArtifactRegistryOptions`, `build_manifest_entries` com
  `ArtifactManifestEntry` (feature `db`); `file_digest` em todo build e
  `object_digest` com `minio`. Contrato em `tests/artifacts_contract.rs`.
  Página nova "Artefatos versionados".
- `spreadsheet`, Google Sheets (D58): `google_sheet_export_url`
  (`GoogleExportFormat`), `read_google_sheet`, `read_google_sheet_as`,
  `download_google_sheet_xlsx` e `read_google_sheet_xlsx`, com download
  contado (10 MiB CSV, 32 MiB `.xlsx`) pelo trait `SheetExportClient`, que
  o `reqwest::Client` implementa com a feature `http`; o `csv.reader` do
  Python portado (`read_csv_records`); `GoogleSheetAccessError` e
  `GoogleSheetRowError`. Contrato em
  `tests/spreadsheet_google_contract.rs`. Os resumos OpenAPI das exceções
  da leitura passam a ser a primeira linha da docstring do Python.
- `spreadsheet`, leitura (D57): `read_xlsx`, `read_xlsx_sheets`,
  `read_xlsx_as` e as versões `_async` (pool de bloqueio, semáforo de 4),
  `XlsxCellValue` com as regras do openpyxl, `XlsxSource`, `SheetRef`,
  `XlsxLimits` (100 MiB descomprimidos, razão 100, 100 000 linhas) e
  `SpreadsheetReadError`; as exceções `InvalidSpreadsheetError`,
  `SheetNotFoundError`, `SpreadsheetRowError` e
  `SpreadsheetTooLargeError`. `zip` e `quick-xml` entram na feature
  `spreadsheet`. Contrato em `tests/spreadsheet_reader_contract.rs`.
- `spreadsheet`, escrita (D56): `BR_*_FORMAT` / `TEXT_FORMAT` e
  `SheetStyle` em todo build; `SheetWriter` (`title_block`, `header_row`,
  `write_row`, `group_row`, `total_row`, `blank_rows`, `freeze_below`,
  `apply_widths`), `Column`, `CellValue`, `Formula`, `new_workbook` e
  `workbook_to_bytes` com a feature nova `spreadsheet`
  (`rust_xlsxwriter`). Contrato em `tests/spreadsheet_contract.rs`, que
  relê o `.xlsx` como o openpyxl lê. Página nova "Planilhas".
- `wallet`, payout manual (D55): `#[model(..., manual_payout)]` (trait
  `BaseManualPayoutModel`), `ManualPayoutProvider` (e-mail aos
  administradores pelo `AdminMailer`, linha `pending` antes do envio,
  `canceled` quando o e-mail não entrega), `ManualPayoutService`
  (`mark_paid`, `reject` com estorno na mesma transação) e
  `ManualPayoutHooks`, com `db`; `format_brl`, `mask_pix_key` e
  `ManualPayoutStatusEnum` em todo build. Contrato em
  `tests/manual_payout_contract.rs`. As ações do painel ficam para as ações
  customizadas do admin.
- `wallet` (D54): `openpix_fee_cents`, `split_net` e os schemas em todo
  build; `#[model(..., wallet_entry)]` (trait `BaseWalletEntryModel`) e o
  mixin `#[model(..., wallet_balance)]`, `WalletLedger` (`credit`,
  `debit_available`, `reverse`, `balance`, `statement`), `WalletService`
  com `withdraw` e `claim_once` com `db`; `make_wallet_router` com `api` +
  `db`. Novos: `integrations::payment` (o contrato de payout:
  `PayoutProvider`, `PayoutRequest`, `PayoutResult`, `PayoutError`),
  `pix::PixKeyType` e as exceções de carteira
  (`InsufficientBalanceException`, `PayoutRejectedException`,
  `PayoutUncertainException`, `ManualPayout*Exception`). Contrato em
  `tests/wallet_contract.rs`. Página nova "Carteira: saldo, extrato e
  saque Pix". O payout manual fica para a fatia seguinte.
- `schemas::input`: `NaiveDate` implementa `FromInput` com as regras do
  pydantic-core (data, datetime à meia-noite exata, número Unix).

### Mudado

- `sqlite` liga `sea-orm/sqlite-use-returning-for-3_35`: o SQLite usa
  `RETURNING` (3.35+), como o SQLAlchemy (D61).
- **Base do contrato: `tempest-fastapi-sdk` v1.0.0** (era v0.385.0; D73).
  Toda fixture foi regravada na tag nova e o Rust acompanha o que mudou:
  - **Quebra: MinIO vira S3.** Feature `minio` → `s3`;
    `AsyncMinioClient` → `AsyncS3Client`, `BucketRoutedMinioClient` →
    `BucketRoutedS3Client`, `MinioOptions` → `S3Options`;
    `ArtifactRegistry`/`ArtifactRegistryOptions::minio` → `s3`; sai o alias
    `MinioSettings` e o `minio_kwargs()`. Um `MINIO_*` ainda definido
    recusa a carga dos settings (`removed_env_vars`, o `REMOVED_ENV_VARS`
    do Python), nomeando a variável nova. `tempest new --extras s3` liga o
    MinIO do compose e o `tempest doctor` chama a linha de `s3`.
  - **Quebra: erro do S3 traduzido.** `StorageError::S3` sai; o cliente S3
    devolve `StorageError::Refused` (`502 STORAGE_ERROR`),
    `StorageError::Unavailable` (`503 STORAGE_UNAVAILABLE`, inclusive falha
    de conexão) ou `StorageError::ObjectNotFound` (`404
    STORAGE_OBJECT_NOT_FOUND`), com `s3_code` e a causa (`S3Cause`) fora
    do corpo. Novas `StorageException`, `StorageUnavailableException` e
    `StorageObjectNotFoundException`, `S3_NOT_FOUND_CODES`,
    `S3_UNAVAILABLE_CODES` e `UNAVAILABLE_HTTP_STATUSES`.
  - **Quebra: segredos dos settings são `SecretStr`** (`jwt_secret`,
    `token_secret`, `storage_secret_key`, chaves de API e de webhook das
    integrações, `smtp_password`, `genai_hf_token`, as chaves de
    `storage_local_encryption_keys`). Os `*_kwargs()` seguem devolvendo o
    texto. Os checks de sistema leem o valor, não a máscara.
  - **Quebra em literal de struct/enum:** `EmailSettings::email_require_tls`
    e `EmailUtilsOptions::require_tls` (STARTTLS obrigatório, violação de
    produção sem TLS fora de loopback), `MfaConfirmOptions::throttle` (sem
    `Copy`/`Eq`), `OrderByNotAllowedException::reason`, `LengthKind::Value`.
  - Auth: `401` com `WWW-Authenticate`; `DEFAULT_LEGACY_TYPE_CLAIMS`
    (`type`, `token_type`) por padrão, então `{"type":"refresh"}` não passa
    como token de acesso; `mfa_confirm` responde `409 MFA_ALREADY_ENROLLED`
    e passa pelo throttle; OAuth recusa e-mail de conta ligada a outra
    identidade do mesmo provedor; introspecção e Firebase respondem `401`
    em vez de `500` para resposta ilegível.
  - `cursor_paginate` recusa coluna anulável (`422`, `reason: nullable`);
    `Link` preserva a query do `base_url`; `reviews` valida `page` e
    `page_size`.
  - Fila e tasks: `declare_topology` declara também as cadeias de retry já
    declaradas; mensagem que o worker não roda (corpo inválido ou task não
    registrada) vai aos sinks de dead letter (`unknown_task_error`,
    `UNKNOWN_TASK_ERROR`) e é confirmada, e sem sink a task desconhecida
    fica pendente.
  - CLI: `secrets init` reconhece `export KEY=`; `doctor` pula Redis e
    RabbitMQ ainda no default; `user create` ecoa o e-mail em minúsculas.
  - Outros: CSV do export do admin neutraliza fórmula depois de `;`, `\r`
    e `\n`; `route_prefix` `/` recusado no storage local; SSE quebra linha
    só em CR/LF/CRLF; CORS, links de e-mail, egress e endpoint de storage
    endurecidos contra IPv4 abreviado, IPv4 mapeado e NAT64; redação de
    segredo não para em `]`/`}`; CSRF troca cookie vazio; Web Push
    descarta chave inutilizável (`Gone`); cotas recusam janela não finita.
- Rust mínimo declarado: 1.94. A 0.1.0 dizia 1.88, mas as dependências já pediam
  1.94 com banco e 1.89 sem (D133).
- `serde` mínimo sobe para 1.0.230, porque a 1.0.229 foi retirada do crates.io.
- O docs.rs documenta todas as features. Antes mostrava só o que não depende de
  nenhuma.

### Corrigido

- A feature `cli` compila a partir do crates.io. O pacote saía sem um arquivo do
  `tempest new`, e o `make publish` agora compila o pacote com todas as features.
- `#[derive(Schema)]` aceita campo chamado `errors`, `object`, `loc` ou
  `missing_input`: o nome colidia com as variáveis do código gerado e não
  compilava (`InstagramProfileSchema::errors`, D117).
- As mensagens com o `repr` do Python escapam também os caracteres de controle
  de `\x80` a `\xa0` e o `\xad`, como o Python (D117).
- O `Debug` de `ApifyHttpKwargs`, `LinkedInOAuthKwargs` e `LinkedInHttpKwargs`
  não mostra mais o token nem o segredo.
- O `Debug` de `GoogleDriveStorageKwargs` não mostra mais a chave inline
  (`credentials_json`).
- `#[derive(Schema)]`: um campo com `ge` e `le` reporta só o primeiro limite
  que falha, na ordem do pydantic-core (`le`, `lt`, `ge`, `gt`). `NaN` dava
  dois erros; o Python dá um.

## [0.1.0] — 2026-12-08

Primeira versão publicada no crates.io (`tempest-rust-sdk` e
`tempest-rust-sdk-macros`), com base no `tempest-fastapi-sdk` v0.385.0.

### Adicionado

- `core`: rotação de log por tempo (`LoggingOptions.rotate_when` /
  `rotate_interval`, `validate_rotate_when`, `LOG_ROTATE_WHEN_CHOICES`), o
  `TimedRotatingFileHandler` do Python com `utc=True`; contrato contra os
  arquivos que o Python deixa no disco. `LoggingConfigError` deixou de ser
  `Copy` e ganhou `InvalidRotateWhen`.
- `exceptions`: o trait `AppException`, o tipo apagado `AppError` (com
  `IntoResponse`), as exceções genéricas (`UnauthorizedException`,
  `ForbiddenException`, `MfaRequiredException`, `NotFoundException`,
  `ConflictException`, `ValidationException`, `TooManyRequestsException`) e as
  de paginação (`OrderByNotAllowedException`, `PageSizeTooLargeException`,
  `UnknownFilterKeyException`). O envelope de erro é igual ao do
  `tempest-fastapi-sdk` 0.385.0 byte a byte, provado por teste de contrato
  contra fixtures gravadas de um app FastAPI real.
- `#[derive(AppException)]` (crate `tempest-rust-sdk-macros`): `code`
  obrigatório e `parent` para herdar status, mensagem e `field`.
- `MessageCatalog`, `default_message_catalog()` com as 362 mensagens PT-BR/EN-US
  do Python, `parse_accept_language` e `NegotiateOptions`.
- `schemas`: paginação por página (`BasePaginationFilterSchema`,
  `CompactPaginationFilterSchema` e as respostas), por cursor
  (`CursorPaginationFilterSchema`, `encode_cursor`/`decode_cursor`) e de
  sincronização (`SyncFilterSchema`); `BaseSearchSchema`; `BaseResponseSchema`
  e os mixins; `BaseSchema` (`to_dict`, `to_json`); `strip_whitespace`;
  `build_pagination_link_header`. Os limites por endpoint vêm de
  `PaginationFilterConfig`, `CursorPaginationFilterConfig` e `SearchConfig`.
- Validação própria (`Validate`, `ValidateError`, `ValidationErrorItem`) com os
  itens de erro do Pydantic (`type`, `loc`, `msg`, `input`, `ctx`), mais as
  restrições em `schemas::constraints`. Substitui o `garde` (D10).
- Datas UTC no formato do Pydantic (`utc_datetime`, `format_utc`, `parse_utc`):
  seis casas de fração ou nenhuma.
- `db` (features `sqlite` e `postgres`, sobre SeaORM 2.0): `AsyncDatabaseManager`
  com as opções do Python, aceitando a URL do SQLAlchemy e mascarando a senha;
  o atributo `#[model(name = "...")]`, que acrescenta `id`, `is_active`,
  `created_at`, `updated_at` (e `deleted_at` com `soft_delete`) e preenche os
  padrões; `Filters`, `filters_condition` e `build_filter_condition` com as
  convenções de chave do Python (`__gte`, `__in`, `__between`, `__contains`,
  `start_in`…); `Q` com `&`, `|`, `!` e `Where`. Um teste de contrato roda os
  mesmos 47 filtros e 6 árvores `Q` contra um repository Python no SQLite.
- `InvalidFilterValueException` (`422 INVALID_FILTER_VALUE`).
- `BaseRepository` (D13): `get`, `get_or_none`, `get_by_id`, `exists`, `first`,
  `list`, `count`, `search` (com `TokenMatchEnum` e colunas secretas),
  `paginate`, `cursor_paginate`, `add`, `add_all`, `update`, `delete`,
  `delete_many`, `soft_delete`, `restore`, `transaction` e `savepoint`. As
  opções do construtor Python ficam em `RepositoryOptions`. O cursor é igual
  ao do Python byte a byte; um teste de contrato compara 40 leituras e 14
  passos de escrita com o repository Python no SQLite.
- `#[model(secret_columns = [...])]`, o `__secret_columns__` do Python.
- `services::BaseService` e `controllers::BaseController` (D13): os métodos do
  Python, com a resposta mapeada por `From<Model>`; `update` aplica só os
  campos não nulos do schema. Teste de contrato compara o JSON de 10 passos
  com o `BaseController(BaseService(...))` Python, byte a byte.
- `api` (feature `api`): `register_exception_handlers` com
  `ExceptionHandlerOptions` (envelope para `AppError`, pânico → 500 com
  `request_id`, status de erro sem corpo → JSON, `envelope_client_errors`,
  tradução do `detail` por catálogo); `make_locale_resolver` e
  `RequestLocale`; `RequestIdMiddleware`, `RequestId` e `get_request_id`;
  `make_health_router` com `HealthRouterOptions` e `health_check`;
  `run_server` em `127.0.0.1:8000`. Teste de contrato compara status,
  headers e corpo de 25 requisições com um app FastAPI real.
- `#[derive(Schema)]` com `#[schema(gt, ge, lt, le, min_length, max_length,
  default, validate)]`: converte e rejeita como o Pydantic (todos os erros,
  `input` cru, `ctx` no tipo do campo). `Schema::model_validate`,
  `parse_input` e `parse_query`. Datas pelo `speedate`, o parser do
  pydantic-core. Teste de contrato compara 161 entradas com o Pydantic.
- `api::ValidJson` e `api::ValidQuery`: o `422` do FastAPI
  (`RequestValidationError`); `envelope_validation_errors` o põe no envelope,
  com as mensagens traduzidas pelo catálogo. O teste de contrato HTTP passa
  a 59 requisições.
- `openapi` (feature `openapi`, sobre `utoipa` 6): `Raises<(...)>` para o
  `responses(...)` do `#[utoipa::path]` (o `@raises` do Python),
  `error_responses` com `ErrorResponsesOptions` (catálogo, locale,
  `descriptions`), `ErrorDoc`, o component `ErrorResponseSchema` gravado do
  Python e `docs_router`, que serve `/openapi.json`, `/docs`,
  `/docs/oauth2-redirect` e `/redoc` com o HTML do FastAPI byte a byte.
  `AppException` ganha `SUMMARY` e `details_example()`; o derive lê o summary
  do doc comment e aceita `summary` e `details_example` (JSON conferido na
  compilação). `ErrorResponseSchema` também existe sem a feature, para ler o
  envelope.
- `testing` (feature `testing`): `make_test_database` com
  `TestDatabaseOptions` (SQLite em memória privado por chamada, tabelas pelo
  `SchemaBuilder` do SeaORM em ordem de FK), `ModelFactory` (`build`,
  `create`, `create_many`, padrões por índice da linha) e `seq`.
- `auth` (feature `auth`): `PasswordUtils` (bcrypt `$2b$`, `verify` com
  truncamento legado, `dummy_verify`), `PasswordPolicy`,
  `check_password_policy`, `generate_password`, `JwtUtils` (HS256/384/512,
  tokens byte a byte iguais aos do `PyJWT`, validação na ordem do `PyJWT`) e
  as exceções `InvalidTokenException` / `ExpiredTokenException`. Contrato com
  46 casos de decode, 6 de encode, 17 de política e 16 de bcrypt.
- `auth`: o vocabulário de `token_types` (`ACCESS_TOKEN_TYPE`,
  `REFRESH_TOKEN_TYPE`, `MFA_TOKEN_TYPE`, `STREAM_TOKEN_TYPE`, `AMR_*`,
  `PASSWORD_AMR`, `MFA_AMR`, `MFA_AMR_METHODS`, `ACT_CLAIM`) e as funções
  `token_type_allowed` (com `TokenTypeOptions`), `token_actor` e `token_amr`.
  Com `api` + `auth`, os extractors `BearerToken` (e `Option<BearerToken>`
  para o `soft=True`) e `MfaToken`, portas de `make_bearer_token_dependency`
  e `make_mfa_required_dependency`, configurados por `BearerTokenAuth` /
  `MfaRequiredAuth` numa `Extension` (D15), e a constante
  `MISSING_TOKEN_MESSAGE`. Contrato com 828 casos de `token_type_allowed`, 10
  de `token_actor`, 10 de `token_amr` e 72 requisições contra um app FastAPI
  real.

- `core` (sempre compilado, como o `core` do Python): `configure_logging` com
  `LoggingOptions` (stdout JSON ou texto, um arquivo por nível, `500.log` pelo
  campo `http_500`, rotação por tamanho do `RotatingFileHandler`),
  `configure_root_once`, `reinitialize_logging`; `JsonFormatter` (também como
  layer do `tracing_subscriber`) com a linha do `JSONFormatter` Python byte a
  byte; `LogRecord`, `LogLevel`, `format_timestamp`; `get_request_id` e
  `with_request_id`; redação inteira (`RedactionPolicy`,
  `RedactionPolicyOptions`, `RedactionFilter`, `redact_capability_url`, os
  padrões `EMAIL_PATTERN`, `BEARER_PATTERN`, `JWT_PATTERN`,
  `SECRET_KEY_PATTERN`, `CAPABILITY_PATH_PATTERN`, `CAPABILITY_QUERY_PATTERN`
  e `DEFAULT_REDACT_KEYS`). Os handlers de erro marcam os 500 com `http_500`.
- `api::AccessLogMiddleware` com `AccessLogOptions` (os kwargs do Python, sem
  `include_layer_timings`) e `api::get_client_ip_from_scope` /
  `parse_client_ip` sobre `ConnectInfo`. Teste de contrato
  (`tests/core_contract.rs`) compara 238 textos redigidos, 64 chaves, 42
  valores, 10 linhas JSON byte a byte, 4 cenários de rotação, 31 IPs e a
  linha de log de 18 requisições com o Python.
- Dependências novas: `tracing-subscriber` e `fancy-regex` (D9); `tracing` e
  `tokio` (`rt`) passam a ser obrigatórias, porque o `core` não tem feature.
  `api::get_request_id` continua exportado, agora vindo de `core`.
- `settings` (feature `settings`): `#[derive(Settings)]` e o trait
  `BaseAppSettings` (`load`, `load_from`, `load_with_warnings`,
  `production_violations`, `disabled_integrations`, `model_dump`), com
  `SettingsSources` para montar ambiente, `.env` e valores de construtor sem
  tocar no processo. Lê como o `pydantic-settings` do `BaseAppSettings`: nome
  do campo em maiúsculas, ambiente acima do `.env`, lista e mapa em JSON,
  conversão lax e erros do Pydantic, `ENV=test` sem `.env`. Parser `.env`
  próprio com a semântica do `python-dotenv` (`parse_dotenv`,
  `dotenv_values`). Fragmentos `EnvironmentSettings` (guard de produção),
  `ServerSettings`, `DatabaseSettings` (`database_options()` com `db`),
  `CorsSettings` e `LogSettings`, com os validadores e as mensagens do Python;
  `AppEnvironment`, `PublicScheme`, `DocsLocale` e `normalize_docs_locale`.
  Variáveis renomeadas (`deprecated_env_aliases`,
  `deprecated_env_converters`, `ENV_ALIASES_STRICT`) com conflito e aviso.
  Teste de contrato compara 92 builds, 26 arquivos `.env` e 10 listas de
  violação com o `tempest-fastapi-sdk` 0.385.0 (`pydantic-settings` 2.15.0,
  `python-dotenv` 1.2.3).
- `settings`: a configuração das integrações, só ela (o cliente de cada uma
  chega depois): `WebPushSettings`, `FirebaseSettings`, `PushSettings`,
  `StorageSettings` (com `StorageBackend`, `StorageBucketCredential`, as
  variáveis `MINIO_*` como alias depreciado e `MinioSettings`
  `#[deprecated]`), `GenAiSettings`, `HostedGenAiSettings` (com
  `HostedProvider`, `HostedGenAiError`, `GOOGLE_EFFORT_VALUES`),
  `OpenPixSettings` (`OpenPixEnvironmentEnum`), `MercadoPagoSettings`,
  `RevenueCatSettings`, `HostBridgeSettings`, `ApifySettings`,
  `LinkedInSettings`, `ZapSettings`, `GoogleDriveSettings`,
  `GooglePlacesSettings` e `GmapsScraperSettings`, com os validadores, o
  guard de produção, o kill-switch (`disabled_integrations()`) e os
  `*_kwargs()` de cada uma, que devolvem os `*Kwargs` do `settings/kwargs.py`
  (`StorageKwargs`, `HttpClientKwargs`, `OpenAiKwargs`...).
  `check_vapid_subject` / `is_valid_vapid_subject` portam a regra do
  `py_vapid`. `SecretStr` mascara `HOST_BRIDGE_TOKEN` e o segredo de cada
  bucket no `Debug`, no `Display` e no `model_dump()`. Teste de contrato com
  80 builds (dump, erros, violações, integrações desligadas e todos os
  `*_kwargs()`), 25 assuntos VAPID e 26 endpoints de storage contra o
  `tempest-fastapi-sdk` 0.385.0; 12 mutações nas regras centrais, todas
  reprovadas.
- `#[derive(Settings)]`, por campo: `before = path`
  (`field_validator(mode="before")`) e `allow_inf_nan = false`
  (`finite_number`, também no `#[derive(Schema)]`). `FromInput` e
  `SettingsField` para `IndexMap<String, T>` (o `dict[str, T]`) e
  `From<&str>` / `From<String>` para `SecretStr` (D26, emenda à D24). Os
  `model_validator` das integrações usam o mecanismo da D24, e o contrato
  delas mede de novo a ordem dele.
- `#[settings(validate = ...)]` e `schemas::input::value_error`: validador de
  campo com o `value_error` do Pydantic.
- `settings`: fragmentos `AuthSettings` (os 73 campos `AUTH_*` dos fluxos de
  signup, ativação, reset, troca de e-mail, páginas, MFA, WebAuthn, OAuth e
  cookies, com os validadores e as mensagens do Python) e `OAuthSettings`
  (`oauth_redirect_uri`, `google_kwargs`, `github_kwargs` com
  `OAuthRedirectOptions`, `GoogleOAuthKwargs`, `GitHubOAuthKwargs`). Valores
  fechados `AuthLocale`, `TokenDelivery`, `WebAuthnRequirement` e
  `CookieSameSite` (com `api`, `api::SameSite::from`). O guard de produção
  recusa `AUTH_AUTO_ACTIVATE`, `AUTH_RETURN_TOKEN_IN_RESPONSE` e link de
  e-mail sem `https` ou com host local/reservado, e pula os links quando a
  struct desligou a integração `email`. Teste de contrato compara 94 builds,
  10 listas de violação, 89 links e 7 callbacks com o Python.
- `#[settings(production_violations_with_disabled = ...)]` e
  `BaseAppSettings::production_violations_within` (D25): a regra de produção
  de um fragmento recebe as integrações que a struct de fora desligou, como o
  mixin do Python lê o atributo do irmão. `production_violations()` virou
  método provido do trait.
- `core::Timed`, `with_layer_timings`, `record_layer_timing` e
  `get_layer_timings`: o `core.timing` do Python, e `include_layer_timings`
  no `AccessLogMiddleware` (chave `layers`). Contrato com 7 chamadas e as
  linhas do access log gravadas do Python com relógio fixo. Campo
  `<chave>_json` do `tracing` sai aninhado no JSON (`JSON_FIELD_SUFFIX`).
- `api::Db`, `api::Inject<T>` e `api::FromConnection` (D16): a conexão e o
  controller por requisição, o `session_dependency` e o `Depends` do Python.
  `BaseRepository::owned` / `owned_with_options` guardam a conexão própria.
- Página "Primeiro serviço": tutorial do model ao teste que sobe o app
  inteiro; os blocos rodam como doctest.
- `api::BodySizeLimitMiddleware`: `413 REQUEST_BODY_TOO_LARGE` pelo
  `Content-Length` declarado ou contando o corpo em streaming, com
  `exclude_prefixes`. Teste de contrato com 10 corpos gravados do Python.
  Dependência nova: `http-body` (o trait de body do hyper, já transitiva).
- `api::CorsLayer` e `CorsOptions`: o `apply_cors` do Python, port do
  `CORSMiddleware` do Starlette (preflight `200 OK` / `400 Disallowed CORS
  ...`, origem ecoada, `Vary`, `fullmatch` da regex). Teste de contrato com 85
  respostas gravadas (17 requisições × 5 configurações). Com `settings`,
  `CorsOptions::from(&CorsSettings)`. O guard de produção do `CorsSettings`
  passa a compilar a regex no `fancy-regex`, o motor do layer: padrão com
  look-around que aceita qualquer origem é recusado, como no Python.
- `api::CsrfMiddleware`, `CsrfToken`, `CsrfTokenOptions`, `SameSite` e
  `generate_csrf_token`: o `CSRFMiddleware` (double-submit cookie, comparação
  em tempo constante, cookie lido como o Starlette) e o
  `make_csrf_token_dependency` do Python. Teste de contrato com 105
  requisições (35 × 3 configurações) e 20 pedidos de token.
- `api::HoneypotBanMiddleware`, `BanStore`, `MemoryBanStore`,
  `DEFAULT_HONEYPOT_PATTERNS` e `DEFAULT_HONEYPOT_QUERY_PATTERNS`: bane o IP na
  primeira sonda de scanner, falhando aberto. Teste de contrato com as fontes
  dos padrões, 112 alvos de `matches`, 60 requisições com os bans gravados,
  store que falha e expiração com relógio parado.
- `api::GracefulShutdownMiddleware` e `GracefulShutdownOptions`: `503` com
  `Retry-After` durante a drenagem, contagem das requisições em andamento,
  `wait_drained` e `install_signal_handlers` (Unix). Contrato com o cenário de
  drenagem do Python e teste em socket real.
- `run_server` entrega `ConnectInfo<SocketAddr>` ao app e para também no
  `SIGTERM`, como o uvicorn (D17).
- `api::IdempotencyMiddleware`, `IdempotencyOptions`, o trait
  `IdempotencyStore` e `MemoryIdempotencyStore`: o `Idempotency-Key` do
  Python (escopo por credencial, `422 IDEMPOTENCY_KEY_REUSED` para chave
  reusada com outro pedido, `Set-Cookie` fora da repetição, `5xx` não
  guardado, stream não lido, concorrência serializada). Teste de contrato com
  28 cenários / 78 requisições, 2 casos de concorrência e relógio controlável.
- `api::sign_path`, `verify_path` (e `*_at`), o extractor `SignedPath` com
  `SignedPathAuth`, e as exceções `InvalidSignedUrlException` /
  `ExpiredSignedUrlException` (`403`): URLs iguais às do Python byte a byte.
  Contrato com 22 assinaturas, 17 verificações e 29 requisições HTTP.
- `api::set_cookie` / `clear_cookie` (`SetCookieOptions`,
  `ClearCookieOptions`, `SameSite`, `CookieError`): o `Set-Cookie` do
  Starlette com os padrões endurecidos do SDK. Contrato com 30 casos.
- A feature `api` passa a ligar `hmac` e `sha2` (já usadas pelo `auth`) e
  `axum/original-uri`.
- Rate limit (feature `api`): `RateLimitMiddleware` (janela deslizante,
  `RateLimit-*`, `Retry-After`, `429 TOO_MANY_REQUESTS`, `exempt_paths` /
  `exempt_prefixes`), `make_rate_limit_dependency` (limite por rota como
  `tower::Layer` para `route_layer`, D19), `MemoryRateLimitStore`,
  `FailOpenRateLimitStore`, o trait `RateLimitStore`, `key_by_ip`,
  `key_by_header`, `key_by_jwt_claim`, `key_by_jwt_subject`,
  `key_by_body_field` e o trait `JwtDecoder` (implementado pelo `JwtUtils`).
  Página nova "Limite de requisições". Teste de contrato com relógio falso nos
  dois lados: 56 requisições em 14 cenários do middleware, 31 nas rotas
  limitadas, 220 + 80 chaves.
- `throttle` (sempre compilado): `AttemptThrottle` (`status`, `hit`,
  `reserve`, `release`, `reset`, `raise_if_blocked`), `ThrottleBackend`,
  `InMemoryThrottleBackend`, `ThrottleStatus` e `login_throttle_key`. Teste de
  contrato com 50 operações, 21 verbos do backend e 5 chaves de login.
- `core`: `Clock`, `monotonic`, `BoxFuture` e `BoxError`, as formas dos
  backends plugáveis. `sha2` passa a ser dependência da base (era só do
  `auth`); a feature `api` liga `axum/matched-path`.
- `authz` (sempre compilado): `PermissionRegistry<U>` com `register`,
  `register_async`, `clear`, `has_perm`, `check_permission`,
  `from_predicates`, `with_superuser` e `with_permission_resolver`; o trait
  `AuthUser`; com `api`, `PermissionChecker` + o extractor `Permitted<U>`
  (`make_permission_checker`) e `user_getter` / `object_getter`.
- `auth`: os guards `require_authenticated`, `require_active`,
  `require_admin`, `make_flag_guard` e `make_value_guard` (`GuardOptions`,
  `GuardException`, `FlagGuard`). Com `api` + `auth`: `JwtUser<U>` e
  `Option<JwtUser<U>>` (`make_jwt_user_dependency`, configurado por
  `JwtUserAuth` com um loader genérico, D20), `JwtUser::getter` /
  `soft_getter`, `RoleToken` / `RoleAuth` (`make_role_dependency`) e
  `PermissionToken` / `PermissionAuth` (`make_permission_dependency`).
- `api`: `TokenAuth` (`make_token_dependency`, um `Layer` com
  `Cache-Control: no-store`) e `require_x_token`. Contrato com 72 casos de
  padrão, 280 de `has_perm`, 4 de `check_permission`, 12 de `require_x_token`
  e 265 requisições contra um app FastAPI real.
- `auth::TotpHelper` (feature `mfa`, que liga `auth`): `generate_secret`,
  `provisioning_uri`, `verify` e `matching_step` com relógio injetável. Código
  e URI iguais aos do `pyotp`, provados por 386 verificações gravadas do
  Python. Dependência nova: `sha1` (RustCrypto, mesma família do `sha2`).
- `auth::generate_opaque_token`, `hash_opaque_token`, `verify_opaque_token`:
  o token opaco de uso único do Python, com o mesmo hash.
- `email::EmailUtils` (feature `email`, sobre o `lettre`): `send` e
  `send_many` com `BulkEmailReport` (`5xx` em `permanent`, `4xx` em
  `transient`), `EmailAttachment` com a validação e o `mimetypes` do Python.
  Teste de contrato contra um servidor SMTP falso em processo: a conversa
  SMTP e o MIME normalizado de 30 cenários gravados do Python.
- `IntegrationDisabledException` (`503 INTEGRATION_DISABLED`) e
  `EmailDeliveryException` (`503 EMAIL_UNAVAILABLE`).
- `settings::EmailSettings`: `SMTP_*` e `EMAIL_ENABLED`, guard de produção,
  `disabled_integrations()` e `email_utils()`.
- Páginas "MFA e tokens opacos" e "E-mail".
- `settings`: fragmentos de infraestrutura `RedisSettings`,
  `RabbitMqSettings`, `JwtSettings` (`jwt_options()` com `auth`),
  `UploadSettings`, `TokenSettings`, `KafkaSettings` (com
  `KafkaSecurityProtocolEnum` e `KafkaSaslMechanismEnum`), `TaskIqSettings`,
  `SessionSettings` (`session_cookie_kwargs()` /
  `session_cookie_delete_kwargs()`, com `SessionCookieKwargs`,
  `SessionCookieDeleteKwargs` e `SessionCookieSameSite`; com `api`, viram
  `SetCookieOptions` / `ClearCookieOptions`) e `WebSocketSettings`, com os
  defaults, as restrições, os validadores e as regras de produção do Python.
  `SecretStr` (mascarado no `Debug` e no dump), `set[str]` como
  `BTreeSet<String>` e `#[settings(model_validator = ...)]`, o
  `@model_validator(mode="after")` do Python, rodando na ordem do Pydantic
  junto com o guard de produção (D24). Contrato com 57 builds, 9 listas de
  violação e 3 conjuntos de mapeamentos contra o `tempest-fastapi-sdk`
  0.385.0.

- `alerts` (D23): `AlertNotifier` (`AlertNotifierOptions`, `AlertConfigError`,
  `notify`, `dispatch`, `drain`), `AlertSchema`, `AlertSourceEnum`, os traits
  `AdminMailer` e `AlertChannel`, `AlertRecipientsProvider`,
  `EmailAlertChannel` (`EmailAlertChannelOptions`), `static_recipients`,
  `fingerprint_of`, `ALERT_SUMMARY_MAX_LENGTH`, `UNMATCHED_ROUTE`,
  `SUPPRESSED_COUNT_TTL_SECONDS` e, com `api`, `server_error_alert` /
  `make_server_error_alert`. `api`: `ExceptionHandlerOptions::on_server_error`
  com `ServerError` / `ServerErrorCallback`. `core`: `AppErrorSeverityEnum`,
  `DEFAULT_ALERT_*`, `make_sentry_before_send` / `SentryBeforeSend`,
  `SENTRY_FILTERED`, `SENTRY_META_KEY`. `settings`: `AlertSettings`,
  `AlertKwargs`, `EmailAlertKwargs`. Contrato com 11 eventos de Sentry, 15
  e-mails, 10 alertas de `5xx`, 6 filtros de status, 7 cenários do notifier
  (27 passos, 89 chamadas ao backend comparadas uma a uma), 13 builds de
  `AlertSettings`, 16 pares de severidade e 8 *fingerprints*.
- `otel` (feature nova, liga `api`; D22): `setup_tracing` com
  `TracingOptions` (resource com `service.name` e `service.instance.id`,
  sampler `ParentBased(TraceIdRatioBased)`, exportador OTLP/gRPC ou
  `ConsoleSpanExporter`), `OpenTelemetryMiddleware` (o span `SERVER` do
  `FastAPIInstrumentor`, com os mesmos nome, escopo e atributos),
  `extract_traceparent`, `ProviderHook` e `TracingConfigError`;
  `opentelemetry` e `opentelemetry_sdk` reexportados em `api`.
  `Timed::run` abre o span `"<camada>.<op>"` e o `JsonFormatter` grava
  `trace_id`/`span_id` do span ativo. `run_server` põe `ServerAddress` em
  cada requisição. Contrato com 13 requisições (spans e linhas de log), 1
  chamada de `Timed` fora de requisição, 19 `traceparent`, 32 decisões de
  sampler, 4 resources, 4 ratios inválidos, 8 endpoints OTLP e a saída do
  exportador de console, gravados de um app FastAPI com `InMemorySpanExporter`.
  Dependências novas: `opentelemetry`, `opentelemetry_sdk` e
  `opentelemetry-otlp` (D9).
- `Timed::run` passa a exigir `E: Display` (é o `exception.message` do
  span).
- `cache` (feature `cache`, sobre o crate `redis` 1.8): `AsyncRedisManager`
  (`connect`, `disconnect`, `client`, `client_proxy`, `health_check`,
  `with_config`), `RedisClient`, `CacheError`, `DEFAULT_CONNECTION_RETRIES`;
  `cached` + `Cached::call`, `CachedOptions`, `CacheArgs`, `TagSpec`,
  `default_key_builder`; `CacheInvalidator` (`invalidate_namespace`,
  `invalidate_tag`, `invalidate_tags`, `invalidate_keys`),
  `namespace_registry_key` e `tag_registry_key`. O crate `redis` sai
  re-exportado em `cache::redis`. Página nova "Cache e stores Redis".
- Stores Redis com `api` + `cache`: `RedisRateLimitStore` (o mesmo script Lua
  do Python, no relógio do servidor), `RedisBanStore` e
  `RedisIdempotencyStore`; e `RedisClient` como `ThrottleBackend` do
  `AttemptThrottle`. Chaves, valores e TTLs iguais aos do Python: um Redis
  serve as duas linguagens. Teste de contrato contra um Redis real nos dois
  lados (`make fixtures` / `make test`): 8 chaves, 28 operações em 6 cenários
  do `cached`, 6 hits do rate limit (mais o SHA-1 do script), 17 operações do
  throttle, 6 do ban, 15 da idempotência e 10 de falha aberta.
- `make test` e `make fixtures` sobem um Redis descartável
  (`scripts/with_redis.sh`) e exportam `TEMPEST_TEST_REDIS_URL` (D27).
- `flags` (D32): `coerce_flag`, o trait `FeatureFlagBackend` (`FlagFuture`),
  `MemoryFeatureFlagBackend`, `EnvFeatureFlagBackend`
  (`EnvFeatureFlagBackendOptions`), `CompositeFeatureFlagBackend`,
  `FeatureFlags` (`FeatureFlagsOptions`, `IsEnabledOptions`) e
  `FeatureFlagError`, sem feature; `RedisFeatureFlagBackend`
  (`RedisFeatureFlagBackendOptions`) com `cache`, no mesmo hash
  `feature_flags` (`"1"`/`"0"`, sem TTL) que o Python; e a guarda de rota
  `make_flag_dependency` (`FlagDependency`, um `tower::Layer`,
  `FlagDependencyOptions`) com `api`. Teste de contrato contra
  `scripts/python_flags_fixtures.py`: 32 valores do `coerce_flag`, 114
  operações em 17 cenários de backend (com o *dump* do Redis depois de cada
  uma) e 19 requisições a rotas guardadas. Página nova "Feature flags".

- `http` (feature, o extra `[http]` do Python, sobre `reqwest` + `rustls`):
  `HttpClient` com retry, circuit breaker por host, propagação do request id,
  `RequestBody` (JSON, form, multipart, bytes ou stream), `stream` /
  `stream_bytes` e `HttpClientError`; `EgressGuard` (também como resolvedor
  de DNS do cliente, contra DNS rebinding), `is_public_address` e
  `is_public_ip`. Contrato contra o `HTTPClient` Python no mesmo servidor
  HTTP falso: 32 cenários (tentativas, sleeps, breaker, cada requisição
  recebida), 84 endereços e 54 URLs de egress.
- `retry` (sempre compilado): `RetryPolicy`, `async_retry` com as linhas de
  log do Python e o `Sleep` injetável.
- `webhooks`: `WebhookSignatureVerifier` (HMAC SHA-1/SHA-2, hex ou base64,
  prefixo), o extractor `VerifiedWebhook` com janela de timestamp (`api`) e
  o `WebhookSender` com retry e guard de egress ligado (`http`). Contrato:
  40 assinaturas (mais 48 de algoritmo que o Rust recusa), 60 requisições
  contra o app FastAPI e 14 cenários do sender, byte a byte.
- Páginas "Cliente HTTP" e "Webhooks".

- `auth::service` e `auth::router` (features `auth` + `api` + `db` +
  `settings`): o fluxo de conta do Python. `UserAuthService<U>` sobre qualquer
  `#[model(..., user)]` (cadastro, `admin_create_user`, `admin_set_password`,
  ativação e reenvio, login, par JWT, refresh opaco rotacionado por família com
  detecção de reuso, logout, revogação por usuário, links de uso único,
  política de senha, recusa de link por conta) e `make_auth_router` com
  `signup`, `activate/{token}`, `activation/request`, `login`, `refresh`,
  `logout`, `me` e as rotas de cookie (`AUTH_TOKEN_DELIVERY` `cookie`/`both`),
  throttles de login e cadastro, envio de e-mail depois da resposta
  (`BackgroundEmails`) e os pontos de extensão `signup_schema`, `on_signup`,
  `mfa_challenge`, `add_session_revoker` e `add_passkey_revoker`. Também
  `AuthSession`, `AuthMailer` (implementado pelo `EmailUtils`),
  `auth::token_delivery` (`AuthCookieConfig`, `apply_auth_cookies`,
  `clear_auth_cookies`), `auth::login_flow::throttled_login`,
  `auth::exceptions` (`AccountInactiveException`,
  `EmailLinkForbiddenException`, `LoginThrottledException`,
  `SignupThrottledException`, `AuthExceptions`), `auth::locale` e
  `auth::schemas`. `db`: `#[model(user)]`, `BaseUserModel`, `stamp_user` e as
  tabelas `user_token_model`, `user_refresh_token_model` e
  `user_recovery_code_model`. `schemas`: `EmailStr` (o `email-validator` no
  caminho ASCII). `email`: `EmailUtils::render_template`, `EmailTemplates`,
  `EmailUtilsOptions::template_dir` e os templates de auth do Python, sobre o
  `minijinja` (D31). Contrato com 7 cenários, 76 requisições, 6 e-mails e 28
  linhas contra um app FastAPI real (status, `Set-Cookie`, `Retry-After`,
  corpo, e-mail com o HTML, linhas das três tabelas).
- `sessions` (feature `sessions`, D33): `MemorySessionStore` e
  `RedisSessionStore` (chave `tempest:sess:<hash>`, JSON e TTL iguais aos do
  Python: um Redis serve as duas linguagens), `SessionAuth` (login, `resolve`
  com renovação deslizante e `touch` atômico, rotação do id no login,
  `revoke`, `revoke_all`, `list_sessions`, `revoke_by_public_id`),
  `StaticCredentialAuthenticator` e `STATIC_CREDENTIAL_NAMESPACE`,
  `SessionMiddleware`, os extractors `CurrentSession` e `SessionUser<U>`,
  `redirect_to` / `redirect_to_login` e `make_session_router` (login,
  logout, `me`, lista, revogação). O usuário entra pelo trait
  `SessionUserLoader`. Teste de contrato contra um app FastAPI real: 50
  passos por cenário (Redis com e sem `SESSION_SLIDING`, memória), com
  `Set-Cookie`, status, corpo e dump do Redis a cada passo, relógio e ids
  fixados. Página nova "Sessões no servidor".
- `storage` (feature `storage`; `storage-encryption` é alias, D34):
  `LocalObjectStorageClient` (`put_object`, `write_stream`, `stat_object`,
  `stream_object`, `list_objects`, `list_buckets`, `remove_object(s)`,
  `download_response`, `presigned_get_url`, `presigned_put_url`,
  `presigned_post_policy`, `verify_link`, `encrypt_existing`, `reencrypt`,
  `from_kwargs`, `with_clock`), a criptografia em repouso
  (`LocalObjectCipher`, `EncryptedHeader`, `BlockEncryptor`,
  `EncryptedObjectReader`, `block_layout`, `check_encryption_keys`) e
  `make_local_storage_router` (download com `ETag`, `Range`, `304`/`206`/`416`,
  `If-Range`; upload por `PUT` e por formulário com política). Também
  `object_download_response` + `DownloadableStore`, as funções de cache HTTP
  (`resolve_byte_range`, `is_not_modified`, `if_range_allows`,
  `parse_http_date`...) e `StorageIntegrityException`,
  `FileTooLargeException`, `FileTooSmallException`. Página nova
  "Armazenamento local". Arquivo cifrado, `meta.json` e URL assinada iguais
  aos do Python byte a byte: contrato com 9 arquivos cifrados, 11 faixas, 17
  arquivos danificados, 10 layouts, 7 anéis inválidos, as chamadas do
  cliente e 81 requisições HTTP gravadas de um app FastAPI. Dependências
  novas: `aes-gcm`, `md-5` e a feature `multipart` do axum (`multer`).
- `storage` S3/MinIO (feature `minio`, o nome do extra Python, D38):
  `AsyncMinioClient` (`ensure_bucket`, `bucket_exists`, `list_buckets`,
  `remove_bucket`, `put_object` com *multipart* na divisão do `minio-py`,
  `put_object_stream`, `fput_object`, `fget_object`, `get_object_bytes`,
  `stream_object`, `stat_object`, `list_objects`, `copy_object`,
  `remove_object`, `remove_object_version`, `remove_objects`,
  `download_response`, `serve_object`, `presigned_get_url`,
  `presigned_put_url`, `presigned_post_policy`, `accel_redirect_response`,
  os lotes `put_objects`, `get_objects_bytes` e `presigned_get_urls`,
  `from_kwargs`, `with_clock`), `BucketRoutedMinioClient` (alias, rotas em
  `MinioOptions::bucket_credentials` com `S3Credential`), `MinioOptions`,
  `CopyObjectOptions`, `AccelRedirectOptions`, `BatchOptions`,
  `PresignedGetUrlsOptions`, `PutObjectItem`, `download_overrides`,
  `S3Error` e `StorageError::S3`; `PutObjectOptions` ganhou `part_size`.
  SigV4 próprio: as URLs pré-assinadas e a política de `POST` são as do
  Python byte a byte com relógio fixo (10 clientes, 320 resultados). As
  chamadas rodam contra um MinIO descartável (`scripts/with_minio.sh`,
  container `trs-minio-<worktree>`): 59 passos e 10 downloads iguais aos do
  Python, `ETag` de *multipart* incluído. Página nova "Armazenamento S3 e
  MinIO". Dependência nova: `quick-xml`.
- `storage` tus (D40): o servidor de upload resumível tus 1.0 do Python
  (extensões *creation*, *termination*, *expiration* e `Idempotency-Key`).
  `make_tus_router` com `TusRouterOptions` (`prefix`, `max_size`,
  `max_chunk_size`, `expiration`, `current_user_id`, `on_complete`,
  `max_uploads_per_owner`, `max_bytes_per_owner`, `body_read_timeout`,
  `clock`), `TusCurrentUserId`, `TusCompleteCallback`; o trait `TusStore`
  (`list_uploads`, `purge_expired`) com `LocalTusStore` (feature `storage`) e
  `S3TusStore` + `S3TusStoreOptions` sobre o trait `TusObjectClient`
  (implementado por `AsyncMinioClient` e `LocalObjectStorageClient`);
  `TusUpload`, `TusUploadLocks`/`TusUploadGuard`, `parse_upload_metadata`,
  `encode_upload_metadata`, `sanitize_upload_filename`, `valid_upload_id`,
  `http_date` e as constantes `TUS_*`/`DEFAULT_TUS_*`; as 13 exceções
  `Tus*Exception` com os códigos do Python. Contrato contra a fixture do
  Python com relógio fixo: 82 requisições sobre o `LocalTusStore` (status,
  headers, corpo, arquivos e chamadas do `on_complete`), 17 chamadas diretas
  ao store e 18 requisições sobre o `S3TusStore` no MinIO descartável, com
  cada objeto do bucket. Página nova "Upload resumível (tus)". Dependência
  nova: `unicode-normalization` (o NFC do nome do arquivo).
- `auth::service` e `auth::router`, senha e e-mail (D35):
  `request_password_reset`, `confirm_password_reset`, `change_password`,
  `request_email_change`, `confirm_email_change`, `request_email_verification`,
  `confirm_email_verification`, `request_email_recovery`
  (`EmailRecoveryOptions`), `verify_current_password` e os e-mails
  `send_password_reset_email`, `send_email_change_email`,
  `send_email_verification_email`, `send_email_changed_notice`; as rotas
  `password-reset/request|confirm`, `password-change`,
  `email-change/request|confirm`, `email-verify/request|confirm` e
  `email-recovery/request` (com `AUTH_EMAIL_RECOVERY_ENABLED`), com as
  constantes de mensagem; a revogação de sessões e passkeys que esses fluxos
  disparam; o trait `SecondFactor` e `AuthRouterOptions::second_factor`, por
  onde o MFA entra; os schemas `PasswordResetRequestSchema`,
  `PasswordResetResponseSchema`, `PasswordResetConfirmSchema`,
  `PasswordChangeSchema`, `EmailChangeRequestSchema`,
  `EmailChangeConfirmSchema`, `EmailRecoveryRequestSchema`,
  `EmailChangeResponseSchema`, `PasswordResetToken`, `EmailChangeToken` e
  `EmailVerificationToken`. Contrato com 7 cenários, 106 requisições, 22
  e-mails, 16 revogações e 48 linhas contra um app FastAPI real. Página nova
  "Senha e e-mail".
- MFA no fluxo de auth (feature `mfa` + `auth`/`api`/`db`, D36):
  `#[model(..., user, mfa)]` com as colunas do `MFAMixin` (`totp_secret`,
  `totp_enabled_at`, `totp_last_step`); no `UserAuthService`,
  `is_mfa_enrolled`, `issue_mfa_token`, `second_factor_amr`, `mfa_enroll`,
  `mfa_confirm`, `mfa_verify`, `mfa_disable`, `mfa_reset`,
  `reauthenticate`, `change_password_with_mfa`, `verify_mfa_code`,
  `claim_totp_step` e `totp`, com as opções `MfaConfirmOptions`,
  `MfaVerifyOptions`, `MfaResetOptions`, `ReauthenticateOptions`,
  `ChangePasswordWithMfaOptions` e `UserAuthServiceOptions::totp_secret_factory`
  (`TotpSecretFactory`); com `AUTH_MFA_ENABLED`, o `make_auth_router` monta
  `/auth/mfa/enroll`, `/confirm`, `/verify` e `/disable`, e o `mfa_challenge`
  padrão passa a ser o do serviço; `MfaSecondFactor` implementa o
  `SecondFactor` da D35 (TOTP ou código de recuperação sob o
  `mfa_throttle`) e é o `second_factor` padrão, então `/password-change` e
  `/email-recovery/request` pedem o código de conta inscrita.
  `AuthRouterOptions::mfa_throttle`
  (`MFA_THROTTLE_MAX_ATTEMPTS`, `MFA_THROTTLE_WINDOW_SECONDS`), as exceções
  `MfaAlreadyEnrolledException`, `MfaNotEnrolledException` e
  `MfaThrottledException` e os schemas `MfaEnrollResponseSchema`,
  `MfaConfirmSchema`, `MfaVerifySchema` e `MfaDisableSchema`. Contrato
  contra um app FastAPI real: 4 cenários, 94 passos, `/password-change`
  com MFA incluído (status, corpo,
  `Set-Cookie`, `Retry-After`, códigos TOTP com relógio fixado e linhas das
  quatro tabelas). Página nova "Segundo fator (MFA)".
- Login social OAuth2/OIDC (features `auth` + `api` + `db` + `settings` +
  `http`, D37): em `api::oauth`, o trait `OAuthClient` (e
  `OAuthAudienceVerifier`), `OAuthUser`, `OAuthTokens`,
  `OAuthClientOptions`, `OAuthClientConfigError`, `OAuthError` (`502
  OAUTH_ERROR`), `OAuthProviderUnavailableException`,
  `generate_oauth_state`, `OAUTH_STATE_BYTES` e os clientes
  `GoogleOAuthClient`, `GitHubOAuthClient` (com `GoogleEndpoints`,
  `GitHubEndpoints` e as constantes `GOOGLE_*_URL`/`GITHUB_*_URL`) e
  `OidcProvider` (`OidcProviderOptions`, `tokeninfo_url` ou introspecção RFC
  7662); `db::user_oauth_account_model` com `unique_indexes()`; no
  `UserAuthService`, `login_with_oauth`, `authenticate_oauth`,
  `list_oauth_accounts` e `unlink_oauth_account`, com `OAuthLoginOptions` e
  `UserAuthServiceOptions::oauth_accounts`; com `AUTH_OAUTH_ENABLED` e
  `AuthRouterOptions::oauth_clients`, o `make_auth_router` monta
  `/auth/oauth/{provider}/login`, `/callback` e `/token`,
  `/auth/oauth/accounts` e `/accounts/unlink`, com o desafio do MFA quando a
  conta tem; as exceções `OAuthProviderNotConfiguredException`,
  `OAuthProviderDeniedException`, `OAuthStateMismatchException`,
  `OAuthCodeMissingException`, `OAuthEmailMissingException`,
  `OAuthEmailTakenException`, `OAuthEmailUnverifiedException`,
  `OAuthRegistrationDisabledException`, `OAuthAccountInactiveException`,
  `OAuthAccountNotLinkedException`, `OAuthTokenRejectedException`,
  `OAuthTokenAudienceMismatchException` e
  `OAuthAudienceUnverifiableException`; os schemas `OAuthAccountSchema`,
  `OAuthUnlinkSchema` e `OAuthTokenLoginSchema`; `auth::locale::default_display_name`.
  Contrato contra um app FastAPI real com o provedor num servidor HTTP falso
  em processo dos dois lados: 2 cenários, 66 passos, 58 pedidos ao provedor
  e 22 linhas. Página nova "Login social (OAuth/OIDC)".
- Passkeys WebAuthn (features `auth` + `api` + `db` + `settings` +
  `webauthn`, D41): `auth::webauthn` com `WebAuthnService`,
  `WebAuthnServiceOptions`, `WebAuthnConfigError`, o trait
  `WebAuthnChallengeStore` com `MemoryWebAuthnChallengeStore` e (feature
  `cache`) `RedisWebAuthnChallengeStore`, `CeremonyState`,
  `ChallengeFactory`, `ChallengeIdFactory`, `CHALLENGE_BYTES`,
  `CHALLENGE_ID_BYTES`, `COSE_ES256`, `COSE_EDDSA`, `COSE_RS256` e
  `SUPPORTED_ALGORITHMS`; `db::user_webauthn_credential_model`; com
  `AUTH_WEBAUTHN_ENABLED` e `AuthRouterOptions::webauthn`, o
  `make_auth_router` monta `/auth/webauthn/register/begin` e `/complete`,
  `/authenticate/begin` e `/complete`, `GET /credentials` e
  `/credentials/delete`; os schemas `WebAuthnOptionsSchema`,
  `WebAuthnRegisterBeginSchema`, `WebAuthnRegisterCompleteSchema`,
  `WebAuthnAuthenticateBeginSchema`, `WebAuthnAuthenticateCompleteSchema`,
  `WebAuthnCredentialSchema` e `WebAuthnDeleteSchema`;
  `UserAuthServiceOptions::webauthn_credentials` e
  `UserAuthService::webauthn_credentials_enabled`. O registro pede senha e,
  com MFA, o segundo fator; o login devolve o par com `amr` `["hwk"]`.
  `revoke_user_passkeys` passou a receber a sessão e apaga as credenciais
  nela. CBOR e COSE do `fido2` portados; assinatura ES256, EdDSA e RS256 pelos
  crates `p256`, `ed25519-dalek` e `rsa` 0.10. Contrato contra um app FastAPI
  real com um autenticador falso determinístico dos dois lados: 3 cenários,
  114 passos e as linhas de usuário, refresh e credencial; o
  `RedisWebAuthnChallengeStore` grava o mesmo `SET` do Python. Página nova
  "Passkeys (WebAuthn)".

- Auditoria, outbox e event sourcing (feature `db`, como no Python, onde
  são base; D39). `db::audit`: `#[model(..., audit_log)]` (e
  `audit_request` para `event`/`ip`/`user_agent`) com o trait
  `BaseAuditLogModel` (`new_entry`, `for_create`, `for_update`,
  `for_delete`, `for_event`), `#[model(audit_redact = [...])]` checado na
  compilação, `AuditActionEnum`, `AuditEntryOptions`, `AuditRequestContext`
  (`from_request` com `api`), `AuditEntryError`, `snapshot_model`,
  `audit_redacted_columns`, `redact_snapshot`, `diff_snapshots` e as
  constantes `AUDIT_*`; no `BaseRepository`, `snapshot`, `add_audited`,
  `update_audited`, `delete_audited` e `record_event`. `db::outbox`:
  `#[model(..., outbox)]` com `BaseOutboxModel::new_event`,
  `BaseRepository::save_with_outbox`, `OutboxRelay` (`drain_once`, `run`,
  `SKIP LOCKED` no PostgreSQL), `OutboxRelayOptions`, `RunOptions`,
  `OutboxPublish`, `OutboxStatusEnum` e `NewEventOptions`. Módulo novo
  `eventsourcing`: `DomainEvent`, `AnyDomainEvent`, `EventRegistry`,
  `EventMetadata`, `RecordedEvent` (`to_payload`), `AppendResult`,
  `Snapshot`, `StreamStateEnum`, `ExpectedVersion`, `EventStoreError`,
  `UnknownEventTypeError`, o trait `EventStore` com `Subscription`,
  `SqlEventStore` (snapshots, outbox na mesma transação, `with_session`,
  advisory lock com a chave do Python), as tabelas `event_log`,
  `event_stream`, `event_snapshot` e `projection_checkpoint` no `#[model]`
  com `event_unique_index`, `Aggregate`/`AggregateState`/
  `AggregateRepository`, `ProjectionRunner`, `CheckpointStore`,
  `InMemoryCheckpointStore` e `SqlCheckpointStore`; a exceção
  `WrongExpectedVersionException` (`409
  EVENTSOURCING_WRONG_EXPECTED_VERSION`). `core` ganhou `UtcClock`,
  `utc_clock` e `UuidFactory` (antes em `sessions` e `auth`, ainda
  reexportados lá). Contrato contra o SDK Python no SQLite: 13 entradas de
  auditoria, 8 escritas auditadas e 9 passos de outbox com as linhas depois
  de cada um (`tests/events_contract.rs`); 44 passos do event store com
  ids e relógio fixados, as 12 linhas do log e as 12 do outbox, e
  `json.dumps(to_payload())` byte a byte (`tests/eventsourcing_contract.rs`).
  Página nova "Auditoria, outbox e event sourcing". O KurrentDB ficou de
  fora (D39).
- `queue` (feature `queue`, D42): o broker RabbitMQ do
  `tempest_fastapi_sdk.queue` sobre o `lapin` 4.12 (sem TLS).
  `MessageBroker` (`rabbitmq`, `on`, `register`, `publish`, `publisher_for`,
  `connect`/`disconnect`, `is_connected`, `health_check`, `declare_topology`,
  `declare_retry_topology`, `replay_dead_letters`, `dead_letter`,
  `deduplicate`, `enable_tracing`, `add_middleware`), `Publisher<M>`,
  `Consumer` + `subscribe`, `AckPolicy`, `QueueSpec`/`DeadLetterSpec`/
  `ExchangeSpec`/`ExchangeBinding`, `retry_queues` + `ConsumerRetryPolicy`,
  `delivery_attempt`, `replay_headers`, `MemoryDedupStore` e
  `RedisDedupStore` (com `cache`), `message_key`, `inject_context`/
  `extract_context`/`consume_span` (trace com `otel`), `Payload`,
  `QueueMessage`, `ConsumeMiddleware`. Contrato contra o Python 0.385.0
  (FastStream 0.7.5): 141 casos sem broker (`tests/queue_contract.rs`, com o
  `RedisDedupStore` no Redis descartável) e, num RabbitMQ 4.4.1 descartável
  (`scripts/with_rabbitmq.sh`, ligado ao `make test` e ao `make fixtures`),
  15 publicações com corpo, headers e propriedades AMQP, 5 topologias com
  filas, exchanges e bindings, 9 decodificações no consumo, dedup,
  dead-letter, retentativa com atraso e replay
  (`tests/queue_rabbitmq_contract.rs`). Página nova "Fila de mensagens
  (RabbitMQ)". Os transportes Redis, Kafka e NATS e o `QueueMetrics` ficaram
  de fora (D42).

- Operação (D43). `checks` (sem feature): `CheckLevelEnum`, `CheckMessage`
  com `debug`/`info`/`warning`/`error`/`critical`, `CheckRegistry`,
  `default_registry`, `register_check`, `run_checks`, `run_system_checks`
  com `SystemCheckError`, o trait `CheckContext` (para todo
  `BaseAppSettings` e para `serde_json::Map`) e os cinco checks embutidos
  (`check_secrets`, `check_debug`, `check_cors`, `check_database`,
  `check_bind_host`). Feature `prometheus`: `CollectorRegistry`, `Counter`,
  `Gauge`, `Histogram`, `PrometheusMiddleware`, `make_prometheus_router`,
  `BusinessMetrics` e o texto do `generate_latest` do `prometheus_client`
  escrito à mão (`float_to_go_string`, `CONTENT_TYPE_LATEST`), sem o crate
  `prometheus-client`, que só escreve OpenMetrics. Logs: `LogSource`,
  `read_log_entries`, `clear_log_files`, `resolve_log_files`,
  `rotated_log_files`, `render_entries_markdown`, `render_entries_json` no
  `core`; `LogEntrySchema` e `LogFilesClearedSchema` nos `schemas`;
  `make_logs_router` com `LogsRouterOptions` e `RouteDependency` no `api`.
  `python::dumps_indent` é o `json.dumps(indent=2)`. Contrato contra o SDK
  Python com relógios roteirizados: mensagens e tags dos checks
  (`tests/checks_contract.rs`), exposição byte a byte, middleware e erros
  (`tests/metrics_contract.rs`), e status, cabeçalho, corpo e diretório depois
  de cada `DELETE` do `/logs` (`tests/logs_contract.rs`). Página nova
  "Operação: checks, métricas e logs".
- Push (D47). Feature `webpush`: `WebPushDispatcher` (JWT VAPID ES256 do
  `py_vapid` e cifra `aes128gcm` da RFC 8291 escritos sobre `p256`, `aes-gcm`
  e `hmac`, sem o crate `web-push`), `send`, `send_many` com concorrência
  limitada e poda por recusa de DNS repetida, `check_endpoint` sobre o guard
  de egress, `WebPushDispatcherOptions`, `WebPushBody`, `WebPushError` /
  `WebPushErrorKind`, `WebPushConfigurationError`, a sessão injetável
  (`WebPushSession`, `ReqwestWebPushSession`, `WebPushRequest`), os schemas
  (`WebPushSubscriptionSchema`, `WebPushKeysSchema`, `WebPushPayloadSchema`,
  `WebPushActionSchema`, `WebPushVibrate`, `WebPushDir`), a tabela
  `web_push_subscription_model`, `WebPushSubscriptionService` (`subscribe`,
  `unsubscribe`, `notify_user`, `notify_all` por cursor, `prune`) e
  `make_web_push_router` (`CurrentUserId`, `VapidPublicKey`,
  `WebPushRouterOptions`). Push unificado: `PushDispatcher`,
  `WebPushTransport`, `DeviceService`, `make_push_router`,
  `PushRouterOptions`, a tabela `device_token_model`, `PushPlatformEnum`,
  `PushDevice`, `PushPayloadSchema`, `DeviceRegistrationSchema`,
  `PushResult`, `PushFanoutResult`, `PushError` / `PushErrorKind`,
  `mask_push_token` e `NotifyDevicesOptions`. Features `webpush` + `firebase`:
  `FcmTransport`, `FcmTransportOptions`, `FcmCredentials` e `FcmConfigError`,
  falando com a API HTTP v1 do FCM sem SDK do Google (asserção RS256 sobre o
  `rsa`, retry e renovação de token do `google-auth`). Exceção
  `PushEndpointNotPublicException` (`422 PUSH_ENDPOINT_NOT_PUBLIC`).
  Contrato contra o `pywebpush` e o `firebase-admin` 7.5 num servidor HTTP em
  processo: corpo cifrado, JWT, headers, poda, rotas, linhas do banco e cada
  requisição ao Google byte a byte (`tests/webpush_contract.rs`,
  `tests/push_contract.rs`). Páginas novas "Web Push no navegador" e "Push
  unificado (navegador e celular)".
- O envelope de `RequestValidationError` renderiza `ctx.error` de
  `value_error` e `assertion_error` como `{}`, como o `jsonable_encoder` do
  FastAPI faz com a exceção.

- `privacy` (D46): exportação e exclusão do titular (LGPD art. 18, GDPR
  art. 15/17). Com `db`: `SubjectGraph` (`tables`, `violations`,
  `is_secret`, `exported_columns`, `condition`, `export`, `count`,
  `erase`), `SubjectGraphOptions`, `SubjectValues`, `SubjectExport`,
  `SubjectCounts`, `SubjectGraphError`, `DEFAULT_SECRET_MARKERS` e o esquema
  como `TableMetadata` (`of::<E>()`, `with_foreign_key`, `with_secret`),
  `ColumnMetadata`, `ForeignKeyMetadata` e `OnDeleteAction`. Com `storage`:
  `SubjectObjectStorage` (`key`, `subject_prefix`, `put`, `presign`,
  `presign_put`, `presign_post`, `stat`, `read`, `names`, `delete`,
  `delete_all`) e suas opções, o trait `SubjectStorageClient` (implementado
  para `LocalObjectStorageClient` e `AsyncMinioClient`),
  `SubjectErasureError` e a variante `StorageError::SubjectErasure`.
  Contrato contra o SDK Python no SQLite: 13 cenários de `export`/`count`/
  `erase` com as linhas que o banco manteve, `violations` de esquemas
  quebrados e 30 passos do storage sobre o disco local
  (`tests/privacy_contract.rs`, `tests/privacy_storage_contract.rs`).
  Página nova "Privacidade: exportar e apagar o titular".

- `tasks` (features `tasks` e `tasks-redis`, D44): a fila de tarefas do
  `tempest_fastapi_sdk.tasks`, compatível com o TaskIQ 0.12.6 byte a byte.
  `TaskQueue` (`memory`, `rabbitmq`, `redis`, `from_settings`, `task`,
  `cron`, `interval`, `enqueue_by_name`, `message_by_name`, `kick`,
  `process`, `run_worker`, `enable_retries`, `dead_letter`,
  `enable_heartbeat`, `scheduled_tasks`, `send_scheduled`, `run_scheduler`,
  `scheduler_lock`, `run_scheduler_with_lease`), `Task`, `TaskOptions`,
  `TaskCall`, `TaskHandle` (`wait_result`), `TaskiqMessage`, labels
  (`LabelValue`, `LabelType`, `prepare_label`, `parse_label`),
  `TaskiqResult`, `ExceptionRepr`, `TaskError`, `ResultBackend`
  (`MemoryResultBackend`, `RedisResultBackend`), `RetryPolicy`,
  `DeadLetter`/`DeadLetterSink`, `is_terminal_failure`, o cron
  (`CronEnum`, `CronOffsetEnum`, `WeekdayEnum`, os construtores
  `every_minute`…`monthly`, `normalize_cron_offset`, `is_now`,
  `is_cron_task_now`, `next_runs`; porte do `pycron` 3.2.0),
  `ScheduleEntry`, `ScheduledTask`, `ScheduleTracker`, `SchedulerLock` e
  `RedisSchedulerLock` (os comandos do lock do `redis-py`),
  `run_cancellable`, `PhasePlan`/`Phase`/`ProgressTracker`/`ProgressSink`
  e os arquivos de heartbeat (`write_heartbeat`, `read_heartbeat`,
  `is_heartbeat_fresh`, `HeartbeatWriter`, `HeartbeatLoop`). Contrato
  contra o Python 0.385.0: 14 labels preparadas e 14 lidas, 24 mensagens
  (registradas e por nome), 11 corpos decodificados, 24 construtores de
  cron, 13 offsets, 391 casamentos do `pycron`, 4 expressões quebradas, 6
  decisões de cron com último disparo, 8 sequências de próximos disparos,
  200 ticks do `SchedulerLoop`, 9 resultados guardados, 14 casos de
  retentativa, progresso e heartbeat (`tests/tasks_contract.rs`); no
  RabbitMQ e no Redis descartáveis, a topologia, as 7 publicações com
  headers e propriedades, o worker com resultados no Redis, retentativa,
  dead-letter e a mensagem desconhecida que volta à fila, a retentativa
  enfileirada com `_retries`, o Redis Streams depois de conectar, publicar e
  trabalhar, os 14 passos do lease e os 6 casos de cancelamento
  (`tests/tasks_broker_contract.rs`). O `serde_json` do crate passou a ler
  número com arredondamento correto (`float_roundtrip`), como o
  `json.loads`: sem isso, um `float` de um `kwargs` vindo do Python chegava
  um ULP diferente. Página nova "Tarefas em segundo plano (TaskIQ)".
  Ficaram de fora o `JobStore` e os estágios, o modelo e o admin de
  dead-letter, o `TaskDef`, o `TaskMetrics`, os hooks `on_startup`/
  `on_shutdown`/`use` e as fachadas `AsyncTaskBrokerManager`/
  `AsyncTaskScheduler` (D44).

- Texto e avaliações (D49). `text` (sem feature): `normalize_text`,
  `strip_accents`, `tokenize` com `Token`, `levenshtein` (distância OSA com
  `limit`), `similarity`, `trigrams`, `max_edits`, `FuzzyIndex` com
  `FuzzyMatch`, `SearchOptions` e `CutoffError`, e `unidata_version`; a
  tabela Unicode é a do Python fixado (15.1), gravada pelo `make fixtures`
  em `src/text/unicode_tables.json`. `reviews` (feature `db`):
  `#[model(..., comment)]` e `#[model(..., rating)]` com os traits
  `BaseCommentModel` / `BaseRatingModel`, `rating_unique_index` e
  `RATING_UNIQUE_CONSTRAINT`, os cinco schemas, `ReviewService`
  (`add_comment`, `list_comments`, `rate`, `get_user_rating`, `aggregate`)
  com `AddCommentOptions` e `ListCommentsOptions`; com `api`,
  `make_reviews_router` com `ReviewsRouterOptions`, `ReviewServiceFactory`
  e `ReviewsCurrentUserId`. `unicode-normalization` deixou de ser opcional.
  Contrato contra o Python: `strip_accents` e `normalize_text` nos
  1.112.064 pontos de código, 315 pares de distância, `max_edits` e o
  `FuzzyIndex` (`tests/text_contract.rs`); 40 requisições ao router num app
  FastAPI sobre SQLite, status e corpo byte a byte, e as chamadas ao
  serviço (`tests/reviews_contract.rs`). Páginas novas "Texto: normalização
  e busca tolerante a erro" e "Avaliações: comentários e estrelas".
  `asyncapi` saiu do roadmap: o módulo Python gera código de cliente
  Python, não documento (D49).
- Páginas de auth no servidor (features `sessions` + `email` + `db`, D48):
  `auth::pages::make_auth_pages_router` com `AuthPagesOptions`,
  `SignupFormField` e as constantes `AUTH_PAGES_MFA_COOKIE`,
  `ACTIVATION_THROTTLE_*`, `SIGNUP_THROTTLE_*` e `UNPROCESSABLE_STATUS`:
  login, segundo fator, cadastro, ativação, reenvio e logout em HTML sobre o
  `UserAuthService` e o `SessionAuth`. Com `AUTH_BACKEND_LINKS` (e a feature
  `email`), o `make_auth_router` monta as páginas dos links do e-mail
  (ativação, reset com formulário, troca e verificação de e-mail);
  `AuthRouterOptions::template_dir`. `auth::form_csrf` (feature `api`):
  `FormCsrf`, `FormCsrfOptions`, `FormCsrfTokenFactory`, `is_local_path` e
  as constantes `FORM_CSRF_*` e `HOST_COOKIE_PREFIX`.
  `auth::locale::auth_page_message`. Os 31 templates de página do Python
  entram em `src/email/templates/`, copiados pelo `make fixtures`; o
  `EmailTemplates` ganhou o `dict.get` dos templates do Jinja2. HTML byte a
  byte contra o Python em três cenários, 94 requisições
  (`tests/auth_pages_contract.rs`). Página nova "Páginas de login no
  servidor".
- Introspecção (features `auth` + `api` + `http`, D48):
  `auth::introspection` com `IntrospectionAuth`, `IntrospectionOptions`,
  `UserinfoUrl`, os extractors `IntrospectionClaims` e `IntrospectionUser`
  e `INTROSPECTION_AUDIENCE_CLAIMS`. Contrato com 42 requisições sobre um
  provedor falso, cache e audiência incluídos
  (`tests/auth_introspection_contract.rs`).
- Firebase (feature nova `firebase`, D48): `auth::firebase` com
  `FirebaseAuth`, `FirebaseOptions`, `FirebaseIdentity` (também extractor,
  e `Option<FirebaseIdentity>`), `FirebaseUid`, `FirebaseUserResolver`,
  `FirebaseUser<U>`, `FirebaseUserLoader`, `FirebaseCredentialError`, as
  exceções `FirebaseTokenMissingError`, `FirebaseTokenInvalidError`,
  `FirebaseTokenExpiredError` e `FirebaseUnavailableError` e as constantes
  `FIREBASE_JWKS_URL`, `FIREBASE_ID_TOKEN_ISSUER_PREFIX`,
  `FIREBASE_MAX_CLOCK_SKEW_SECONDS`,
  `FIREBASE_MAX_SUBJECT_CHARS` e `FIREBASE_INTEGRATION`. ID token RS256
  verificado localmente, com o mesmo resultado do `firebase_admin` em 66
  requisições (`tests/auth_firebase_contract.rs`, JWKS servido em processo,
  sem rede). Página nova "Tokens de terceiros: introspecção e Firebase".

- Painel admin, núcleo (D51), feature `admin`: `AdminSite` com
  `AdminSiteOptions`, `AdminModel` com `AdminModelOptions` e
  `AdminCountStrategy`, `AdminTheme`, `AdminPermission` e
  `AdminAccessPolicy`, o trait `AdminAuthBackend` com o
  `UserModelAuthBackend`, `make_admin_router` com `AdminRouterOptions` e
  `AdminThrottle`, a sessão em cookie assinado (`AdminSession`,
  `SignedCookieSessionStore`, `admin_credential_digest`, `token_urlsafe`), o
  catálogo (`admin_text`, `admin_plural`, `admin_messages`), a exibição
  (`humanize_field`, `format_number`, `short_identity`, `cell_view`), os
  formulários (`build_form_fields`, `parse_submission`) e o trait
  `AdminEntity`, que dá a qualquer `#[model]` a leitura e a escrita do painel.
  Rotas: login com senha e TOTP, logout, dashboard, busca global, lista com
  busca, filtros, ordenação, paginação e ações em massa, detalhe, criação,
  edição com versão otimista e exclusão. Os templates Jinja, o CSS e o catálogo
  do Python são copiados pelo gravador e renderizados pelo `minijinja`. O
  `#[model]` ganhou `TempestModel::COLUMN_ORDER` (a ordem do mapper do
  Python). Contrato contra o painel Python com relógio, tokens e ids fixos:
  status, cabeçalhos, `Set-Cookie` e corpo byte a byte de 91 + 15 + 4 passos e
  as linhas finais das três tabelas (`tests/admin_contract.rs`). Página nova
  "Painel admin".
- Painel admin, export (D51): `GET /admin/m/<slug>/export.csv` e
  `.../export.json`, a rota dos botões "Export CSV/JSON" da lista, com a
  busca, os filtros e a ordem da página, as colunas de `list_display`, o
  `content-disposition` de anexo e o CSV do `csv` do Python com o começo de
  fórmula (`=`, `+`, `-`, `@`, tab, CR) neutralizado por `'`.
  `AdminRouterOptions::export_max_rows` e `ADMIN_EXPORT_MAX_ROWS` (5000).
  `.xlsx` responde `303` para a lista, como o Python sem o extra
  `[spreadsheet]`, até a feature `spreadsheet`. Contrato de 22 passos contra
  o Python (`tests/fixtures/admin_export.json`).

- `rooms` (feature `rooms`, D50): salas de jogo multijogador. `RoomPolicy`
  (com `check` e as mensagens do Python), `RoomRegistry` (`create`, `join`,
  `resume`, `leave`, `disconnect` com janela de reconexão, `set_state`,
  `relay_json`, `relay_bytes`, `identify`), `RoomSession` (o protocolo
  JSON + binário, `hello_message`, `ping_message`), o trait `RoomPeer` (a
  costura do transporte), `RoomIdentity` / `IdentityResolver`, `RoomError` /
  `RoomErrorKind`, e o servidor TCP: `serve_game_rooms_tcp`,
  `TcpRoomServer`, `TcpRoomPeer`, `encode_frame`, `read_frame`,
  `FRAME_JSON`, `FRAME_BINARY`, `FRAME_HEADER_SIZE`,
  `DEFAULT_MAX_FRAME_BYTES`. Contrato contra 10 cenários gravados do Python
  sobre TCP real, frame a frame (`tests/rooms_contract.rs`). Página nova
  "Salas de jogo online".
- `share` (feature `share`, D50): prévia de links. `SharePreviewSchema`,
  `ShareCardSchema`, `ShareCardLineSchema`, `ShareFrameSchema`,
  `ShareFrameLayoutEnum`, `require_absolute_http_url` (o `urlsplit` do
  Python), `collapse_whitespace`, `render_share_page`, `card_etag`, o trait
  `ShareCardRenderer`, `OG_IMAGE_WIDTH`/`OG_IMAGE_HEIGHT` e
  `make_share_router` (página Open Graph, `HEAD`, `og.png` com `ETag` e
  `304`). Página, cabeçalho e ETag iguais ao Python byte a byte
  (`tests/share_contract.rs`). Página nova "Prévia de links (share)".
- `#[derive(Schema)]`: `#[schema(validate = path)]` e
  `#[schema(before = path)]`, o `field_validator` do Pydantic.
- `cli` (feature `cli`, D45): o binário `tempest` (`cargo install
  tempest-rust-sdk --features cli`) e o builder `Tempest` com que o serviço
  monta o próprio `src/bin/tempest.rs` (`settings::<S>()`, `users::<U>()`,
  `command`, `secret_source`, `run`, `run_with`), `CliIo`, `SecretSource` /
  `OsSecretSource`, `UserCommandOptions`, `LoadedSettings`,
  `SettingsLoader`, `ProjectCommandHandler`, `CheckOutcome`,
  `read_dotenv_key`, `scaffold_files` / `ScaffoldOptions` / `ScaffoldFile` / `BASE_FEATURES`,
  `generate_compose`, `env_block_for`, `parse_extras` e as constantes de
  imagem e mensagem. Comandos: `new` e `generate` (serviço axum em camadas
  com compose, Dockerfile, `sync-schema` e teste de fumaça), `secrets`
  (`generate`, `init`, `rotate`, `vapid`), `check-config`, `doctor` e `user`
  (`create`, `list`, `show`, `activate`, `deactivate`, `delete`,
  `sessions`, `promote`, `revoke`). Contrato contra o `tempest` Python
  (`tests/cli_contract.rs`: saída, código e arquivos de 25 casos de
  `secrets`, 10 de `check-config`, 9 de `doctor` com Redis e RabbitMQ
  descartáveis, 16 renders do compose e 27 passos de `user`); o scaffold é
  fixado por snapshot e compilado de verdade (`tests/cli_scaffold.rs`).
  Página nova "CLI tempest".
- `sse` (feature `sse`): `ServerSentEvent` e `SseData` com os bytes do
  `json.dumps`/`splitlines` do Python, `EventStream` (heartbeat, fila
  limitada com `OverflowPolicy`, `close`), `sse_response` com os headers
  `Cache-Control`/`X-Accel-Buffering`, `SseBroker` (canais, `broadcast`,
  `run` sobre o trait `SsePubSub`, `MemoryPubSub` em processo e, com
  `cache`, o `AsyncRedisManager` como barramento) e, com `auth`,
  `make_sse_router` (ticket JWT `typ="stream"` com o canal na claim `ch`).
  Contrato contra 32 frames, 3 injeções, 11 cenários de stream, 4 respostas
  do Starlette, envelopes e 21 mensagens de pub/sub e 34 requisições do
  router gravados do Python; no Redis descartável, os envelopes no fio e
  dois brokers no mesmo Redis.
- `websockets` (feature `websocket`, o nome do extra do Python): `WsEnvelope`,
  `heartbeat` (`4408` por silêncio, `1009` por frame grande), `LiveSocket`,
  `WebSocketHub` (`4429` ao passar de `max_per_user`),
  `make_websocket_router` (bearer no subprotocolo ou no `?token=`, `4401`
  depois do accept, frame `hello`) e, com `auth`, `make_jwt_bearer_resolver`.
  Com `settings`, `From<&WebSocketSettings>` para as três opções.
  Contrato contra 18 sessões gravadas do Python com relógio controlado,
  repetidas num servidor axum real, e 60 casos do resolver.
- Páginas "Server-Sent Events" e "WebSockets". Dependências de teste novas:
  `tokio-tungstenite` e `futures-util`.

### Diferente do Python

- Export do admin (D11): coluna `Numeric` sai como número (`12.5`, `-7.25`),
  não como o texto do `Decimal` do Python (`12.50`, `'-7.25` no CSV,
  `"12.50"` no JSON); `export_max_rows` zero é `AdminRouterError`, onde o
  Python aceita e responde `500` a toda exportação.

- Painel admin (D51): identidade que não é UUID numa coluna UUID responde
  `404 record not found` (no Python, `500`); o backend é um trait e a
  política de acesso é síncrona; dashboard sem métricas, cartões e atividade.
- Avaliações (D49): `page_size` abaixo de 1 no `list_comments` devolve
  página vazia com `pages` `0` (no Python, `0` dá `500` por
  `ZeroDivisionError` e negativo devolve tudo no SQLite); sem
  `make_comment_model` / `make_rating_model` (a entidade é um tipo e a FK é
  `Relation`); sem `tags` e `docs_locale` no `make_reviews_router`.
- `privacy`: no SQLite, `DateTime(timezone=True)` sai com `+00:00` na
  exportação (o Python lê sem fuso e exporta sem offset); `value_matches` na
  tabela raiz é relatado por `violations()` e ignorado pelo `erase` (no
  Python, o `erase` apaga o outro titular cujo valor coincide); `root` só
  por nome; `presign*` síncronos e `put` só com bytes.
- `rooms` (D50): o endpoint WebSocket (`make_game_room_router`,
  `WebSocketRoomPeer`, `make_jwt_room_identity_resolver`) chega com o porte
  de `websockets`; um `data.type` não-texto numa sala com
  `allowed_message_types` é `message_not_allowed` (no Python derruba a
  conexão com `TypeError`); `NaN`/`Infinity` num frame é `bad_request` (o
  Python ecoa `NaN`); inteiro além de 64 bits é repassado como float; a
  janela de reconexão sai sempre como float; os erros são um `RoomError`
  com `RoomErrorKind`; `serve_game_rooms_tcp` devolve `TcpRoomServer`.
- `share` (D50): o desenho do Pillow (`ShareCardRenderer` concreto,
  `ShareFrameRenderer`, `render_qr`, `LAYOUTS`) não foi portado, só o
  trait; id com `%2F` é servido (no Python, `404`) e `%FF` é `400`; prévia
  montada sem validar com URL ruim é recusada (fallback na construção,
  resolvedor com `500`); sem `tags`/`dependencies`/`include_in_schema`.
- Push (D47): chave VAPID inválida e `exp` não inteiro falham na construção
  do `WebPushDispatcher` (no Python, no primeiro envio); endpoint com IPv6
  literal é assinado e enviado (no Python, `WebPushConfigurationError` que
  derruba o `send_many` inteiro); chave do navegador inutilizável é um
  `WebPushErrorKind::Delivery` daquela inscrição (no Python, `ValueError` /
  `binascii.Error` sem tipo que abortam o fan-out); a assinatura ECDSA é
  determinística; `page_size` é `NonZeroU64`; os routers recebem a conexão
  e o dispatcher (ou os transportes) em vez de `service_factory` e não
  entram no OpenAPI. FCM: falha do endpoint de token é `PushError`
  `"...: RefreshError"` daquele aparelho (no Python, `RefreshError` escapa e
  aborta o `notify_user` de todos os aparelhos); `X-FIREBASE-CLIENT` e
  `x-goog-api-client` nomeiam o `tempest-rust-sdk`; sem credencial padrão do
  ambiente (ADC) no `from_settings`; transporte desligado devolve
  `PushErrorKind::Disabled` em vez de levantar; `2xx` sem `name` é entregue
  (no Python, `KeyError`); conexão recusada não tem a nova tentativa do
  `urllib3`.
- Passkeys: as opções de registro oferecem só ES256, EdDSA e RS256 (no
  Python, também ES384, ES512, PS256 e ML-DSA) e uma chave de outro
  algoritmo é recusada no registro (o `fido2` a grava e falha no login);
  RSA de 1024 a 16384 bits; campo binário que não é texto base64url é
  recusado (o `fido2` converte número e lista em bytes); o nome exibido vem
  de qualquer coluna `name` (no Python, só com `NameMixin`); o
  `make_auth_router` recebe `WebAuthnServiceOptions` em vez de um
  `WebAuthnService` pronto.
- Páginas de auth (D48): os campos extras do cadastro vêm de
  `AuthPagesOptions::signup_fields` (o Rust não introspecta o schema); um
  formulário `multipart/form-data` chega sem campos; `render_auth_page` é o
  `EmailTemplates::render`. Não existe página de passkey (nem no Python).
- Introspecção: uma *claim* de app em texto vale como um nome só (o `in`
  do Python testa substring: `"superadmin"` concede `"admin"`); um `200` sem
  objeto JSON responde sempre `500`.
- Firebase: as chaves vêm do JWKS do Google, não dos certificados X.509;
  sem `check_revoked`, emulador nem registro de apps; sem projeto ou com
  `clock_skew_seconds` acima de 60 o construtor falha (no Python, toda
  requisição responde `401`).
- Fila (D42): `app_id` é `tempest-rust-sdk-<versão>` (no Python,
  `faststream-0.7.5`); com o orçamento de retentativa esgotado o *sink* roda
  uma vez e a mensagem vai para `<canal>.dead` (no Python ela gira para
  sempre e o *sink* roda a cada volta); o corpo no `DeadLetter` é texto ou
  lista de bytes; sem `AckPolicy::MANUAL`; `register` sem assinatura e
  `declare_retry_topology` antes do `connect` têm mensagem/erro próprios;
  o `schema` do `Publisher` é o parâmetro de tipo; `health_check` sem
  timeout; sem `amqps://`, `publisher()`, `lifespan`, `broker_dependency`,
  `AsyncQueueManager` e `enable_metrics`.
- Login social: a tabela de identidades é a fixa `user_oauth_account_model`,
  ligada por `oauth_accounts: true` (no Python, `oauth_account_model=`);
  falta de configuração é `panic!` no `make_auth_router` e `Err` no
  `OidcProvider::new` (no Python, `RuntimeError` e `ValueError`); claim de
  texto que não é string vira o `str()` do Python (no Python segue cru e o
  e-mail numérico dá `500`); o `token_verifier` offline (JWKS/RSA) do
  `OIDCProvider` não foi portado.
- Senha e e-mail: o MFA de `/password-change` e `/email-recovery/request`
  entra pelo trait `SecondFactor` (no Python, `is_mfa_enrolled`,
  `recovery_code_model` e `mfa_throttle`); sem ele, nenhuma conta tem MFA, e
  o `ValidationException` "recovery_code_model is required" não existe.
- `@cached` vira `cached(...)` + `Cached::call(nome, &args, || futuro)`; os
  argumentos da chave são JSON. Tipo rico (UUID, data, `Decimal`) entra como
  texto: a chave é a da chamada Python com `str(valor)`.
- `AsyncRedisManager::disconnect` é síncrono; `rediss://` ainda
  não é aceito (D28); duas tentativas de reconexão (~3,5 s até falhar) em vez
  das do `redis-py` (~5 s).
- O `Debug` do manager e do `RedisClient` não mostra a URL; o `repr` do
  `client_proxy` do Python mostra a senha.
- `flags`: `make_flag_dependency` é `Layer` e roda antes do corpo ser lido,
  então JSON malformado numa rota com a flag desligada responde `404` (no
  Python, `422`, que revela a rota); `all()` devolve `BTreeMap` (ordem
  alfabética); variável de ambiente com nome que não é UTF-8 fica fora do
  `all()`.
- `GET /auth/me` com token válido cujo `sub` não é UUID responde `401`; o
  router do Python responde `500` (`UUID(sub)` sem tratamento).
- `EmailStr` aceita endereço não ASCII como veio, sem NFC nem IDNA; `signup(fields)` com `null` deixa a coluna no default do banco;
  o MFA entra por `mfa_challenge`, não por override de `issue_token_pair`.
- MFA: `provisioning_qr` é sempre `null` (sem `segno`); `POST
  /auth/mfa/disable` gasta o orçamento do `mfa_throttle` (no Python checa
  o código fora dele, sem limite); o código de recuperação é gasto num
  `UPDATE ... WHERE used_at IS NULL` (no Python, leitura e depois escrita:
  dois pedidos com o mesmo código passam); `recovery_code_model=` vira
  `recovery_codes: bool` sobre a tabela fixa.
- `RedisSessionStore`: o TTL do índice do usuário só cresce. No Python, sem
  `SESSION_SLIDING`, renovar uma sessão antiga encolhe o índice para os
  segundos que ela tem, e o `revoke_all` deixa de ver sessões vivas.
- `SessionLoginSchema`: das regras do `email-validator`, só as quatro
  primeiras; o resto passa e o login responde `401`.
- `SessionAuth` tem construtores separados em vez do "exatamente um de
  `user_model=` e `authenticator=`"; o usuário vem por `SessionUserLoader`; o
  store precisa de `touch`; `SessionAuthFactory` não foi portado.
- Storage local: `put_object` recebe bytes (stream vai por `write_stream`);
  `offset`/`min_bytes` são `u64`; `expires` com mais de 4300 dígitos responde
  `403` (no Python, 500); o tipo pela extensão não lê o `/etc/mime.types` da
  máquina; `204`/`304`/`416` levam `content-length: 0`; o arquivo do `POST`
  fica em memória até `max_bytes + 1`.
- tus: `current_user_id` devolve `Option<String>` (no Python, `str()` do
  resultado e `TypeError` fora de `str`/`int`/`UUID`); relógio em
  `TusRouterOptions::clock`; sem `tags`/`include_in_schema`; `S3TusStore`
  recebe `Arc<dyn TusObjectClient>`; id com `\n` final é recusado (o `$` do
  Python aceita); o nome do arquivo mantém sinais vocálicos índicos que o
  `str.isalnum` do Python apaga; `204` leva `content-length: 0`.
- S3/MinIO: sem `GET ?location` (região `us-east-1` quando não há
  `region`); as tentativas ignoram `Retry-After` e, esgotadas, devolvem o
  `S3Error` da última resposta (no Python, `MaxRetryError`); cópia acima de
  5 GiB na mesma credencial é `StorageError::Invalid` (sem
  `compose_object`); `remove_object_version` e `put_object_stream` são
  métodos próprios; partes do *multipart* em sequência (mesmo `ETag`);
  `BucketRoutedMinioClient` é alias; `presigned_get_urls` é síncrono;
  `InvalidResponseError` vira `StorageError::Io`; `S3Error` traz o
  `status` HTTP.
- `build_pagination_link_header` não codifica duas vezes o query da URL base
  (`q=a%20b` virava `q=a%2520b` no Python).
- `to_dict` não tem `exclude_unset`: campo com default entra. Campo de filtro
  opcional é `Option`.
- Valor de filtro que não cabe no tipo da coluna responde
  `422 INVALID_FILTER_VALUE` em vez de ir para o banco
  (tempest-fastapi-sdk#944).
- `ilike`, `contains` e afins passam o padrão para minúsculas com Unicode
  (a busca `"CAFÉ"` acha `"café"` também no SQLite). A coluna segue no
  `lower()` ASCII do SQLite (tempest-fastapi-sdk#945).
- Cursor inválido em `cursor_paginate` responde `422 VALIDATION_ERROR`; no
  Python é 500 (tempest-fastapi-sdk#946).
- `input` de erro de string mostra o valor já sem espaço nas bordas.
- JSON malformado no corpo: `ctx.error` vem do `serde_json`, não do `json`
  do Python. Posição e tipo iguais.
- Inteiro de schema tem o limite do tipo Rust (`int_parsing_size`), e
  `Option<T>` sem default é opcional.
- Rota `GET` responde `HEAD` (axum); o `405` traz `Allow: GET,HEAD`. No
  Python, `HEAD` é 405.
- No OpenAPI, os exemplos de erro de um status saem em ordem alfabética do
  código (o `utoipa` usa `BTreeMap`), o `field` do `ErrorResponseSchema` não
  tem `title`, e o `Raises` não recebe catálogo (use `error_responses`).
- `seq` troca só `{n}`; o do Python passa pelo `str.format`.
- `PasswordUtils::hash` acima de 72 bytes responde `422 PASSWORD_TOO_LONG`;
  no Python é `ValueError` (tempest-fastapi-sdk#967).
- `JwtUtils::encode` com TTL zero gera token já expirado; no Python cai no TTL
  padrão (tempest-fastapi-sdk#968). Só algoritmos HMAC.
- `replacement` da redação é literal; no Python passa pelo `re.sub` como
  modelo (`\o` levanta erro, `\n` vira quebra de linha em parte do texto;
  tempest-fastapi-sdk#963).
- `Timed` substitui `@timed` e `instrument_layer` (sem decorator de classe
  em Rust); o span do OpenTelemetry vem com a feature `otel`.
- OpenTelemetry: `setup_tracing` recebe e devolve o `Router` (processor
  extra por `configure_provider`); sem os spans `http send` do ASGI; o span
  da requisição termina quando a resposta volta, não no fim do corpo; só o
  `traceparent` W3C é lido; o evento `exception` não tem stacktrace; o
  `ConsoleSpanExporter` ordena os atributos do resource por chave.
- `BodySizeLimitMiddleware`: corpo em streaming acima do limite não gera log
  de erro; no Python o `ClientDisconnect` sai como exceção não tratada
  (tempest-fastapi-sdk#973).
- `CorsLayer`: regex inválida falha no `CorsLayer::new` (no Python, quando o
  Starlette monta a pilha); handshake WebSocket passa sem header de CORS.
- `IdempotencyMiddleware` mantém headers repetidos (dois `Set-Cookie`, dois
  `Link`); o Python remonta a resposta a partir de um `dict` e só o último
  valor sobra, já na primeira resposta. Sem `RedisIdempotencyStore` por ora.
- `set_cookie` recusa caractere de controle em `path`/`domain`
  (`CookieError::InvalidHeaderValue`); o Python escreve o header quebrado.
- O nível `WARN` do `tracing` sai como `"WARNING"`; `TRACE` existe e
  `CRITICAL` só num `LogRecord` montado à mão.
- `AccessLogMiddleware`: `error` é `"panic"` num pânico; `logger_name` muda a
  chave `logger`, mas o target do `tracing` é sempre `tempest.access`.
- `CsrfMiddleware`: token não ASCII é comparado (403 ou passa); no Python a
  `compare_digest` levanta `TypeError` e responde 500. O `Set-Cookie` do
  `CsrfToken` só sai se o handler devolver o extractor.
- `HoneypotBanMiddleware`: path e query são comparados separados (no Python,
  `%3F` no path desloca o corte e `/a%3F/.env` escapa do ban); IP
  desconhecido não é banido; `İ` não casa com `i` nos padrões sem caixa.
- `settings`: o `Display` do erro de validação não traz o link de
  documentação do Pydantic; JSON
  com `NaN`/`Infinity` é recusado; `.env` que não é UTF-8 vira
  `SettingsError::Source` em vez de `UnicodeDecodeError`.
- `settings`: `set[str]` (`UPLOAD_ALLOWED_*`) sai do dump em ordem
  alfabética, não na ordem de hash do Python; `JwtSettings::jwt_options()`
  recusa `JWT_ALGORITHM` que não seja HMAC. Sem `redis_kwargs()`,
  `upload_kwargs()`, `kafka_kwargs()` nem `kafka_ssl_context()` até o
  cliente de cada um chegar.
- `AuthSettings`: template de link que o `urlsplit` não lê (`https://[::1`)
  entra na lista do guard como host inalcançável; no Python o `ValueError`
  aborta o guard com só essa mensagem. Sem a checagem NFKC do `urlsplit` para
  netloc não ASCII. Sair de produção pela integração `email` depende de
  `"email"` em `disabled_integrations()`, não do atributo `EMAIL_ENABLED`.
- Rate limit por rota: os `RateLimit-*` saem também quando o handler devolve
  `Response` próprio; JSON malformado conta para o limite (o FastAPI responde
  `422` antes da dependência); função de chave é síncrona; o `store` não
  aceita fábrica por requisição; `window_seconds` `NaN` é recusado;
  `key_by_body_field` não aceita `NaN`/`Infinity` no corpo. Relógio injetável
  com `with_clock`. Sem `RedisRateLimitStore` nem `policy=` por enquanto.
- `authz`: sem `default_registry`, `@permission`, `PermissionMixin` nem
  `@requires` (D20); `make_flag_guard` / `make_value_guard` recebem uma função
  em vez do nome do atributo; `make_jwt_user_dependency` sem
  `session_dependency`.
- `TokenAuth`: header não-ASCII responde `401` (no Python, `500`); `no-store`
  entra também quando o handler devolve um `Response` montado à mão.
- TOTP: código com dígito que não é ASCII (`"١٢٣٤٥٦"`) é `Ok(None)`; no
  Python o `hmac.compare_digest` levanta `TypeError` (500). O QR code
  (`segno`) ficou de fora: o crate `qrcode` não gera a mesma matriz.
- `verify_opaque_token` com hash não ASCII é `false`; no Python, `TypeError`.
- E-mail: nome de exibição com acento é enviado (no Python, `503` sem
  `SMTPUTF8`); endereço que o `lettre` não lê não chega ao servidor (`503` no
  `send`, `501 5.1.3` em `permanent` no `send_many`); o `503` loga em
  `ERROR`, não `WARNING`; o tipo do anexo vem só da tabela embutida, sem
  `/etc/mime.types`; `batch_size`/`max_concurrency` são `NonZeroUsize`; anexo
  é sempre bytes (`EmailAttachment::from_path` lê o arquivo).
- SSE: quebra de linha em `event`, `id` ou comentário não injeta campo (no
  Python, `event="a\ndata: x"` abre uma linha `data:`); `close` entra mesmo
  com a fila `Block` cheia (no Python, trava); header repetido em minúsculas
  não duplica o `Cache-Control`; `NaN` no envelope do pub/sub é recusado;
  `on_disconnect` é síncrono; `channel_for` é obrigatório; o barramento é
  o trait `SsePubSub` (o `AsyncRedisManager` com `cache`); as rotas não
  entram no OpenAPI.
- WebSockets: o prazo do heartbeat é medido no instante agendado da batida
  (no Python, o atraso do timer fecha uma batida antes); o handler recebe um
  `LiveSocket`; opções próprias (`WebSocketRouterOptions`,
  `WebSocketHubOptions`, `HeartbeatOptions`, com `From<&WebSocketSettings>`)
  no lugar do `settings=`; rota fora do OpenAPI.

- `alerts`: o `kind` de um `5xx` é `"panic"`, o `code` do `AppError` ou
  `"HTTPException"` (no Python, o nome da classe da exceção), então o
  *fingerprint* do mesmo defeito difere; sem `traceback`, `frames_of` e
  `redact_exception`; `on_server_error` recebe um `ServerError` em vez de
  `(request, exc)`. `make_sentry_before_send` trabalha sobre
  `serde_json::Value`, sem o crate `sentry`. Ainda não: `app_error_alert` e
  `admin_recipients`. O `EmailUtils` (feature `email`) implementa `AdminMailer`.
- `settings` das integrações: `LINKEDIN_API_VERSION` só aceita dígitos ASCII
  (o Python aceita `２０２５０５`, que não cabe no header); `MinioSettings` é um
  alias `#[deprecated]`, sem aviso no boot e sem os atributos `MINIO_*` de
  leitura; os `*_kwargs()` devolvem structs, e o `ValueError` dos de IA é
  `HostedGenAiError`.
- HTTP: `max_attempts` é `NonZeroU32`; timeout de conexão é repetido e
  conta no breaker; conexão derrubada conta no breaker; a chave do breaker
  é o host da URL montada (no Python, `base_url + url` quebra com
  `"health"`); `4xx` no `stream` não conta no breaker; `stream` é sempre
  UTF-8; o cliente aceita um guard de egress, que o Python não tem.
- Webhooks: só SHA-1/SHA-2; assinatura não ASCII responde `401` (no Python,
  `500`); o sender tem guard de egress ligado, descarta header extra com
  nome de header próprio em outra caixa (no Python vai junto, antes do
  verdadeiro) e falha antes de tentar com header extra inválido. O
  `RSAWebhookSignatureVerifier` e a caixa de entrada não foram portados.

- Auditoria, outbox e event sourcing: coluna JSON guarda o texto compacto
  UTF-8 do `serde_json` (no Python, o do `json.dumps`; o valor é o mesmo);
  o diff do `update` segue a ordem do snapshot anterior (no Python, a de um
  `set`, que muda por processo); `EVENT_TYPE` é obrigatório (no Python, cai
  no nome da classe); coluna desconhecida em `audit_redact` não compila (no
  Python, `ValueError`); `batch_size` e `snapshot_every` são `NonZeroU64`;
  a tabela de auditoria é parâmetro de tipo (sem o `RuntimeError` de
  repositório sem `audit_model`); registrar dois tipos no mesmo nome cita o
  caminho do tipo Rust.

- Operação: o `/logs` pula o registro sem `logger` ou com `level` que não é
  texto, lê timestamp sem fuso como UTC e pula linha que não é UTF-8 (no
  Python, os quatro casos dão `500`); `make_logs_router` recebe
  `RouteDependency` em vez de `Depends`, e nenhum dos dois routers entra no
  OpenAPI; o `/metrics` atrás do `TokenAuth` mantém o `Cache-Control:
  no-store` (no Python, ele se perde); `BusinessMetrics` recusa nome já usado
  por outro tipo com `MetricError` (no Python, devolve a métrica errada);
  `DuplicateTimeseries` lista os nomes em ordem alfabética; o check é
  registrado por `register_check(fn, &[tags])` em vez do decorator. O
  `TokenAuth` não põe `no-store` num `422` de query.
- CLI: `secrets init` lê `export Y=2` como `Y` definido (no Python, `Y`
  ganha uma linha duplicada); o binário do serviço registra settings,
  entidade de usuário e comandos no builder `Tempest`, sem `--settings`,
  `--model` e `--import`; o `doctor` não tem a linha `python` e o `sdk` é
  `tempest-rust-sdk`; erro de uso sai pelo `clap`; sem tabela de refresh
  token, `deactivate` avisa no stderr; o healthcheck do compose usa `curl`;
  `tempest new` gera um projeto Cargo (D11, D45).

- Tarefas: `cron_offset` só aceita `±HH:MM` (a chave IANA, que o Python
  resolve com `tzdata`, é recusada com a mensagem dele); `*/0` e passo zero
  viram `CronValueError` e a expressão é pulada (no Python o
  `ZeroDivisionError` derruba o loop do agendador inteiro); o `TimeoutError`
  guardado não traz o `exc_context` do anyio; o nome da tarefa é
  obrigatório e repetir é erro (no Python, `module:function` e sobrescreve);
  `args`/`kwargs` chegam como JSON, sem a conversão pela assinatura; sem o
  serializador `pickle`; o `XAUTOCLAIM` roda sem o lock
  `autoclaim:<grupo>:<stream>`; o token do lease é `uuid4` (no Python,
  `uuid1`).

### Corrigido

- `ValidJson` e os routers: o `loc` de `json_invalid` num literal mal
  escrito (`not json`, `trux`) é onde o valor começa (`0`), como no Python;
  antes era o caractere que quebrou o literal (`1`).
- Hora (`TIME`) em JSON sai como o `str()` do Python: seis casas de fração
  sempre que há fração. O formato do `chrono` escrevia `06:00:01.250` onde
  o Python escreve `06:00:01.250000`. Vale para o cursor e o snapshot de
  auditoria, que usam o mesmo conversor.
- `email_contract`: o cenário `bulk` também ordena transcrições e mensagens nos
  dois lados; as conexões concorrentes do envio em lote chegavam em ordem
  variável e o teste falhava de vez em quando.
- Testes e fixtures com Redis: o `TTL` deixou de cair entre a escrita e o
  *dump* numa máquina carregada (o `make fixtures` gravava 57 em vez de 60 e
  o `redis_stores_contract` lia 2 contra 5). O `scripts/with_redis.sh` congela
  o relógio de parede do servidor em 2026-01-01T00:00:00Z com o
  `libfaketime`, e os dois *dumps* recusam um Redis cujo `TIME` corre (emenda
  à D27). As fixtures não mudaram.
- `cargo check` com `api` sem `storage` não emite mais `unfulfilled lint
  expectation` em `DeliberateStatus`, e `auth` sem `mfa` não emite mais
  `unused import` em `auth::service::mfa` nem `dead_code` em `mfa_throttle`:
  nenhuma combinação do alvo `features` do `Makefile` emite aviso.
- `queue`: `amqp://host/` conecta no vhost padrão `/`, como o `aiormq`; o
  `lapin` pedia o vhost `""` e o broker recusava a conexão
  (`NOT_ALLOWED - vhost  not found`).

### Adicionado (continuação)

- Site MkDocs bilíngue (PT-BR + EN-US) com a página de exceções. Todo bloco
  Rust da doc compila e roda como doctest.
