//! Building blocks for web APIs in Rust, on top of axum and `SeaORM`: input
//! validation, one error shape, repositories with pagination, login, cache,
//! queues, file upload and payments.
//!
//! New to Rust? The [guide](https://mauriciobenjamin700.github.io/tempest-rust-sdk/)
//! starts by installing it. The names and the HTTP contract are the ones of
//! [`tempest-fastapi-sdk`](https://pypi.org/project/tempest-fastapi-sdk/), the
//! Python SDK this crate ports.
//!
//! Every public item is re-exported at the crate root, as the Python
//! package does, and also lives in its module (`tempest_rust_sdk::exceptions`,
//! `tempest_rust_sdk::schemas`). The database layer is the exception: it
//! stays under `tempest_rust_sdk::db`, `tempest_rust_sdk::services` and
//! `tempest_rust_sdk::controllers`, behind the `sqlite` / `postgres`
//! features, the HTTP layer under `tempest_rust_sdk::api`, behind the
//! `api` feature, and the OpenAPI documentation under
//! `tempest_rust_sdk::openapi`, behind the `openapi` feature, and the
//! OpenTelemetry tracing in `tempest_rust_sdk::api` too, behind the `otel`
//! feature. The `core`
//! layer (logging, redaction, request id) is always compiled, like the
//! Python `core` package, and so are the attempt throttle
//! (`tempest_rust_sdk::throttle`), `tempest_rust_sdk::authz` (the
//! permission registry), like Python's `authz`,
//! `tempest_rust_sdk::alerts` (critical-failure e-mails) and the retry policy
//! (`tempest_rust_sdk::retry`). The settings layer lives under
//! `tempest_rust_sdk::settings`, behind the `settings` feature; the Redis
//! cache under `tempest_rust_sdk::cache`, behind the `cache` feature; the HTTP
//! client and the egress guard under `tempest_rust_sdk::http_client`, behind
//! the `http` feature; and webhook signatures under
//! `tempest_rust_sdk::webhooks`, with the verification extractor behind
//! `api` and the signed sender behind `http`. Feature flags
//! (`tempest_rust_sdk::flags`) are always compiled; their Redis backend needs
//! `cache` and their route guard `api`. Server-side sessions live under
//! `tempest_rust_sdk::sessions`, behind the `sessions` feature, and the
//! `RabbitMQ` message broker under `tempest_rust_sdk::queue`, behind the
//! `queue` feature. Browser Web Push lives under `tempest_rust_sdk::webpush`
//! and the unified push API (browser and phone) under
//! `tempest_rust_sdk::push`, both behind the `webpush` feature; the FCM
//! transport needs `firebase`. System checks (`tempest_rust_sdk::checks`) are always
//! compiled, like Python's `checks`; the Prometheus metrics live in
//! `tempest_rust_sdk::api`, behind the `prometheus` feature. Text matching
//! (`tempest_rust_sdk::text`) is always compiled, like Python's `text`;
//! comments and ratings live under `tempest_rust_sdk::reviews`, behind
//! `db` (their router behind `api` too); client app error reports live
//! under `tempest_rust_sdk::app_errors`, the schemas always compiled, the
//! service behind `db` and the router behind `api` too; the versioned
//! artifact registry lives under `tempest_rust_sdk::artifacts`, behind `db`
//! (its file digest always compiled); one-to-one and group chat lives
//! under `tempest_rust_sdk::chat`, its enums and schemas always compiled
//! `ChatService` behind `db` and `make_chat_router` behind `api` too; the wallet (balance, ledger, Pix
//! withdrawal) lives under `tempest_rust_sdk::wallet`, its arithmetic
//! always compiled, the ledger behind `db` and the router behind `api`
//! too. The canonical payment contract (Pix charge, refund, card, payout,
//! provider rollout, settlement check) lives under
//! `tempest_rust_sdk::integrations::payment`, always compiled, with Stripe
//! in its `stripe` module behind `http`, `OpenPix` in `openpix` and Mercado
//! Pago in `mercado_pago`, each behind the feature of its name with its
//! adapters in `adapters`,
//! and `PixKeyType` under `tempest_rust_sdk::pix`. `.xlsx` writing
//! (`SheetWriter`) lives under `tempest_rust_sdk::spreadsheet`, behind
//! `spreadsheet`; its number formats and theme always compile. Data-subject
//! export and erasure live under `tempest_rust_sdk::privacy`: the graph
//! behind `db`, the per-subject object storage behind `storage`. Multiplayer
//! game rooms live under `tempest_rust_sdk::rooms`, behind the `rooms`
//! feature, and link previews under `tempest_rust_sdk::share`, behind the
//! `share` feature. Geolocation (distance, polyline, the IBGE municipalities,
//! the map of Brazil, the decimal grid, travel estimates, the radius search,
//! OSRM routing, Nominatim geocoding, geocode cache, trip requests in
//! Portuguese, live position, map-matching, fleet traffic, the roads
//! inferred from it and nearby places) lives under `tempest_rust_sdk::geo`, behind
//! `geo` (with `db` for the radius search, `http` for OSRM/Nominatim/Overpass, `cache`
//! for Redis and `cache` + `sse` for live position), and the Brazilian states
//! under `tempest_rust_sdk::locations`, always compiled. `RevenueCat` in-app
//! subscriptions live under
//! `tempest_rust_sdk::integrations::subscriptions::revenuecat`, behind
//! `http` (with the extractor behind `api` and the inbox router behind
//! `api` + `db`), and Google Places and the Google Maps scraper under
//! `tempest_rust_sdk::integrations::places`, behind `geo` + `http`. Apify
//! actor runs and Instagram profiles live under
//! `tempest_rust_sdk::integrations::scraping::apify`, and `LinkedIn` posts under
//! `tempest_rust_sdk::integrations::social::linkedin`, both behind `http`. The zap-api `WhatsApp` gateway lives under
//! `tempest_rust_sdk::integrations::messaging::zap`, behind `http` (with the
//! webhook extractor and router behind `api`, the inbox behind `db` and its
//! router behind both), and its `WebSocket` under `zap_ws`, with the connection
//! behind `http` + `websocket`.
//! Text generation (the backend traits, messages, token accounting, JSON
//! read out of a reply, completion cache, batching) lives under
//! `tempest_rust_sdk::genai`, always compiled, with the Redis cache behind
//! `cache`, the spans behind `otel` and the hosted providers (Anthropic,
//! OpenAI, Gemini, DeepSeek) behind `genai-hosted`. The Ollama backend lives
//! under `tempest_rust_sdk::genai::ollama`, behind `genai-ollama`. Retrieval
//! (chunks, vector stores, BM25, name search) lives under
//! `tempest_rust_sdk::genai::rag`, with the web search behind `http` and
//! pgvector behind `db`. The agent loop over those backends (typed tools,
//! delegation, structured answers, skills, memory, ready tools) lives under
//! `tempest_rust_sdk::agents`, always compiled, with the tables behind `db`,
//! the Redis facts behind `cache`, the municipality search behind `geo` and
//! the router behind `api` + `sse`. The Model Context Protocol lives under
//! `tempest_rust_sdk::mcp`, behind the `mcp` feature: an endpoint that
//! serves those tools and chosen routes, and a client that brings the tools
//! of another server to an agent.

