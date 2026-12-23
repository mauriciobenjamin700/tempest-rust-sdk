"""Generate the parity table in ``docs/internal/parity-map.md``.

Reads every module of a ``tempest_fastapi_sdk`` checkout, measures its size
and public surface, and prints the Markdown table plus the weight per phase.
The planning columns (phase, feature, crates, note) come from ``MAPPING``:
change the plan there and regenerate, never edit the table by hand.

Usage:
    python3 scripts/parity_table.py ../tempest-fastapi-sdk/tempest_fastapi_sdk
"""

import ast
import pathlib
import sys

PHASE_ORDER: list[str] = [
    "0.1", "0.2", "0.3", "0.4", "0.5", "0.6", "0.7", "0.8", "0.9", "0.10",
    "removido",
]

MAPPING: dict[str, tuple[str, str, str, str]] = {
    "core": ("0.1", "(base)", "tracing, tracing-subscriber (JSON)", "logging, request_id, redaction, layer timings, `alerting`, `sentry` (`before_send` sem depender do crate `sentry`, D23), trace_id/span_id e span do `Timed` (feature `otel`). `typed`/`strict_types`/`require_annotations` ficam fora: o compilador já faz"),
    "exceptions": ("0.1", "(base)", "thiserror, axum", "base + HTTP genéricas + MessageCatalog/i18n na 0.1; as de domínio chegam com o módulo dono"),
    "schemas": ("0.1", "(base)", "serde, chrono, uuid, utoipa", "BaseSchema, 4 paginações, busca, mixins de resposta, Link header, cursor"),
    "settings": ("0.1", "settings", "serde, fancy-regex (parser `.env` próprio, D5; D14)", "BaseAppSettings, Environment/Server/Database/CORS/Log e os de infraestrutura (Redis, RabbitMQ, JWT, Upload, Token, Kafka, TaskIQ, Session, WebSocket) na 0.1, Auth/OAuth e a configuração das integrações (push, storage, genai, pagamentos, hostbridge, scraping); o cliente de cada integração chega com ela"),
    "db": ("0.1", "sqlite / postgres", "sea-orm, sea-orm-migration", "DatabaseManager, mixins, BaseRepository (CRUD, filtros, paginate, transaction/savepoint, soft delete) na 0.1; audit e outbox entregues (D39); escrita em lote, `F` e signals entregues (D61); webhook inbox e integrity entregues (D62); resolve, exists_excluding, changes_since e full-text entregues (D63); TenantScopedRepository entregue (D64); explain e slow_query entregues (D65); DatabaseBackup entregue (D66); EnumSync entregue (D67)"),
    "services": ("0.1", "(base)", "—", "BaseService"),
    "controllers": ("0.1", "(base)", "—", "BaseController"),
    "api": ("0.1", "(base) / http / prometheus / otel / oidc", "axum, tower, http-body, utoipa, opentelemetry, opentelemetry_sdk, opentelemetry-otlp", "app factory, run_server, TempestAPIRouter + raises/error_responses, handlers, RequestId, AccessLog, CORS, health, setup_tracing (`otel`) na 0.1; segurança HTTP na 0.2; Prometheus (`prometheus`, texto do `prometheus_client` escrito à mão) e router de logs entregues (D43); cotas (token bucket, plano) entregues (D68); clientes OAuth (Google, GitHub, OIDC) adiantados com o login social (D37), com o `token_verifier` offline (`OidcTokenVerifier`, feature `oidc`) entregue (D69)"),
    "testing": ("0.1", "tests", "sea-orm (sqlite memory)", "test database + ModelFactory na 0.1; `admin`, `schemas` (sobre o documento OpenAPI), `privacy` e os fakes de apify, e-mail, geo, Google Maps, LinkedIn, push, storage, RevenueCat e zap (D125), `genai` e `search` (D129); fakes de pagamento do contrato comum (D136, sem feature além de `testing`) e do Mercado Pago (D137)"),
    "utils": ("0.1", "(base)", "—", "porta sob demanda, junto com quem usa"),
    "auth": ("0.2", "auth / mfa / webauthn / firebase", "jsonwebtoken, argon2/bcrypt, totp-rs, p256, ed25519-dalek, rsa", "JWT, hash, signup/activation/reset, MFA, login social OAuth/OIDC (D37), passkeys WebAuthn (CBOR/COSE do `fido2` portados, D41), páginas HTML, `FormCsrf`, introspecção e Firebase (JWKS, D48; `check_revoked`, D70)"),
    "authz": ("0.2", "(base)", "—", "autorização por objeto"),
    "cache": ("0.3", "cache", "redis", "—"),
    "sessions": ("0.3", "sessions", "redis", "adiantado (D33): stores em memória e Redis (chave, valor e TTL do Python), `SessionAuth`, middleware, extractors e router; o usuário vem por `SessionUserLoader`"),
    "sse": ("0.3", "sse", "axum (frames próprios, D29)", "EventStream, SseBroker (memória ou AsyncRedisManager via trait SsePubSub), make_sse_router"),
    "websockets": ("0.3", "websocket", "axum ws, tokio-tungstenite (dev)", "heartbeat, hub, router, resolver JWT; opções com From<&WebSocketSettings> (D29)"),
    "flags": ("0.3", "(base) / cache / api", "redis", "adiantado (D32): backends em memória, ambiente, Redis e em camadas, `FeatureFlags`, guarda `make_flag_dependency` como `Layer`; sem rollout, como no Python"),
    "storage": ("0.3", "storage (+ alias storage-encryption) / minio", "aes-gcm, md-5, multer (via axum); S3: SigV4 próprio + quick-xml (D38)", "local + criptografia em repouso + `local_router` entregues (D34); S3/MinIO com presign SigV4 byte a byte e `bucket_router` entregues (D38); tus (`LocalTusStore`, `S3TusStore`, `make_tus_router`) entregue (D40)"),
    "queue": ("0.4", "queue / queue-kafka / queue-nats / queue-redis", "lapin (sem TLS, D42), futures-core", "RabbitMQ entregue: publish, topologia, retry com atraso, dead-letter, dedup (memória e Redis), trace e replay, contrato contra RabbitMQ descartável (D42); transportes Redis, Kafka e NATS e `QueueMetrics` fora (D42)"),
    "tasks": ("0.4", "tasks / tasks-redis", "lapin, redis (já no crate; sem crate de cron, D44)", "TaskQueue compatível com o TaskIQ byte a byte (memória, RabbitMQ sobre o `lapin`, Redis Streams), cron (porte do `pycron`, D44), agendador com lease do `redis-py`, retentativa, dead-letter, cancelamento, progresso e heartbeat entregues (D44); `JobStore`, estágios, `TaskDef`, `TaskMetrics`, hooks de ciclo de vida e as fachadas legadas fora (D44)"),
    "eventsourcing": ("0.4", "db (SQL) / kurrentdb", "sea-orm", "store SQL, agregados, projeções e snapshots entregues (D39); KurrentDB fora: cliente gRPC, contrato sem servidor impossível (D39)"),
    "checks": ("0.5", "(base)", "—", "entregue (D43): registry, os cinco checks embutidos e `run_system_checks` sobre o trait `CheckContext` (settings ou objeto JSON); o `tempest check-config` entregue com a CLI (D45)"),
    "cli": ("0.5", "cli", "clap, p256, rpassword", "entregue (D45): `new`/`generate` (serviço axum em camadas), `secrets`, `check-config`, `doctor` e `user` (prompt de senha sem eco pelo `rpassword`) no builder `Tempest`; `mercado-pago simulate-webhook` (D135) e `fake-api` (D137); fora: `db` (Alembic; o schema vem do `sync-schema`), `permissions` (D20), `lint`, `openapi`, `serve`, `routes`, `shell`"),
    "admin": ("0.6", "admin", "minijinja, hmac, sha1, axum, sqlparser", "núcleo entregue (D51): login com senha e TOTP, sessão em cookie assinado (`itsdangerous` byte a byte), dashboard, busca global, lista (busca, filtros, ordenação, paginação, ações em massa), export CSV/JSON, detalhe, criação, edição com versão otimista e exclusão, escopo de linha (D71) e chave estrangeira (select, autocomplete, filtro e validação no escopo do alvo, D72) e inlines (D74, formset editável D75) e muitos-para-muitos (D76) filtro de data (D77) `display_timezone` (D78) ações customizadas (D79), export XLSX (D81), `choices` (D83), `readonly_fields_for`/`validate_edit` (D84), duplicar registro (D85), `related_counts` (D86), `lenses` (D87), edição em massa (D88), `password_fields` (D89), impersonation (D90), o carimbo `created_by`/`updated_by` (D91) e o histórico `audit_model` com restauração (D92) a gravação de auditoria da edição em massa e do impersonation (D93) as ações com `schema=` (D94) e o `create_handler` (D95) e a importação CSV (D96) e XLSX (D97) e os campos de upload (D98) e as métricas (D99) e o console SQL (D100, `sqlparser` na feature `admin-sql`) e as páginas de tarefas e logs (D101) e o navegador de storage (D102, feature `storage`) e os mapas de localização (D104, feature `geo`) e o preset `manual_payout_admin` (D106) e as ações `mercado_pago_simulation` (D137), com os templates Jinja do Python no minijinja"),
    "privacy": ("0.7", "db / storage", "—", "adiantado (D46): `SubjectGraph` sobre `TableMetadata` lido da entidade (export, count, erase, violations) e `SubjectObjectStorage` sobre o trait `SubjectStorageClient`"),
    "push": ("0.7", "webpush / firebase", "rsa (RS256 do FCM), `HttpClient`", "adiantado (D47): `DeviceService`, `make_push_router`, `WebPushTransport` e `FcmTransport` (FCM HTTP v1 sem SDK do Google, token OAuth RS256 próprio); APNs direto fora, como no Python"),
    "webpush": ("0.7", "webpush", "p256, aes-gcm, hmac (VAPID e `aes128gcm` próprios, D47)", "reaberto e adiantado (D47): o `web-push` reprova na D9, VAPID ES256 e RFC 8291 escritos sobre RustCrypto; dispatcher com guard de egress, service, model e router"),
    "app_errors": ("0.7", "db / api", "—", "feito (D52): schemas em todo build, tabela por `#[model(app_error)]`, `AppErrorService` e `make_app_error_router`; sem `make_app_error_model` (a entidade é um tipo)"),
    "alerts": ("0.7", "(base)", "—", "feito (D23, D52): notifier, canal de e-mail sobre `AdminMailer`, `static_recipients`, `admin_recipients`, alerta de 5xx via `on_server_error` e `app_error_alert`"),
    "chat": ("0.8", "db / api (+ sse)", "—", "feito (D59, D60): tabelas por `#[model]`, schemas, `ChatService` e `make_chat_router` com o stream SSE por membro; sem `make_*_model` (a entidade é um tipo)"),
    "rooms": ("0.8", "rooms", "—", "adiantado (D50): `RoomRegistry`, `RoomSession` sobre o trait `RoomPeer` e o servidor TCP; o router WebSocket e `make_jwt_room_identity_resolver` chegam com `websockets`"),
    "reviews": ("0.8", "db / api", "—", "adiantado (D49): tabelas por `#[model(comment)]`/`#[model(rating)]`, `ReviewService` e `make_reviews_router`; sem `make_*_model` (a entidade é um tipo)"),
    "wallet": ("0.8", "db / api", "—", "feito (D54, D55): aritmética, `#[model(wallet_entry)]`/`wallet_balance`, `WalletLedger`, `WalletService::withdraw`, `claim_once`, `make_wallet_router` e o payout manual; ações do painel (D82) e o preset `manual_payout_admin` (D106)"),
    "share": ("0.8", "share", "—", "adiantado (D50): schemas, página Open Graph e router com `og.png`, `ETag` e `304` sobre o trait `ShareCardRenderer`; o desenho do Pillow (card, frame, QR) fica fora"),
    "text": ("0.8", "(base)", "unicode-normalization", "adiantado (D49): normalização com a tabela Unicode do Python, Levenshtein OSA e `FuzzyIndex`"),
    "artifacts": ("0.8", "db / minio", "sha2", "feito (D53): `#[model(artifact_version)]`, `ArtifactRegistry`, manifesto e digests; `make_activate_artifact_action` com a feature `admin` (D80)"),
    "spreadsheet": ("0.8", "spreadsheet (+ http)", "rust_xlsxwriter, zip, quick-xml", "feito (D56, D57, D58): `formats`, `styles`, `SheetWriter`, `reader` e o Google Sheets (`SheetExportClient`, `reqwest::Client` com `http`)"),
    "pdf": ("removido", "—", "—", "sem crate madura de HTML → PDF (D9)"),
    "asyncapi": ("removido", "—", "—", "codegen de cliente WebSocket Python sobre o `openapi`, sem par no escopo Rust (D49)"),
    "integrations": ("0.9", "feature do extra Python do provedor", "reqwest", "subscriptions/revenuecat entregue (D108, feature `http`); places entregue (D116, features `geo` + `http`): `google_places` e `gmaps_scraper`; storage/google_drive entregue (D119, feature `google-drive`); scraping/apify (D117) e social/linkedin (D118) entregues, feature `http`; payment: contrato canônico (D121, sempre compilado) e stripe (D122, feature `http`) entregues; messaging/zap e messaging/zap_ws entregues (D120 e D126; `zap` com `http`, `ZapStream` com `http` + `websocket`); payment/openpix entregue (D134, feature `openpix`); payment/mercado_pago entregue (D135, feature `mercado-pago`); payment/adapters/openpix (D136) e payment/adapters/mercado_pago entregues (D137; rota com `api`, saque com `db`, simulação com `testing`)"),
    "mcp": ("0.10", "fastmcp → mcp", "rmcp", "servidor (`McpServer`, `mount_mcp`, `McpAccess`, `mcp_principal`, `add_agent_tools`, `add_axum_routes`) e cliente (`McpToolset`, HTTP e subprocesso) entregues (D130, feature `mcp`); fora: resources, prompts e sessões"),
    "vision": ("removido", "—", "—", "`ort` sem versão estável (D9)"),
    "faces": ("removido", "—", "—", "`ort` sem versão estável (D9)"),
    "genai": ("0.10", "genai-hosted / genai-ollama", "reqwest", "contratos (mensagens, traits, saída estruturada, tokens, cache, `BatchScheduler`, spans; sempre compilados) e provedores hospedados (`AnthropicGenerator`, `OpenAiCompatGenerator`, feature `genai-hosted`) entregues (D123); `genai.rag` entregue (D124; `http` para a web, `db` para o pgvector), menos `chroma`, `pdf` e o reranker local; `ollama` entregue (D127, feature `genai-ollama`); uso (`AiUsageStore`, `db`) e métricas (`GenAiMetrics`, `prometheus`) entregues (D129); pipeline de chat e router de texto, embeddings e RAG entregues (D131; `api`+`sse` para as rotas), menos as rotas de imagem, áudio e inventário e o `make_voice_router`; fala por HTTP entregue (D132: `OpenAiCompatSpeech` com `genai-hosted`, `OllamaSpeech` com `genai-ollama`, rotas `/tts` e, com `storage`, `/transcribe`); inferência local removida (D9)"),
    "agents": ("0.10", "genai", "—", "laço, ferramentas tipadas, prontas e de busca em listas, saída estruturada, delegação, skills, memória, storage, router e ajudantes de teste entregues (D128; núcleo sem feature, `db` e `cache` para o que persiste, `api`+`sse` para o router, `geo` para a busca de municípios)"),
    "geo": ("0.10", "geo (+ http / cache / sse / db)", "geo", "núcleo offline (D103, D105), sem crate nova: haversine, geometria, polyline, municípios do IBGE, `uf_centroid`/`extract_cep`, o mapa do Brasil em SVG, a grade decimal (`GridCellSchema`) e a estimativa de viagem offline; `BRLocationMixin`, `BRLocationSchema` e `br_location_distribution` com o mapa do admin (D104); `GeoPointMixin` e a busca por raio (`GeoRepositoryMixin`, `PostGISRepositoryMixin`, `haversine_distance_sql`, D107); roteamento OSRM, geocodificação Nominatim, cache (memória e Redis) e `cep_to_coordinate`/`resolve_br_coordinate` (D109); pedido de viagem em português (`parse_trip_intent`, `trip_vocabulary`, D110); posição ao vivo (`LivePositionStore`, `make_live_position_router`, D111); rede viária e casamento de GPS (`RoadGraph`, `load_road_graph`, `match_to_roads`, D112); trânsito da frota (`TrafficAggregator`, `make_traffic_router`, `MatchQualityTracker`, D113); ruas inferidas (`OffRoadDensity`, `infer_road_candidates`, D114); pontos de interesse (`PlacesBackend`, `OverpassPlacesBackend`, D115)"),
    "ui": ("removido", "—", "—", "componentes Python → HTML, sem par em Rust (D9)"),
    "ssr": ("removido", "—", "—", "idem `ui` (D9)"),
    "openapi": ("removido", "—", "—", "codegen de cliente Python, sem par no escopo Rust (D9)"),
    "slides": ("removido", "—", "—", "sem crate madura de pptx (D9)"),
    "modelops": ("removido", "—", "—", "tooling Python de export/quantização (D9)"),
    "mypy": ("removido", "—", "—", "plugin do mypy, sem par: o compilador já tipa"),
    "hostbridge": ("removido", "—", "—", "sem caso de uso que justifique (D9)"),
}


