# API

The HTTP layer sits behind the `api` feature:

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1", features = ["api", "sqlite"] }
```

It brings what a `tempest-fastapi-sdk` FastAPI service gets from
`register_exception_handlers`, `RequestIDMiddleware`, `make_health_router`
and `run_server`. The responses are the Python ones, byte for byte: a
contract test sends the same requests to a real FastAPI app and to the Rust
app and compares status, headers and body.

## Building the app

Order matters. Error handling goes inside and the request id outside, so the
error envelope sees the id:

```rust
use axum::{Router, routing::get};
use tempest_rust_sdk::api::{
    ExceptionHandlerOptions, HealthRouterOptions, RequestIdMiddleware, make_health_router,
    register_exception_handlers,
};
use tempest_rust_sdk::{AppError, NotFoundException};

async fn get_item() -> Result<String, AppError> {
    Err(NotFoundException::default().into())
}

let routes: Router = Router::new()
    .route("/api/items/{item_id}", get(get_item))
    .merge(make_health_router(HealthRouterOptions::default()).unwrap());

let app: Router = register_exception_handlers(routes, ExceptionHandlerOptions::default())
    .layer(RequestIdMiddleware::default());
```

!!! tip "An error is `Result<_, AppError>`"
    The handler returns `Err(...)` instead of raising. Any SDK exception
    becomes an `AppError` with `.into()`, and `?` converts on its own.

## The error envelope

Every failure has the same shape:

```json
{"detail": "Item not found", "code": "NOT_FOUND", "details": {"item_id": "7"}}
```

`register_exception_handlers` covers four cases:

| Failure | Response |
| --- | --- |
| `AppError` returned by the handler | The exception's envelope, with `field` when set. |
| Panic in the handler | `500 INTERNAL_SERVER_ERROR` with `details.request_id`. The panic message goes to the log, never to the client. |
| Error status without a body (no route, wrong method, a handler returning only a `StatusCode`) | `{"detail": "Not Found"}`, with the status phrase. |
| 5xx status without a body | The full envelope, `code` `INTERNAL_SERVER_ERROR`. |

An error response the handler wrote itself, with a body, passes untouched.

### Telling someone about a 5xx

`ExceptionHandlerOptions::on_server_error` receives a `ServerError`
(method, path, route template, status, kind, message and request id) after
any `5xx` response, on a task of its own: it neither delays nor alters the
response, and an `Err` from it only reaches the log. It fires on the three
`5xx` paths and never on a `4xx`. The common use is
[`make_server_error_alert`](alerts.md), which e-mails the admins.

### Envelope on the framework's 4xx too

By default, a 404 for a missing route answers only `{"detail": "Not Found"}`,
as FastAPI does. With `envelope_client_errors`, it gets `code` and
`details`:

```json
{"detail": "Not Found", "code": "NOT_FOUND", "details": {"request_id": "req-42"}}
```

The `code` comes from `STATUS_ERROR_CODES`. A status outside the table (400,
405) answers `HTTP_<status>`.

## Input validation

`ValidJson<T>` reads the body and `ValidQuery<T>` reads the query string,
both with a `T` deriving `Schema` ([Schemas](schemas.md)). On failure, the
response is FastAPI's `422`, with every error:

```rust
use axum::{Json, Router, routing::post};
use serde::Serialize;
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::api::{ValidJson, ValidQuery};

#[derive(Serialize, Schema)]
struct ProductCreateSchema {
    #[schema(min_length = 1)]
    name: String,
    #[schema(ge = 0)]
    price: i64,
}

#[derive(Schema)]
struct ProductQuerySchema {
    #[schema(default = 1, ge = 1)]
    page: i64,
    #[schema(default)]
    ids: Vec<i64>,
}

async fn create(
    ValidQuery(query): ValidQuery<ProductQuerySchema>,
    ValidJson(body): ValidJson<ProductCreateSchema>,
) -> Json<ProductCreateSchema> {
    let _ = (query.page, query.ids);
    Json(body)
}