extern crate self as tempest_rust_sdk;

#[cfg(feature = "admin")]
pub mod admin;
pub mod agents;
pub mod alerts;
#[cfg(feature = "api")]
pub mod api;
pub mod app_errors;
pub mod artifacts;
#[cfg(feature = "auth")]
pub mod auth;
pub mod authz;
#[cfg(feature = "cache")]
pub mod cache;
pub mod chat;
pub mod checks;
#[cfg(feature = "cli")]
pub mod cli;
#[cfg(all(
    feature = "auth",
    feature = "api",
    feature = "db",
    feature = "settings"
))]
mod color;
#[cfg(feature = "db")]
pub mod controllers;
pub mod core;
#[cfg(feature = "db")]
pub mod db;
pub mod decimal;
#[cfg(feature = "email")]
pub mod email;
mod encoding;
#[cfg(feature = "db")]
pub mod eventsourcing;
pub mod exceptions;
pub mod flags;
pub mod genai;
#[cfg(feature = "geo")]
pub mod geo;
#[cfg(any(feature = "firebase", feature = "google-drive"))]
mod google_jwt;
#[cfg(feature = "http")]
pub mod http_client;
pub mod integrations;
#[cfg(any(feature = "email", feature = "admin"))]
mod jinja;
pub mod locations;
#[cfg(feature = "mcp")]
pub mod mcp;
#[cfg(any(
    feature = "email",
    feature = "http",
    feature = "storage",
    feature = "admin"
))]
mod mimetypes;
#[cfg(feature = "openapi")]
pub mod openapi;
pub mod pix;
#[cfg(any(feature = "db", feature = "storage"))]
pub mod privacy;
#[cfg(feature = "webpush")]
pub mod push;
mod python;
#[cfg(feature = "queue")]
pub mod queue;
pub mod retry;
#[cfg(feature = "db")]
pub mod reviews;
#[cfg(feature = "rooms")]
pub mod rooms;
pub mod schemas;
#[cfg(feature = "db")]
pub mod services;
#[cfg(feature = "sessions")]
pub mod sessions;
#[cfg(feature = "settings")]
pub mod settings;
#[cfg(feature = "share")]
pub mod share;
pub mod spreadsheet;
#[cfg(feature = "sse")]
pub mod sse;
#[cfg(feature = "storage")]
pub mod storage;
#[cfg(feature = "tasks")]
pub mod tasks;
#[cfg(feature = "testing")]
pub mod testing;
pub mod text;
pub mod throttle;
#[cfg(any(feature = "admin", feature = "google-drive"))]
mod upload_storage;
#[cfg(any(
    feature = "db",
    all(feature = "cli", any(feature = "cache", feature = "queue"))
))]
mod urls;
pub mod wallet;
#[cfg(any(feature = "api", feature = "http"))]
pub mod webhooks;
#[cfg(feature = "webpush")]
pub mod webpush;
#[cfg(feature = "websocket")]
pub mod websockets;