def count_lines(module: pathlib.Path) -> int:
    """Count every line of every ``*.py`` file under a module.

    Args:
        module (pathlib.Path): The module directory.

    Returns:
        int: Total lines, docstrings and blank lines included.
    """
    return sum(len(path.read_text().splitlines()) for path in module.rglob("*.py"))


def count_exports(module: pathlib.Path) -> int:
    """Count the public re-exports of a module.

    The SDK re-exports with ``from x import Y as Y``, so every aliased import
    in ``__init__.py`` is one public name.

    Args:
        module (pathlib.Path): The module directory.

    Returns:
        int: Number of aliased imports, ``0`` when there is no ``__init__.py``.
    """
    init: pathlib.Path = module / "__init__.py"
    if not init.exists():
        return 0
    tree: ast.Module = ast.parse(init.read_text())
    return sum(
        1
        for node in tree.body
        if isinstance(node, ast.ImportFrom)
        for alias in node.names
        if alias.asname
    )


def main(root: pathlib.Path) -> None:
    """Print the parity table and the weight per phase.

    Args:
        root (pathlib.Path): The ``tempest_fastapi_sdk`` package directory.

    Raises:
        KeyError: When the SDK has a module that ``MAPPING`` does not plan.
    """
    rows: list[tuple[str, str, int, int, str, str, str]] = []
    for module in sorted(path for path in root.iterdir() if path.is_dir() and path.name != "__pycache__"):
        phase, feature, crates, note = MAPPING[module.name]
        rows.append((phase, module.name, count_lines(module), count_exports(module), feature, crates, note))
    rows.sort(key=lambda row: (PHASE_ORDER.index(row[0]), -row[2]))
    print("| Fase | Módulo Python | Linhas | Exports | Feature Rust | Crates | Nota |")
    print("| --- | --- | ---: | ---: | --- | --- | --- |")
    for phase, name, lines, exports, feature, crates, note in rows:
        print(f"| {phase} | `{name}` | {lines} | {exports} | {feature} | {crates} | {note} |")
    print()
    for phase in PHASE_ORDER:
        selected: list[tuple[str, str, int, int, str, str, str]] = [row for row in rows if row[0] == phase]
        print(f"- {phase}: {len(selected)} módulos, {sum(row[2] for row in selected)} linhas")


if __name__ == "__main__":
    main(pathlib.Path(sys.argv[1]))