let app: Router = Router::new().route("/api/products", post(create));
```

A `POST` with `{"price": -1}` answers:

```json
{"detail": [
  {"type": "missing", "loc": ["body", "name"], "msg": "Field required", "input": {"price": -1}},
  {"type": "greater_than_equal", "loc": ["body", "price"], "msg": "Input should be greater than or equal to 0", "input": -1, "ctx": {"ge": 0}}
]}
```

The body rules are FastAPI's: an empty body is `missing` at `["body"]`, and
a `Content-Type` that is not JSON (`application/json` or
`application/*+json`) has the body validated as text. In the query, a `Vec`
takes every value of `?ids=1&ids=2`; the other fields take the last one.

With `envelope_validation_errors` (or `envelope_client_errors`), the `422`
comes in the SDK envelope, with each error message translated by the
catalog:

```json
{"detail": "Erro de validação", "code": "VALIDATION_ERROR",
 "details": {"errors": [{"loc": ["body", "name"], "type": "missing", "msg": "Campo obrigatório"}],
             "request_id": "req-42"}}
```

## Translated messages

With a catalog, `detail` comes out in the request's language:

```rust
use std::sync::Arc;

use tempest_rust_sdk::api::{ExceptionHandlerOptions, LocaleResolverOptions, make_locale_resolver};
use tempest_rust_sdk::default_message_catalog;

let catalog = Arc::new(default_message_catalog());
let options = ExceptionHandlerOptions {
    locale_resolver: Some(make_locale_resolver(
        &LocaleResolverOptions::default(),
        Some(Arc::clone(&catalog)),
    )),
    catalog: Some(catalog),
    envelope_client_errors: true,
    ..ExceptionHandlerOptions::default()
};
```

The language is picked in this order:

1. the `?lang=` URL parameter;
2. the `RequestLocale` extension, which a layer of yours puts on the request;
3. the `Accept-Language` header;
4. `default_locale` (`pt-BR`).

A tag the catalog lacks is skipped and the next source answers.

!!! warning "The language is decided before the handler"
    The resolver reads the request **before** it reaches the handler. A
    `RequestLocale` must come from a layer **outside**
    `register_exception_handlers`, not from the handler.

## Database per request

`Db` is Python's `Depends(db.session_dependency)`: the router state's
`DatabaseConnection`. `Inject<T>` is `Depends(get_controller)`: it builds a
`T` that implements `FromConnection` from it. `BaseRepository`,
`BaseService` and `BaseController` already do, owning the connection
(`BaseRepository::owned`). The state is the `DatabaseConnection` itself or
any state with `FromRef<State> for DatabaseConnection`.

```rust
use axum::{Router, routing::get};
use sea_orm::DatabaseConnection;
use tempest_rust_sdk::api::Db;

async fn ping(Db(db): Db) -> &'static str {
    if db.ping().await.is_ok() { "up" } else { "down" }
}

fn app(db: DatabaseConnection) -> Router {
    Router::new().route("/ping", get(ping)).with_state(db)
}
```

Your domain controller, through `Inject`, is in [First service](tutorial.md).

## Request id

`RequestIdMiddleware` reads the request's `X-Request-ID` and sends the same
value back on the response. When the header is missing or invalid, it
generates a UUID v4.

Valid is what Python accepts: 1 to 128 characters among ASCII letters,
digits and `._-:+/=`. Spaces, line breaks and accents are out, so the id
cannot forge a log line or a header.

The handler reads the id through the `RequestId` extension, and any code of
the same request through `get_request_id()`:

```rust
use axum::Extension;
use tempest_rust_sdk::api::{RequestId, get_request_id};

async fn show(Extension(RequestId(id)): Extension<RequestId>) -> String {
    assert_eq!(get_request_id().as_deref(), Some(id.as_str()));
    id
}
```

## Access log

`AccessLogMiddleware` writes **one line per request**, with structured
fields, on the `tempest.access` target:

```rust
use axum::{Router, routing::get};
use tempest_rust_sdk::api::{AccessLogMiddleware, AccessLogOptions, RequestIdMiddleware};

let app: Router = Router::new()
    .route("/api/items/{item_id}", get(|| async { "ok" }))
    .layer(AccessLogMiddleware::new(AccessLogOptions {
        exempt_paths: vec!["/health".to_owned()],
        exempt_prefixes: vec!["/api/sse".to_owned()],
        trusted_ip_header: Some("x-real-ip".to_owned()),
        ..AccessLogOptions::default()
    }))
    .layer(RequestIdMiddleware::default());
```

With [`configure_logging`](core.md), the line is the same as Python's:

```json
{"timestamp": "...", "level": "INFO", "logger": "tempest.access", "message": "GET /api/items/1 200 2.5ms", "request_id": "req-1", "http_method": "GET", "http_path": "/api/items/1", "http_query": "token=[REDACTED]&q=1", "http_status": 200, "duration_ms": 2.458, "client_ip": "203.0.113.9"}
```

- Status `500` and up is logged at `ERROR`; the rest at the options'
  `level`.
- Path and query go through `redact_capability_url`: a reset token in the
  log is an account takeover for whoever reads the log.
  `redact_capability_urls: false` turns it off; `redact` adds your own
  function after it.
- `exempt_paths` compares by equality, `exempt_prefixes` by prefix.
- `request_id` comes from the context when the access log sits inside
  `RequestIdMiddleware`, and from the response header when it sits outside:
  order does not matter.
- A panic is logged with status `500` and `"error": "panic"`, and keeps
  unwinding.

A contract test compares the line of 18 requests with the Python
`AccessLogMiddleware` one (only `timestamp` and `duration_ms` vary).

## Client IP

`get_client_ip_from_scope` resolves the IP from the request's headers and
extensions. It trusts a **single** header the edge proxy writes, and falls
back to the TCP peer from `ConnectInfo` when the header is missing or is not
an IP:

```rust
use std::net::SocketAddr;
use axum::extract::ConnectInfo;
use axum::http::Request;
use tempest_rust_sdk::api::get_client_ip_from_scope;

let mut request: Request<()> = Request::builder().header("x-real-ip", "2001:0db8::1").body(()).unwrap();
request.extensions_mut().insert(ConnectInfo(SocketAddr::from(([10, 0, 0, 1], 5000))));
assert_eq!(get_client_ip_from_scope(request.headers(), request.extensions(), Some("x-real-ip")), "2001:db8::1");
```

!!! danger "Never `X-Forwarded-For`"
    The client writes whatever it wants in that header. Use the single-hop
    header the edge overwrites (`X-Real-IP`, `CF-Connecting-IP`).

Without `ConnectInfo` (a router served without
`into_make_service_with_connect_info`), the peer is `"unknown"`.

## Health

`make_health_router` creates two routes under `/health`:

- `GET /health/liveness`: always `200 {"status": "ok"}`;
- `GET /health/readiness`: runs the checks at once and answers
  `200 {"status": "ready", ...}` or `503 {"status": "not_ready", ...}`.

```rust
use std::time::Duration;

use tempest_rust_sdk::api::{HealthRouterOptions, health_check, make_health_router};

let options = HealthRouterOptions {
    checks: [("cache".to_owned(), health_check(|| async { true }))]
        .into_iter()
        .collect(),
    version: Some("1.2.3".to_owned()),
    timeout: Some(Duration::from_secs(2)),
    ..HealthRouterOptions::default()
};
let health: axum::Router = make_health_router(options).unwrap();
```

The readiness response looks like this:

```json
{"status": "ready", "checks": {"cache": true}, "version": "1.2.3"}
```

A check that panics or runs past `timeout` (3 s by default) counts as
`false`. With the `db` feature, `db: Some(manager)` adds the `database` check
before the others.

!!! tip "Hide the names from a public load balancer"
    `expose_checks: false` drops `checks` from the response. The status still
    says whether the service is ready.

## Body size

`BodySizeLimitMiddleware` is the Python one: it cuts a large body before the
app pays for it. A contract test sends 10 bodies, declared and streamed, to
both apps and compares status, `content-type` and body.

```rust
use axum::{Router, routing::post};
use tempest_rust_sdk::api::BodySizeLimitMiddleware;

let app: Router = Router::new()
    .route("/api/items", post(|body: String| async move { body }))
    .route("/uploads/avatar", post(|| async { "stored" }))
    .layer(BodySizeLimitMiddleware::new(1_048_576).exclude_prefixes(["/uploads"]));
```

- A `Content-Length` above the cap answers `413` at once, without reading a
  byte.
- A chunked body (or one with a lying `Content-Length`) is counted as the app
  reads it; past the cap, the app's answer becomes the `413`. A handler that
  never reads the body keeps its answer.
- The `413` is the SDK envelope:
  `{"detail":"Request body too large.","code":"REQUEST_BODY_TOO_LARGE","details":{"max_bytes":N}}`.
- `exclude_prefixes` matches by text prefix: `/uploads` covers
  `/uploads-legacy` too. `0` disables the cap; do not ship that.

## CORS

`CorsLayer` is Python's `apply_cors`: the same Starlette `CORSMiddleware`,
with the same answers. A contract test sends 17 requests against 5
configurations to both apps and compares status, body and headers.

```rust
use axum::{Router, routing::get};
use tempest_rust_sdk::api::{CorsLayer, CorsOptions};

let app: Router = Router::new()
    .route("/api/items", get(|| async { "ok" }))
    .layer(
        CorsLayer::new(CorsOptions {
            origins: vec!["https://app.example.com".to_owned()],
            origin_regex: Some(r"https://[a-z0-9-]+\.preview\.example\.com".to_owned()),
            allow_credentials: true,
            ..CorsOptions::default()
        })
        .unwrap(),
    );
```

- The `CorsOptions` default is `CORSSettings`': every origin, method and
  header, no credentials, `X-Request-ID` exposed, preflight cached for 600 s.
- A preflight (`OPTIONS` with `Origin` and `Access-Control-Request-Method`)
  never reaches the app: it answers `200 OK` or `400 Disallowed CORS origin,
  method, headers, private-network`, naming what failed.
- `origin_regex` must match the whole origin, as `re.fullmatch`:
  `https://pr1.preview.example.com.evil.net` fails the pattern above.
- With the `settings` feature, `CorsOptions::from(&cors_settings)` builds the
  options from `CorsSettings`; an empty `CORS_ORIGIN_REGEX` disables the
  pattern.

!!! warning "Outside everything"
    Add `CorsLayer` last, after `RequestIdMiddleware`: the preflight then
    skips the other layers and error responses carry the headers too.

`CorsSettings`' production guard compiles `CORS_ORIGIN_REGEX` with
`CorsLayer`'s engine (`fancy-regex`, with look-around as `re`): the pattern the
layer accepts is the pattern the guard judges.

## CSRF

`CsrfMiddleware` is Python's `CSRFMiddleware`: the double-submit cookie
defense. A third-party site can make the browser send a `POST` with the
session cookie, but it cannot **read** the cookie. So the server hands out a
token in a cookie, the frontend echoes the same value in a header, and the
middleware refuses the `POST`, `PUT`, `PATCH` or `DELETE` where the two are
missing or differ. Nothing is stored on the server.

First, the route that renders the page with the forms takes the token with
the `CsrfToken` extractor, Python's `Depends(make_csrf_token_dependency())`:

```rust
use axum::{Router, routing::{get, post}};
use tempest_rust_sdk::api::{CsrfMiddleware, CsrfToken};

async fn login_page(csrf: CsrfToken) -> (CsrfToken, String) {
    let page: String = format!("<input type=hidden name=csrf value={}>", csrf.token());
    (csrf, page)
}

let app: Router = Router::new()
    .route("/login", get(login_page))
    .route("/admin/users", post(|| async { "created" }))
    .route("/api/items", post(|| async { "created" }))
    .layer(CsrfMiddleware::new().exclude_prefixes(["/api/"]));
```

- Without the cookie, `CsrfToken` mints a new token (32 bytes from the
  operating system, 43 URL-safe characters) and, **returned in the response
  tuple**, writes the `Set-Cookie`:
  `csrf_token=<token>; Path=/; SameSite=lax; Secure`. With the cookie, it
  returns its value and writes nothing.
- The options (`cookie_name`, `secure`, `samesite`, `max_age`) live in
  `CsrfTokenOptions`, in an `Extension` on the router; without it the
  defaults apply.
- The cookie is not `HttpOnly`: the frontend has to read the value to send
  it in the `X-CSRF-Token` header. Put nothing else in that cookie.
- Missing cookie or header (or an empty one): `403` with
  `{"detail":"CSRF token missing.","code":"CSRF_VALIDATION_FAILED","details":{}}`.
  Different values: `CSRF token mismatch.`. The comparison runs in constant
  time.
- `GET`, `HEAD`, `OPTIONS` and any other method pass straight through.
- The cookie is read as Starlette reads it (every `Cookie` header, the last
  pair wins, a quoted value is unquoted); the header, by its first value.
  `exclude_prefixes` compares by text prefix on the decoded path:
  `/webhooks` covers `/webhooks-legacy`.

!!! tip "Bearer needs no CSRF"
    The browser never attaches `Authorization: Bearer` on its own, so an API
    route with a bearer token is not exposed to CSRF. Exclude its prefix, as
    `/api/` above, and keep the guard on the routes that authenticate by
    cookie.

A contract test sends 35 requests against 3 configurations and 20 token
requests to both SDKs and compares status, `content-type`, length, body and
`Set-Cookie`.

## Honeypot

`HoneypotBanMiddleware` is Python's: it bans the IP the first time it asks
for a path only a scanner asks for (`/.env`, `/.git/config`, `/wp-admin/`,
`/phpmyadmin/`, `?-d+allow_url_include=1`...). An honest client never asks
for those, so one hit is enough.

```rust
use axum::{Router, routing::get};
use tempest_rust_sdk::api::{HoneypotBanMiddleware, MemoryBanStore};

let app: Router = Router::new()
    .route("/api/users", get(|| async { "ok" }))
    .layer(
        HoneypotBanMiddleware::new(MemoryBanStore::new())
            .trusted_ip_header("x-real-ip")
            .ban_seconds(3_600),
    );
```

- A banned IP gets `403 {"detail": "Forbidden"}` before routing,
  authentication and rate limiting. The answer does not reveal the ban, so
  the scanner does not learn to rotate. The probe that caused the ban gets
  the same answer.
- The decoded path is matched against `DEFAULT_HONEYPOT_PATTERNS`; the raw
  query against `DEFAULT_HONEYPOT_QUERY_PATTERNS`. `.well-known` is left
  out, and a backup extension (`.zip`, `.sql`) only counts at the root or
  under `/backup/`: `/storage/<bucket>/<uuid>.zip` is an honest download.
- `patterns(...)` and `query_patterns(...)` replace the lists. A pattern is
  Python `re` syntax (`\b`, `\w` and `$` with Python's meaning); write `(?i)`
  to ignore case, as the SDK's patterns do.
- The IP comes from `get_client_ip_from_scope`: the header the edge proxy
  sets (`x-real-ip`) or the connection peer. Never point it at a bare
  `X-Forwarded-For`: its left side belongs to the client.
- `exempt_paths` (equality) and `exempt_prefixes` (prefix) free the service
  that really serves something on the list. `status_code` changes the `403`.
- `BanStore` is a trait with `is_banned` and `ban`. `MemoryBanStore` fits one
  replica and tests; with several replicas, implement the trait over Redis.

!!! warning "Fails open"
    A store error becomes a `WARN` log and the request goes on: Redis being
    down does not take the API down. The probe is still refused; only the ban
    is lost.

A contract test compares the 35 pattern sources (34 for the path, 1 for the query), 112 `matches` targets, 60
requests in 3 configurations (with the bans the store received), the failing
store and `MemoryBanStore`'s expiry under a frozen clock.

## Graceful shutdown

`GracefulShutdownMiddleware` is Python's. When the orchestrator removes a
replica it sends `SIGTERM` and, after the grace period, `SIGKILL`; a request
still running is severed. While draining, the middleware answers new
requests `503` with `Retry-After`, so the load balancer stops sending
traffic, and counts the ones in flight.

```rust
use axum::{Router, routing::get};
use tempest_rust_sdk::api::{GracefulShutdownMiddleware, GracefulShutdownOptions};

let shutdown: GracefulShutdownMiddleware =
    GracefulShutdownMiddleware::new(GracefulShutdownOptions::default());
let app: Router = Router::new()
    .route("/api/items", get(|| async { "ok" }))
    .layer(shutdown.clone());

shutdown.begin_drain();
assert!(shutdown.is_draining());
```

- While draining, a new request gets `503` with
  `{"detail":"Server is shutting down."}`, `Retry-After: 5` and
  `Connection: close`. The one already running finishes normally.
- `wait_drained().await` waits for the requests in flight up to
  `drain_timeout` (30 s): `true` when all finished, `false` when the time ran
  out.
- `exempt_paths` and `exempt_prefixes` keep being served while draining.
  Usually leave them empty: the health route answering `503` is what takes
  the replica out of the load balancer.
- Keep a clone: clones share the state.

!!! warning "Drain before `SIGTERM`"
    `run_server`, like uvicorn, stops accepting connections on `SIGTERM` and
    finishes what was running. Draining there refuses nobody. Start draining
    **before**, from a signal the server does not use, sent by the
    orchestrator's pre-stop hook (`kill -USR1 1 && sleep 15`).
    The orchestrator's grace period must exceed the pre-stop `sleep`.

The `SIGUSR1` hook:

```rust
use tempest_rust_sdk::api::GracefulShutdownMiddleware;
use tokio::signal::unix::SignalKind;

fn hook(shutdown: &GracefulShutdownMiddleware) -> std::io::Result<()> {
    shutdown.install_signal_handlers(&[SignalKind::user_defined1()])
}
```

A contract test replays the Python scenario (one request held, the drain,
five new requests, the wait before and after releasing the held one) and
another does the same over a real socket.

## Starting the server

```rust
use axum::Router;
use tempest_rust_sdk::api::{ServerOptions, run_server};

async fn serve(app: Router) -> std::io::Result<()> {
    run_server(app, &ServerOptions::default()).await
}
```

`run_server` listens on `127.0.0.1:8000` by default. `0.0.0.0` only when
another machine must reach the service. On Ctrl+C or `SIGTERM`, like
uvicorn, it stops accepting connections and finishes the requests already
running. The client address reaches the app as `ConnectInfo<SocketAddr>`, the
ASGI `client`: that is what `get_client_ip_from_scope` falls back to when
there is no trusted header.

## Different from Python

| Where | Python | Rust |
| --- | --- | --- |
| `HEAD` on a `GET` route | `405`, `Allow: GET`. | axum answers the `HEAD`, as RFC 9110 asks; the `405` of another method carries `Allow: GET,HEAD`. |
| Unhandled failure | A Python exception. | A panic. The envelope is the same. |
| Language of the logged-in user | `make_locale_resolver` reads `request.state.user.locale`. | Not yet: it comes with the `auth` layer (0.2). Use `RequestLocale`. |
| Malformed JSON | `ctx.error` (and the translated message) comes from Python's `json` module: `Expecting property name enclosed in double quotes`. | It comes from `serde_json`: `key must be a string`. Position, type and shape are the same. |
| `run_server` | Takes `settings` and `reload`. | Only `host` and `port`; `settings` comes with the configuration layer, and `reload` does not exist in a compiled binary. |
| `AccessLogMiddleware`: failure | The exception class name (`"error": "RuntimeError"`). | `"panic"` for a panic; the error type name for an `Err` from the inner service. |
| `AccessLogMiddleware`: `logger_name` | The logger of the records, which `logging` routes. | The value of the `logger` key. The `tracing` target is fixed (`tempest.access`), and that is what `configure_logging` filters on. |
| `AccessLogMiddleware`: WebSocket | The `websocket` scope does not go through it. | A request with `Upgrade: websocket` produces no line. |
| `BodySizeLimitMiddleware`: streamed body over the cap | The handler reading the body gets `ClientDisconnect`, logged as an unhandled exception ([tempest-fastapi-sdk#973](https://github.com/mauriciobenjamin700/tempest-fastapi-sdk/issues/973)). | The body ends in an error and the answer becomes the `413`, with no error log. |
| `CorsLayer`: invalid regex | `re.compile` error when Starlette builds the stack. | `InvalidOriginRegex` from `CorsLayer::new`. |
| `CorsLayer`: regex engine | Python's `re`. | `fancy-regex`: look-around and backreferences alike; syntax only one of them has does not compile in the other. |
| `CorsLayer`: WebSocket | The `websocket` scope does not go through it. | The handshake with `Upgrade: websocket` passes untouched. |
| `CsrfMiddleware`: non-ASCII token | `hmac.compare_digest` raises `TypeError` on a non-ASCII `str`: `500`. | Compares the bytes: `403 CSRF token mismatch.`, or passes when equal. |
| `CsrfToken`: the `Set-Cookie` | The dependency writes it on the injected `Response`; it is lost if the handler builds its own response. | Only written when the handler returns the `CsrfToken` in the response tuple. |
| `HoneypotBanMiddleware`: `%3F` in the path | The decoded path and the query become `path?query` and are split at the first `?`: `/a%3F/.env` escapes the ban and `/foo%3F-d+x` is banned. | Path and query are matched apart: `/a%3F/.env` is banned, `/foo%3F-d+x` is not. |
| `HoneypotBanMiddleware`: unknown IP | Bans `"unknown"`: every request without an IP is banned with it. | Refuses the probe and bans nothing; logs a warning. |
| `HoneypotBanMiddleware`: patterns | Compiled `re.Pattern` objects. | Text in `re` syntax, compiled by `fancy-regex`; `İ` (U+0130) does not match `i` (Unicode simple case folding). |
| `HoneypotBanMiddleware`: WebSocket | The `websocket` scope does not go through it. | The handshake with `Upgrade: websocket` passes untouched. |
| `GracefulShutdownMiddleware` | `drain_timeout` in seconds (`float`); `install_signal_handlers` chains the previous handler. | `Duration`; `install_signal_handlers` takes the `SignalKind`s (Unix only) and has no default. |
| `RedisBanStore` | Exists (`[cache]`). | Not yet: comes with `cache` (0.3). Implement `BanStore`. |

## Not here yet

- `envelope_builder`, `redact_exception` and `include_traceback`.

## Recap

- `register_exception_handlers` inside, `RequestIdMiddleware` outside.
- A handler returns `Result<_, AppError>`; a panic becomes a 500 without
  leaking detail.
- `ValidJson` and `ValidQuery` give FastAPI's `422`, with every error.
- With a catalog, `detail` is translated by `?lang=`, `RequestLocale` or
  `Accept-Language`.
- `BodySizeLimitMiddleware` cuts a large body with a `413`.
- `CsrfMiddleware` + `CsrfToken` give the double-submit cookie;
  `HoneypotBanMiddleware` bans a scanner on its first probe;
  `GracefulShutdownMiddleware` drains before exit.
- `CorsLayer` outside everything, with `CORSMiddleware`'s answers.
- `make_health_router` gives liveness and readiness; `run_server` starts on
  `127.0.0.1:8000`.
- `AccessLogMiddleware` writes one line per request, with path and query
  redacted; `get_client_ip_from_scope` trusts a single header.