pub use crate::core::*;
pub use exceptions::*;
pub use schemas::*;
pub use throttle::*;

/// The version of this crate, as declared in `Cargo.toml`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[doc(hidden)]
pub mod __private {
    pub use axum;
    #[cfg(feature = "db")]
    pub use sea_orm;
    pub use serde_json;
}

/// The Rust examples of the documentation site, compiled and run as
/// doctests so a page never shows code that does not build.
#[cfg(doctest)]
mod docs_examples {
    #[cfg(all(
        feature = "testing",
        feature = "api",
        feature = "sse",
        feature = "sqlite"
    ))]
    #[doc = include_str!("../../../docs/agents.md")]
    struct AgentsPtBr;

    #[cfg(all(
        feature = "testing",
        feature = "api",
        feature = "sse",
        feature = "sqlite"
    ))]
    #[doc = include_str!("../../../docs/agents.en.md")]
    struct AgentsEnUs;

    #[cfg(feature = "mcp")]
    #[doc = include_str!("../../../docs/mcp.md")]
    struct McpPtBr;

    #[cfg(feature = "mcp")]
    #[doc = include_str!("../../../docs/mcp.en.md")]
    struct McpEnUs;

    #[cfg(all(feature = "admin", feature = "sqlite"))]
    #[doc = include_str!("../../../docs/admin.md")]
    struct AdminPtBr;

    #[cfg(all(feature = "admin", feature = "sqlite"))]
    #[doc = include_str!("../../../docs/admin.en.md")]
    struct AdminEnUs;

    #[doc = include_str!("../../../docs/exceptions.md")]
    struct ExceptionsPtBr;

    #[doc = include_str!("../../../docs/exceptions.en.md")]
    struct ExceptionsEnUs;

    #[doc = include_str!("../../../docs/schemas.md")]
    struct SchemasPtBr;

    #[doc = include_str!("../../../docs/schemas.en.md")]
    struct SchemasEnUs;

    #[cfg(feature = "sqlite")]
    #[doc = include_str!("../../../docs/db.md")]
    struct DbPtBr;

    #[cfg(feature = "sqlite")]
    #[doc = include_str!("../../../docs/db.en.md")]
    struct DbEnUs;

    #[cfg(feature = "sqlite")]
    #[doc = include_str!("../../../docs/events.md")]
    struct EventsPtBr;

    #[cfg(feature = "sqlite")]
    #[doc = include_str!("../../../docs/events.en.md")]
    struct EventsEnUs;

    #[cfg(feature = "sqlite")]
    #[doc = include_str!("../../../docs/services.md")]
    struct ServicesPtBr;

    #[cfg(feature = "sqlite")]
    #[doc = include_str!("../../../docs/services.en.md")]
    struct ServicesEnUs;

    #[cfg(feature = "api")]
    #[doc = include_str!("../../../docs/index.md")]
    struct IndexPtBr;

    #[cfg(feature = "api")]
    #[doc = include_str!("../../../docs/index.en.md")]
    struct IndexEnUs;

    #[cfg(feature = "api")]
    #[doc = include_str!("../../../docs/first-project.md")]
    struct FirstProjectPtBr;

    #[cfg(feature = "api")]
    #[doc = include_str!("../../../docs/first-project.en.md")]
    struct FirstProjectEnUs;

    #[cfg(all(feature = "api", feature = "testing"))]
    #[doc = include_str!("../../../docs/tutorial.md")]
    struct TutorialPtBr;

    #[cfg(all(feature = "api", feature = "testing"))]
    #[doc = include_str!("../../../docs/tutorial.en.md")]
    struct TutorialEnUs;

    #[doc = include_str!("../../../docs/core.md")]
    struct CorePtBr;

    #[doc = include_str!("../../../docs/core.en.md")]
    struct CoreEnUs;

    #[cfg(feature = "api")]
    #[doc = include_str!("../../../docs/api.md")]
    struct ApiPtBr;

    #[cfg(feature = "api")]
    #[doc = include_str!("../../../docs/api.en.md")]
    struct ApiEnUs;

    #[cfg(all(feature = "api", feature = "auth"))]
    #[doc = include_str!("../../../docs/rate-limit.md")]
    struct RateLimitPtBr;

    #[cfg(all(feature = "api", feature = "auth"))]
    #[doc = include_str!("../../../docs/rate-limit.en.md")]
    struct RateLimitEnUs;

    #[cfg(feature = "openapi")]
    #[doc = include_str!("../../../docs/openapi.md")]
    struct OpenapiPtBr;

    #[cfg(feature = "openapi")]
    #[doc = include_str!("../../../docs/openapi.en.md")]
    struct OpenapiEnUs;

    #[cfg(feature = "testing")]
    #[doc = include_str!("../../../docs/testing.md")]
    struct TestingPtBr;

    #[cfg(feature = "testing")]
    #[doc = include_str!("../../../docs/testing.en.md")]
    struct TestingEnUs;

    #[cfg(all(
        feature = "testing",
        feature = "admin",
        feature = "email",
        feature = "geo",
        feature = "http",
        feature = "openapi",
        feature = "storage"
    ))]
    #[doc = include_str!("../../../docs/testing-fakes.md")]
    struct TestingFakesPtBr;

    #[cfg(all(
        feature = "testing",
        feature = "admin",
        feature = "email",
        feature = "geo",
        feature = "http",
        feature = "openapi",
        feature = "storage"
    ))]
    #[doc = include_str!("../../../docs/testing-fakes.en.md")]
    struct TestingFakesEnUs;

    #[cfg(all(feature = "auth", feature = "api"))]
    #[doc = include_str!("../../../docs/auth.md")]
    struct AuthPtBr;

    #[cfg(all(feature = "auth", feature = "api"))]
    #[doc = include_str!("../../../docs/auth.en.md")]
    struct AuthEnUs;

    #[cfg(feature = "api")]
    #[doc = include_str!("../../../docs/idempotency.md")]
    struct IdempotencyPtBr;

    #[cfg(feature = "api")]
    #[doc = include_str!("../../../docs/idempotency.en.md")]
    struct IdempotencyEnUs;

    #[cfg(all(
        feature = "auth",
        feature = "api",
        feature = "sqlite",
        feature = "settings",
        feature = "email"
    ))]
    #[doc = include_str!("../../../docs/auth-flows.md")]
    struct AuthFlowsPtBr;

    #[cfg(all(
        feature = "auth",
        feature = "api",
        feature = "sqlite",
        feature = "settings",
        feature = "email"
    ))]
    #[doc = include_str!("../../../docs/auth-flows.en.md")]
    struct AuthFlowsEnUs;

    #[cfg(all(
        feature = "auth",
        feature = "api",
        feature = "sqlite",
        feature = "settings",
        feature = "email"
    ))]
    #[doc = include_str!("../../../docs/auth-account.md")]
    struct AuthAccountPtBr;

    #[cfg(all(
        feature = "auth",
        feature = "api",
        feature = "sqlite",
        feature = "settings",
        feature = "email"
    ))]
    #[doc = include_str!("../../../docs/auth-account.en.md")]
    struct AuthAccountEnUs;

    #[cfg(all(feature = "auth", feature = "api"))]
    #[doc = include_str!("../../../docs/authz.md")]
    struct AuthzPtBr;

    #[cfg(all(feature = "auth", feature = "api"))]
    #[doc = include_str!("../../../docs/authz.en.md")]
    struct AuthzEnUs;

    #[cfg(feature = "otel")]
    #[doc = include_str!("../../../docs/otel.md")]
    struct OtelPtBr;

    #[cfg(feature = "otel")]
    #[doc = include_str!("../../../docs/otel.en.md")]
    struct OtelEnUs;

    #[cfg(feature = "settings")]
    #[doc = include_str!("../../../docs/settings.md")]
    struct SettingsPtBr;

    #[cfg(feature = "settings")]
    #[doc = include_str!("../../../docs/settings.en.md")]
    struct SettingsEnUs;

    #[cfg(feature = "mfa")]
    #[doc = include_str!("../../../docs/mfa.md")]
    struct MfaPtBr;

    #[cfg(feature = "mfa")]
    #[doc = include_str!("../../../docs/mfa.en.md")]
    struct MfaEnUs;

    #[cfg(all(
        feature = "auth",
        feature = "api",
        feature = "sqlite",
        feature = "settings",
        feature = "mfa"
    ))]
    #[doc = include_str!("../../../docs/auth-mfa.md")]
    struct AuthMfaPtBr;

    #[cfg(all(
        feature = "auth",
        feature = "api",
        feature = "sqlite",
        feature = "settings",
        feature = "mfa"
    ))]
    #[doc = include_str!("../../../docs/auth-mfa.en.md")]
    struct AuthMfaEnUs;

    #[cfg(all(
        feature = "auth",
        feature = "api",
        feature = "sqlite",
        feature = "settings",
        feature = "http",
        feature = "oidc"
    ))]
    #[doc = include_str!("../../../docs/auth-oauth.md")]
    struct AuthOauthPtBr;

    #[cfg(all(
        feature = "auth",
        feature = "api",
        feature = "sqlite",
        feature = "settings",
        feature = "http",
        feature = "oidc"
    ))]
    #[doc = include_str!("../../../docs/auth-oauth.en.md")]
    struct AuthOauthEnUs;

    #[cfg(all(
        feature = "auth",
        feature = "api",
        feature = "sqlite",
        feature = "settings",
        feature = "webauthn"
    ))]
    #[doc = include_str!("../../../docs/auth-webauthn.md")]
    struct AuthWebauthnPtBr;

    #[cfg(all(
        feature = "auth",
        feature = "api",
        feature = "sqlite",
        feature = "settings",
        feature = "webauthn"
    ))]
    #[doc = include_str!("../../../docs/auth-webauthn.en.md")]
    struct AuthWebauthnEnUs;

    #[cfg(all(feature = "sessions", feature = "email", feature = "sqlite"))]
    #[doc = include_str!("../../../docs/auth-pages.md")]
    struct AuthPagesPtBr;

    #[cfg(all(feature = "sessions", feature = "email", feature = "sqlite"))]
    #[doc = include_str!("../../../docs/auth-pages.en.md")]
    struct AuthPagesEnUs;

    #[cfg(feature = "firebase")]
    #[doc = include_str!("../../../docs/auth-external.md")]
    struct AuthExternalPtBr;

    #[cfg(feature = "firebase")]
    #[doc = include_str!("../../../docs/auth-external.en.md")]
    struct AuthExternalEnUs;

    #[cfg(all(feature = "email", feature = "settings"))]
    #[doc = include_str!("../../../docs/email.md")]
    struct EmailPtBr;

    #[cfg(all(feature = "email", feature = "settings"))]
    #[doc = include_str!("../../../docs/email.en.md")]
    struct EmailEnUs;

    #[cfg(all(feature = "api", feature = "settings"))]
    #[doc = include_str!("../../../docs/alerts.md")]
    struct AlertsPtBr;

    #[cfg(all(feature = "api", feature = "settings"))]
    #[doc = include_str!("../../../docs/alerts.en.md")]
    struct AlertsEnUs;

    #[cfg(all(feature = "cache", feature = "api"))]
    #[doc = include_str!("../../../docs/cache.md")]
    struct CachePtBr;

    #[cfg(all(feature = "cache", feature = "api"))]
    #[doc = include_str!("../../../docs/cache.en.md")]
    struct CacheEnUs;

    #[cfg(feature = "http")]
    #[doc = include_str!("../../../docs/http-client.md")]
    struct HttpClientPtBr;

    #[cfg(feature = "http")]
    #[doc = include_str!("../../../docs/http-client.en.md")]
    struct HttpClientEnUs;

    #[cfg(all(feature = "api", feature = "http"))]
    #[doc = include_str!("../../../docs/webhooks.md")]
    struct WebhooksPtBr;

    #[cfg(all(feature = "api", feature = "http"))]
    #[doc = include_str!("../../../docs/webhooks.en.md")]
    struct WebhooksEnUs;

    #[cfg(feature = "rooms")]
    #[doc = include_str!("../../../docs/rooms.md")]
    struct RoomsPtBr;

    #[cfg(feature = "rooms")]
    #[doc = include_str!("../../../docs/rooms.en.md")]
    struct RoomsEnUs;

    #[cfg(feature = "share")]
    #[doc = include_str!("../../../docs/share.md")]
    struct SharePtBr;

    #[cfg(feature = "share")]
    #[doc = include_str!("../../../docs/share.en.md")]
    struct ShareEnUs;
    #[cfg(feature = "webpush")]
    #[doc = include_str!("../../../docs/webpush.md")]
    struct WebPushPtBr;

    #[cfg(feature = "webpush")]
    #[doc = include_str!("../../../docs/webpush.en.md")]
    struct WebPushEnUs;

    #[cfg(all(feature = "firebase", feature = "webpush"))]
    #[doc = include_str!("../../../docs/push.md")]
    struct PushPtBr;

    #[cfg(all(feature = "firebase", feature = "webpush"))]
    #[doc = include_str!("../../../docs/push.en.md")]
    struct PushEnUs;

    #[cfg(all(feature = "prometheus", feature = "settings"))]
    #[doc = include_str!("../../../docs/observability.md")]
    struct ObservabilityPtBr;

    #[cfg(all(feature = "prometheus", feature = "settings"))]
    #[doc = include_str!("../../../docs/observability.en.md")]
    struct ObservabilityEnUs;

    #[cfg(feature = "cli")]
    #[doc = include_str!("../../../docs/cli.md")]
    struct CliPtBr;

    #[cfg(feature = "cli")]
    #[doc = include_str!("../../../docs/cli.en.md")]
    struct CliEnUs;

    #[cfg(all(feature = "cache", feature = "api"))]
    #[doc = include_str!("../../../docs/flags.md")]
    struct FlagsPtBr;

    #[cfg(all(feature = "cache", feature = "api"))]
    #[doc = include_str!("../../../docs/flags.en.md")]
    struct FlagsEnUs;
    #[cfg(feature = "sessions")]
    #[doc = include_str!("../../../docs/sessions.md")]
    struct SessionsPtBr;

    #[cfg(feature = "sessions")]
    #[doc = include_str!("../../../docs/sessions.en.md")]
    struct SessionsEnUs;
    #[cfg(feature = "storage")]
    #[doc = include_str!("../../../docs/storage.md")]
    struct StoragePtBr;

    #[cfg(feature = "storage")]
    #[doc = include_str!("../../../docs/storage.en.md")]
    struct StorageEnUs;

    #[cfg(feature = "s3")]
    #[doc = include_str!("../../../docs/storage-s3.md")]
    struct StorageS3PtBr;

    #[cfg(feature = "s3")]
    #[doc = include_str!("../../../docs/storage-s3.en.md")]
    struct StorageS3EnUs;

    #[cfg(feature = "s3")]
    #[doc = include_str!("../../../docs/storage-tus.md")]
    struct StorageTusPtBr;

    #[cfg(feature = "s3")]
    #[doc = include_str!("../../../docs/storage-tus.en.md")]
    struct StorageTusEnUs;

    #[cfg(all(feature = "testing", feature = "storage"))]
    #[doc = include_str!("../../../docs/privacy.md")]
    struct PrivacyPtBr;

    #[cfg(all(feature = "testing", feature = "storage"))]
    #[doc = include_str!("../../../docs/privacy.en.md")]
    struct PrivacyEnUs;

    #[cfg(all(feature = "queue", feature = "cache"))]
    #[doc = include_str!("../../../docs/queue.md")]
    struct QueuePtBr;

    #[cfg(all(feature = "queue", feature = "cache"))]
    #[doc = include_str!("../../../docs/queue.en.md")]
    struct QueueEnUs;

    #[cfg(all(feature = "tasks-redis", feature = "settings"))]
    #[doc = include_str!("../../../docs/tasks.md")]
    struct TasksPtBr;

    #[cfg(all(feature = "tasks-redis", feature = "settings"))]
    #[doc = include_str!("../../../docs/tasks.en.md")]
    struct TasksEnUs;

    #[doc = include_str!("../../../docs/text.md")]
    struct TextPtBr;

    #[doc = include_str!("../../../docs/text.en.md")]
    struct TextEnUs;

    #[cfg(all(
        feature = "geo",
        feature = "sqlite",
        feature = "http",
        feature = "cache",
        feature = "sse"
    ))]
    #[doc = include_str!("../../../docs/geo.md")]
    struct GeoPtBr;

    #[cfg(all(
        feature = "geo",
        feature = "sqlite",
        feature = "http",
        feature = "cache",
        feature = "sse"
    ))]
    #[doc = include_str!("../../../docs/geo.en.md")]
    struct GeoEnUs;

    #[cfg(all(feature = "sqlite", feature = "api"))]
    #[doc = include_str!("../../../docs/chat.md")]
    struct ChatPtBr;

    #[cfg(all(feature = "sqlite", feature = "api"))]
    #[doc = include_str!("../../../docs/chat.en.md")]
    struct ChatEnUs;

    #[cfg(all(feature = "sqlite", feature = "api"))]
    #[doc = include_str!("../../../docs/reviews.md")]
    struct ReviewsPtBr;

    #[cfg(all(feature = "sqlite", feature = "api"))]
    #[doc = include_str!("../../../docs/reviews.en.md")]
    struct ReviewsEnUs;

    #[cfg(all(feature = "sqlite", feature = "api"))]
    #[doc = include_str!("../../../docs/app-errors.md")]
    struct AppErrorsPtBr;

    #[cfg(all(feature = "sqlite", feature = "api"))]
    #[doc = include_str!("../../../docs/app-errors.en.md")]
    struct AppErrorsEnUs;

    #[cfg(all(feature = "sqlite", feature = "admin"))]
    #[doc = include_str!("../../../docs/artifacts.md")]
    struct ArtifactsPtBr;

    #[cfg(all(feature = "sqlite", feature = "admin"))]
    #[doc = include_str!("../../../docs/artifacts.en.md")]
    struct ArtifactsEnUs;

    #[cfg(all(feature = "sqlite", feature = "admin"))]
    #[doc = include_str!("../../../docs/wallet.md")]
    struct WalletPtBr;

    #[cfg(all(feature = "sqlite", feature = "admin"))]
    #[doc = include_str!("../../../docs/wallet.en.md")]
    struct WalletEnUs;

    #[cfg(feature = "spreadsheet")]
    #[doc = include_str!("../../../docs/spreadsheet.md")]
    struct SpreadsheetPtBr;

    #[cfg(feature = "spreadsheet")]
    #[doc = include_str!("../../../docs/spreadsheet.en.md")]
    struct SpreadsheetEnUs;

    #[cfg(all(feature = "sse", feature = "auth", feature = "cache"))]
    #[doc = include_str!("../../../docs/sse.md")]
    struct SsePtBr;

    #[cfg(all(feature = "sse", feature = "auth", feature = "cache"))]
    #[doc = include_str!("../../../docs/sse.en.md")]
    struct SseEnUs;

    #[cfg(all(feature = "websocket", feature = "auth", feature = "settings"))]
    #[doc = include_str!("../../../docs/websockets.md")]
    struct WebSocketsPtBr;

    #[cfg(all(feature = "websocket", feature = "auth", feature = "settings"))]
    #[doc = include_str!("../../../docs/websockets.en.md")]
    struct WebSocketsEnUs;

    #[cfg(all(
        feature = "http",
        feature = "api",
        feature = "sqlite",
        feature = "settings"
    ))]
    #[doc = include_str!("../../../docs/revenuecat.md")]
    struct RevenueCatPtBr;

    #[cfg(all(
        feature = "http",
        feature = "api",
        feature = "sqlite",
        feature = "settings"
    ))]
    #[doc = include_str!("../../../docs/revenuecat.en.md")]
    struct RevenueCatEnUs;

    #[cfg(all(feature = "geo", feature = "http", feature = "settings"))]
    #[doc = include_str!("../../../docs/places.md")]
    struct PlacesPtBr;

    #[cfg(all(feature = "geo", feature = "http", feature = "settings"))]
    #[doc = include_str!("../../../docs/places.en.md")]
    struct PlacesEnUs;

    #[cfg(all(feature = "google-drive", feature = "settings"))]
    #[doc = include_str!("../../../docs/google-drive.md")]
    struct GoogleDrivePtBr;

    #[cfg(all(feature = "google-drive", feature = "settings"))]
    #[doc = include_str!("../../../docs/google-drive.en.md")]
    struct GoogleDriveEnUs;

    #[cfg(all(feature = "http", feature = "settings"))]
    #[doc = include_str!("../../../docs/apify.md")]
    struct ApifyPtBr;

    #[cfg(all(feature = "http", feature = "settings"))]
    #[doc = include_str!("../../../docs/apify.en.md")]
    struct ApifyEnUs;

    #[cfg(all(feature = "http", feature = "settings"))]
    #[doc = include_str!("../../../docs/linkedin.md")]
    struct LinkedInPtBr;

    #[cfg(all(feature = "http", feature = "settings"))]
    #[doc = include_str!("../../../docs/linkedin.en.md")]
    struct LinkedInEnUs;

    #[cfg(feature = "api")]
    #[doc = include_str!("../../../docs/payment.md")]
    struct PaymentPtBr;

    #[cfg(feature = "api")]
    #[doc = include_str!("../../../docs/payment.en.md")]
    struct PaymentEnUs;

    #[cfg(all(feature = "http", feature = "api"))]
    #[doc = include_str!("../../../docs/stripe.md")]
    struct StripePtBr;

    #[cfg(all(feature = "http", feature = "api"))]
    #[doc = include_str!("../../../docs/stripe.en.md")]
    struct StripeEnUs;

    #[cfg(all(feature = "openpix", feature = "api", feature = "settings"))]
    #[doc = include_str!("../../../docs/openpix.md")]
    struct OpenPixPtBr;

    #[cfg(all(feature = "openpix", feature = "api", feature = "settings"))]
    #[doc = include_str!("../../../docs/openpix.en.md")]
    struct OpenPixEnUs;

    #[cfg(all(feature = "mercado-pago", feature = "api", feature = "settings"))]
    #[doc = include_str!("../../../docs/mercado-pago.md")]
    struct MercadoPagoPtBr;

    #[cfg(all(feature = "mercado-pago", feature = "api", feature = "settings"))]
    #[doc = include_str!("../../../docs/mercado-pago.en.md")]
    struct MercadoPagoEnUs;

    #[cfg(all(feature = "mercado-pago", feature = "api", feature = "testing"))]
    #[doc = include_str!("../../../docs/mercado-pago-adapter.md")]
    struct MercadoPagoAdapterPtBr;

    #[cfg(all(feature = "mercado-pago", feature = "api", feature = "testing"))]
    #[doc = include_str!("../../../docs/mercado-pago-adapter.en.md")]
    struct MercadoPagoAdapterEnUs;

    #[cfg(all(
        feature = "http",
        feature = "api",
        feature = "sqlite",
        feature = "settings"
    ))]
    #[doc = include_str!("../../../docs/zap.md")]
    struct ZapPtBr;

    #[cfg(all(
        feature = "http",
        feature = "api",
        feature = "sqlite",
        feature = "settings"
    ))]
    #[doc = include_str!("../../../docs/zap.en.md")]
    struct ZapEnUs;

    #[cfg(all(feature = "genai-hosted", feature = "settings"))]
    #[doc = include_str!("../../../docs/genai.md")]
    struct GenAiPtBr;

    #[cfg(all(feature = "genai-hosted", feature = "settings"))]
    #[doc = include_str!("../../../docs/genai.en.md")]
    struct GenAiEnUs;

    #[cfg(all(feature = "genai-hosted", feature = "sqlite", feature = "prometheus"))]
    #[doc = include_str!("../../../docs/genai-usage.md")]
    struct GenAiUsagePtBr;

    #[cfg(all(feature = "genai-hosted", feature = "sqlite", feature = "prometheus"))]
    #[doc = include_str!("../../../docs/genai-usage.en.md")]
    struct GenAiUsageEnUs;

    #[cfg(all(
        feature = "api",
        feature = "sse",
        feature = "http",
        feature = "db",
        feature = "testing"
    ))]
    #[doc = include_str!("../../../docs/genai-chat.md")]
    struct GenAiChatPtBr;

    #[cfg(all(
        feature = "api",
        feature = "sse",
        feature = "http",
        feature = "db",
        feature = "testing"
    ))]
    #[doc = include_str!("../../../docs/genai-chat.en.md")]
    struct GenAiChatEnUs;

    #[cfg(all(
        feature = "api",
        feature = "sse",
        feature = "genai-hosted",
        feature = "genai-ollama",
        feature = "storage"
    ))]
    #[doc = include_str!("../../../docs/genai-speech.md")]
    struct GenAiSpeechPtBr;

    #[cfg(all(
        feature = "api",
        feature = "sse",
        feature = "genai-hosted",
        feature = "genai-ollama",
        feature = "storage"
    ))]
    #[doc = include_str!("../../../docs/genai-speech.en.md")]
    struct GenAiSpeechEnUs;

    #[cfg(all(feature = "http", feature = "db"))]
    #[doc = include_str!("../../../docs/rag.md")]
    struct RagPtBr;

    #[cfg(all(feature = "http", feature = "db"))]
    #[doc = include_str!("../../../docs/rag.en.md")]
    struct RagEnUs;

    #[cfg(feature = "genai-ollama")]
    #[doc = include_str!("../../../docs/ollama.md")]
    struct OllamaPtBr;

    #[cfg(feature = "genai-ollama")]
    #[doc = include_str!("../../../docs/ollama.en.md")]
    struct OllamaEnUs;
}

#[cfg(test)]
mod tests {
    use super::VERSION;

    #[test]
    fn version_matches_manifest() {
        assert_eq!(VERSION, "0.3.0");
    }
}
