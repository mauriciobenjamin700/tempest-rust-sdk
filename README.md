# tempest-rust-sdk

A library for building **web APIs in Rust**. It works with
[axum](https://docs.rs/axum) (HTTP routes) and
[SeaORM](https://www.sea-ql.org/SeaORM/) (database) and brings ready what almost
every API needs around them: input validation, errors always in the same shape,
pagination, login, cache, queues, file upload and payments.

**Never used Rust?** The guide starts from zero, with the Rust install and
`cargo new`:
[Install Rust](https://mauriciobenjamin700.github.io/tempest-rust-sdk/en/install-rust/)
([em português](https://mauriciobenjamin700.github.io/tempest-rust-sdk/install-rust/)).

## Quick start

Needs Rust 1.94 or newer.

```bash
cargo new my-api
cd my-api
cargo add tempest-rust-sdk --features api
cargo add axum
cargo add serde --features derive
cargo add tokio --features macros,rt-multi-thread
```

Put this in `src/main.rs`:

```rust
use axum::routing::post;
use axum::{Json, Router};
use serde::Serialize;
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::api::{
    ExceptionHandlerOptions, ServerOptions, ValidJson, register_exception_handlers, run_server,
};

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

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let routes: Router = Router::new().route("/products", post(create_product));
    let app: Router = register_exception_handlers(routes, ExceptionHandlerOptions::default());
    run_server(app, &ServerOptions::default()).await
}
```

Then `cargo run`, and send a wrong product from another terminal:

```bash
curl http://127.0.0.1:8000/products -H 'content-type: application/json' -d '{"price": -1}'
```

```json
{"detail":[{"type":"missing","loc":["body","name"],"msg":"Field required","input":{"price":-1}},{"type":"greater_than_equal","loc":["body","price"],"msg":"Input should be greater than or equal to 0","input":-1,"ctx":{"ge":0}}]}
```

## Features

Each capability is a Cargo feature, and the base crate turns none on: `api`,
`sqlite`, `postgres`, `auth`, `cache`, `email`, `queue`, `s3`... Every page of
the [guide](https://mauriciobenjamin700.github.io/tempest-rust-sdk/en/) says
which one it needs. API reference on
[docs.rs](https://docs.rs/tempest-rust-sdk).

## Coming from tempest-fastapi-sdk

This is the Rust version of
[`tempest-fastapi-sdk`](https://pypi.org/project/tempest-fastapi-sdk/): same
names, same semantics and the same HTTP contract, and each feature has the name
of the Python extra it ports. You do not need to know it to use this one.

## Status

**0.3.0, published on [crates.io](https://crates.io/crates/tempest-rust-sdk).**
What it ships: `core` (JSON
logging on `tracing` with the Python line byte for byte, per-level files and
size or time rotation, secret redaction, the request id in context, per-layer timing), `exceptions` (the
error envelope, ready-made exceptions, `#[derive(AppException)]` and the
PT-BR/EN-US message catalog), `schemas` (page, cursor and sync
pagination, search, response fields, Pydantic-shaped validation errors) and
`db` (`AsyncDatabaseManager`, the `#[model]` attribute, filters with the
Python conventions, `Q` and `BaseRepository` with page and cursor
pagination, search, writes, batch writes with `F` expressions, upserts,
lifecycle signals, transactions, delta sync (`changes_since`), PostgreSQL
full-text search, tenant scoping (`for_tenant`), `SlowQueryLogger`, `explain_queries`, `DatabaseBackup`, `EnumSync`,
the webhook inbox and
integrity-error parsing) and `BaseService` /
`BaseController`, behind the `sqlite` / `postgres` features, plus the
first part of `api` (error envelopes for every failure, localized
`detail`, `ValidJson`/`ValidQuery` with FastAPI's 422, `RequestIdMiddleware`,
`AccessLogMiddleware`, `get_client_ip_from_scope`, `make_health_router` and
`run_server`) behind the `api` feature, the `core` layer (JSON logging,
redaction, request id), the
error contract in the OpenAPI document (`Raises<(...)>`, `error_responses`,
`/docs` and `/redoc` as FastAPI serves them) behind the `openapi` feature,
`make_test_database` and `ModelFactory` behind the `testing` feature,
bcrypt hashing, the password policy, `PyJWT`-compatible JWTs and the
`typ`/`amr` token vocabulary behind the `auth` feature, plus the
`BearerToken`/`MfaToken`, `JwtUser<U>`, `RoleToken`/`PermissionToken`
extractors and the user guards with `api` + `auth`, the object-level
`PermissionRegistry` (always compiled) with its `Permitted<U>` route guard,
the `TokenAuth` shared-secret gate,
`Db`/`Inject<T>` (controller per request), `BodySizeLimitMiddleware`, `IdempotencyMiddleware`, signed URLs (`sign_path`/`SignedPath`, byte-compatible with Python), hardened cookies (`set_cookie`/`clear_cookie`), `CorsLayer` (Starlette's `CORSMiddleware`, as `apply_cors` sets it up),
`CsrfMiddleware` with the `CsrfToken` extractor, `HoneypotBanMiddleware`,
`GracefulShutdownMiddleware`,
`RateLimitMiddleware` and the per-route `make_rate_limit_dependency` (sliding window, `key_by_*` keys, token buckets and per-plan quotas),
the `AttemptThrottle` login/OTP throttle,
OpenTelemetry tracing behind the `otel` feature (`setup_tracing`, the
FastAPI instrumentation's request span, `Timed` spans and `trace_id`/`span_id`
in the JSON log),
critical-failure alerts (`AlertNotifier`, the e-mail channel over an
`AdminMailer` trait, `on_server_error`) and the Sentry `before_send` that
redacts by value,
`#[derive(Settings)]` with the server, database, CORS, log, environment,
alert, auth and OAuth fragments plus the infrastructure ones (Redis,
RabbitMQ, JWT, upload, X-Token, Kafka, TaskIQ, session, WebSocket) and the
configuration of the integrations (push, storage, hosted AI, OpenPix,
Mercado Pago, RevenueCat, host bridge, Apify, LinkedIn, zap-api, Google
Drive/Places, Maps scraper), with production guard, model validators and
deprecated aliases, behind the `settings` feature,
TOTP (`TotpHelper`, codes equal to `pyotp`'s) behind the `mfa` feature and
opaque tokens with `auth`, SMTP e-mail (`EmailUtils`, bulk sends with a
report, attachments, Jinja templates rendered byte-identical) behind the
`email` feature with `EmailSettings` in `settings`, the account flow
(`UserAuthService` over a `#[model(user)]` table and `make_auth_router`:
signup, activation, login, rotated refresh, logout, `/me`, bearer or cookie
delivery, password reset and change, e-mail change, verification and
recovery; with `mfa`, TOTP enrollment, the login challenge, recovery codes
and reauthentication; with `http`, social login through Google, GitHub and
generic OIDC clients, linked identities and the token-in-hand route; with
`webauthn`, passkey registration and passwordless login whose stored
credentials verify on both SDKs) with `auth` + `api` + `db` + `settings`,
server-rendered login, MFA, signup and activation pages byte-identical to
the Python ones (`make_auth_pages_router`, `FormCsrf`) with `sessions` +
`email` + `db`, opaque-token introspection (`IntrospectionAuth`) with
`auth` + `api` + `http`, Firebase ID token verification (`FirebaseAuth`,
RS256 against Google's JWKS, with `check_revoked` for revoked tokens and
disabled users) behind the `firebase` feature,
offline OIDC access-token verification against a realm's JWK Set
(`OidcTokenVerifier`, `OidcProvider`'s `token_verifier`) behind the `oidc` feature,
the Redis cache (`AsyncRedisManager`, `cached`, `CacheInvalidator`) behind
the `cache` feature, with Redis stores for the rate limit, the honeypot, idempotency
and the attempt throttle that share keys and values with the Python SDK,
the retry policy (`RetryPolicy`, `async_retry`), the
`HttpClient` (retries, per-host circuit breaker, request id propagation,
streaming) and the `EgressGuard` against SSRF behind the `http` feature,
`RevenueCat` in-app subscriptions (webhook authentication, `normalize` to a
`SubscriptionSnapshot`, the `RevenueCatWebhookDelivery` extractor with `api`,
the inbox router with `api` + `db`, and `RevenueCatClient`) also behind `http`,
Google Places and a Google Maps scraper sidecar (`GooglePlacesClient`,
`GmapsScraperClient`) behind `geo` + `http`,
uploads into a Google Drive folder (`GoogleDriveUploadStorage`) behind the
`google-drive` feature,
Apify actor runs and Instagram profiles (`ApifyClient`,
`InstagramApifyScraper`) and LinkedIn posts (`LinkedInClient`) behind `http`,
the provider-neutral payment contract (`PixProvider`, `CardProvider`,
`PixProviderRouter`, `confirm_pix_payment`), always compiled, and Stripe
(`StripeClient`, `StripeWebhookEvent`) behind `http`,
the `OpenPix` API (`OpenPixClient`, all 125 operations, and its signed webhook)
and its charge, refund and payout adapters behind the `openpix` feature,
the Mercado Pago API (`MercadoPagoClient`, all 132 operations, and its signed
notification) and its Pix and card adapters behind the `mercado-pago` feature,
the zap-api `WhatsApp` gateway (`ZapClient`) behind `http`, with its webhook
router behind `api` and the `ZapInbox` behind `db`,
an MCP endpoint over agent tools and chosen routes (`mount_mcp`) and an MCP
client (`McpToolset`) behind the `mcp` feature,
webhook signatures (`WebhookSignatureVerifier`, the `VerifiedWebhook`
extractor with `api`, the signed `WebhookSender` with `http`),
feature flags (`FeatureFlags` over memory, environment, Redis and layered
backends, and the `make_flag_dependency` route guard),
server-side sessions (`SessionAuth`, `SessionMiddleware`, the session
router, memory and Redis stores whose keys and values a Python service reads)
behind the `sessions` feature,
local object storage with encryption at rest (`LocalObjectStorageClient`,
signed links and `make_local_storage_router` with `ETag`/`Range`) behind the
`storage` feature, reading and writing the same files as the Python SDK,
the S3/MinIO client (`AsyncS3Client`: multipart uploads, SigV4 presigned
`GET`/`PUT`/`POST` links byte for byte equal to Python's, `X-Accel-Redirect`
and per-bucket credentials) behind the `s3` feature,
the audit trail (`add_audited`/`update_audited`/`delete_audited`/
`record_event` with redaction), the transactional outbox
(`save_with_outbox`, `OutboxRelay`) and SQL event sourcing
(`SqlEventStore`, `AggregateRepository`, `ProjectionRunner`) behind the
`db` feature, writing the rows the Python SDK writes,
the tus 1.0 resumable-upload server (`make_tus_router` over `LocalTusStore`
or `S3TusStore`, with creation, termination, expiration and
`Idempotency-Key`) answering every request and storing every file as Python's,
the RabbitMQ message broker (`MessageBroker` over `lapin`: typed publish and
consume, `QueueSpec` topology with dead-letter queues, delayed retry,
deduplication, tracing and dead-letter replay) behind the `queue` feature,
publishing and declaring what the Python SDK publishes and declares,
the TaskIQ-compatible task queue (`TaskQueue` over memory, RabbitMQ or
Redis Streams: tasks, `enqueue_by_name`, the worker with retries and dead
letters, cron and interval schedules with a Redis-held scheduler lease,
cancellation, progress and heartbeat files) behind the `tasks` and
`tasks-redis` features, writing the bytes a TaskIQ worker reads,
the boot checks (`run_system_checks`, the five built-in checks over any
settings struct) in every build, Prometheus metrics (`PrometheusMiddleware`,
`make_prometheus_router`, `BusinessMetrics`) whose text exposition equals
`prometheus_client`'s byte for byte behind the `prometheus` feature, the
log reader and `make_logs_router` (`/logs` filtered by level, text and date,
Markdown/JSON export, `DELETE`) answering as Python's,
text matching (`normalize_text`, `levenshtein`, `FuzzyIndex`) that
normalizes every code point as Python's `text` does, comments and star
ratings on any target (`ReviewService`, `make_reviews_router`) behind `db`
and `api`, client app error reports (`AppErrorService`,
`make_app_error_router`: a public write that truncates instead of refusing,
an admin-gated listing, and `app_error_alert` / `admin_recipients` for the
alert) behind `db` and `api`, a versioned artifact registry
(`ArtifactRegistry`: one current version per name, a manifest with
streamed, memoized SHA-256 digests) behind `db`, one-to-one and group
chat (`ChatService`: direct threads opened once, roles, replies,
attachments, reactions, forwards, delete-for-everyone, read and delivered
watermarks, each change published on the conversation's `SseBroker`
channel with `sse`; `make_chat_router` with a per-member SSE stream
that closes when the member leaves) behind `db` and `api`, a wallet in integer
cents (`WalletLedger`: atomic credits, debits with holds in the `WHERE`,
reversals; `WalletService::withdraw` to Pix through a `PayoutProvider`;
`make_wallet_router`; `ManualPayoutProvider` and `ManualPayoutService`
for payouts an administrator sends by hand) behind `db` and `api`,
`.xlsx` writing (`SheetWriter`: row cursor, column specs, theme, number
formats pinned to pt-BR by `[$-416]`) and reading (`read_xlsx`,
`read_xlsx_sheets`, `read_xlsx_as` into a schema, with ZIP-bomb and row
limits) and Google Sheets shared by link (`read_google_sheet`,
`read_google_sheet_xlsx`, through a `SheetExportClient` that
`reqwest::Client` implements with `http`) behind `spreadsheet`,
data-subject export and erasure for the LGPD/GDPR (`SubjectGraph` over the
entities' cascading foreign keys: export without secrets, erase with a
per-table proof, `violations` as a CI guard, behind `db`; and
`SubjectObjectStorage`, a per-subject prefix erased in batch, behind
`storage`) exporting the rows and keys the Python SDK exports,
multiplayer game rooms (`RoomRegistry`, `RoomSession` and the framed TCP
server `serve_game_rooms_tcp`) behind the `rooms` feature, sending every
frame Python's server sends, link previews (`make_share_router`: the Open
Graph page and the cached `og.png` of a `ShareCardRenderer`) behind the
`share` feature, writing Python's page byte for byte,
browser Web Push (`WebPushDispatcher`: VAPID ES256 and `aes128gcm`
encryption byte for byte equal to `pywebpush`'s, the egress guard on every
endpoint, `WebPushSubscriptionService` and `make_web_push_router`) behind the
`webpush` feature, unified push (`DeviceService` and `make_push_router`
choosing the transport per device, `WebPushTransport` and, behind
`firebase`, `FcmTransport` speaking the FCM HTTP v1 API as `firebase-admin`
does),
the core of the admin panel behind the `admin` feature (`make_admin_router`
over an `AdminSite`: password and TOTP sign-in, dashboard, global search, and
per model the list with search, filters, sorting, pagination, bulk
actions and CSV/JSON export, detail, create, edit and delete, narrowed by a
per-principal row scope, with foreign-key selects, HTMX autocomplete and
target-scope validation, rendering Python's Jinja templates
byte for byte and sharing its signed session cookie; the policy-guarded
SQL console behind `admin-sql`),
the `tempest` CLI behind the `cli` feature (`new`/`generate` scaffold a
layered axum service that compiles and passes its own smoke test;
`secrets`, `check-config`, `doctor` and `user` answer as Python's, with a
`Tempest` builder for the service's own binary),
Server-Sent Events (`ServerSentEvent`, `EventStream`, `SseBroker` over an
in-memory or Redis pub/sub, the ticket-authenticated `make_sse_router`) behind the
`sse` feature, WebSockets (`heartbeat`, `WebSocketHub`,
`make_websocket_router`, `make_jwt_bearer_resolver`) behind the `websocket`
feature, the offline geo core (`haversine_km` and the spherical geometry,
the polyline codec, the 5571 IBGE municipalities with typo-tolerant and
free-text lookup, and `render_br_map_svg`, the map of Brazil by state,
byte for byte equal to Python's) behind the `geo` feature, live position
(`LivePositionStore`, `make_live_position_router`) behind `geo` + `cache` +
`sse`, the OpenStreetMap road graph and map-matching (`RoadGraph`,
`match_to_roads`) and k-anonymous fleet traffic (`TrafficAggregator`,
`make_traffic_router`, `infer_road_candidates`), and nearby places
(`OverpassPlacesBackend`) behind `geo`,
and `#[derive(Schema)]`, which coerces and rejects input as Pydantic does.
The release order is in
[`ROADMAP.md`](./ROADMAP.md), and the module-by-module parity map is in
[`docs/internal/parity-map.md`](./docs/internal/parity-map.md).

## Goal

Same names, same semantics and the same HTTP contract as the Python SDK,
translated into Rust's type system:

- generic base classes become traits with associated types;
- `dict` filters stay the same dictionary, in JSON, checked against the
  SeaORM columns; a typed SeaORM `Condition` fits where Python takes a
  SQLAlchemy clause;
- optional kwargs become `Options` structs with `Default`;
- each Python extra becomes a Cargo feature with the same name.

A React client cannot tell which of the two SDKs serves it: the error
envelope, pagination and status codes are identical.

## License

MIT
