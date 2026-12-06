# Operations: checks, metrics and logs

Three pieces to run a service in production, ported from
`tempest_fastapi_sdk` 0.385.0:

- **system checks** (`tempest_rust_sdk::checks`): Django-style configuration
  validation at boot;
- **Prometheus metrics** (`/metrics`, feature `prometheus`): count, latency
  and in-flight requests per route, plus your own domain metrics;
- **logs router** (`/logs`, feature `api`): paginated reading and clearing
  of the JSON files `configure_logging` writes.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["api", "prometheus", "settings"] }
```

The checks need no feature, as in Python; reading a settings struct needs
`settings`. `/health` exists since 0.1 (`make_health_router`, on the
[API](api.md) page).

## System checks

A check takes the context (usually the settings) and returns messages with a
level, text, hint and stable id. `default_registry()` holds Python's five
checks: empty, short or still-default secrets (`security.W001`, `W002`,
`W004`), debug on (`deployment.I001`), CORS `*` with credentials
(`security.W003`), SQLite with debug off (`database.W001`) and a `0.0.0.0`
bind (`deployment.I002`).

Call `run_system_checks` at boot: it fails when a message reaches
`fail_level` (`Error` by default); warnings do not block.

```rust
use tempest_rust_sdk::checks::{CheckContext, CheckLevelEnum, RunSystemChecksOptions, run_system_checks};
use tempest_rust_sdk::settings::{BaseAppSettings, JwtSettings, ServerSettings, Settings, SettingsSources};

#[derive(Debug, Settings)]
struct AppSettings {
    #[settings(flatten)]
    server: ServerSettings,
    #[settings(flatten)]
    jwt: JwtSettings,
}

let settings: AppSettings = AppSettings::load_from(SettingsSources::new()).unwrap();
let messages = run_system_checks(Some(&settings as &dyn CheckContext), RunSystemChecksOptions::default())
    .expect("warnings only: boot goes on");
assert_eq!(messages[0].id.as_deref(), Some("security.W004"));

let failure = run_system_checks(
    Some(&settings as &dyn CheckContext),
    RunSystemChecksOptions { fail_level: CheckLevelEnum::Warning, ..RunSystemChecksOptions::default() },
)
.unwrap_err();
assert!(failure.to_string().starts_with("System checks failed:\nWARNING: (security.W004) JWT_SECRET"));
```

The context is the `CheckContext` trait: `attribute(name)` is Python's
`getattr` and `declared_default(name)` the default the fragment declares.
Every settings struct implements it; so does a JSON object
(`serde_json::Map`), a test's `SimpleNamespace`.

Your own check goes into a registry with tags, and a run filters by them:

```rust
use tempest_rust_sdk::checks::{CheckMessageOptions, CheckRegistry, error};

let registry = CheckRegistry::new();
registry.register(
    |_context| vec![error("Queue has no consumer.", CheckMessageOptions { id: Some("queue.E001".to_owned()), ..CheckMessageOptions::default() })],
    &["queue"],
);
assert_eq!(registry.run(None, Some(&["queue"])).len(), 1);
assert!(registry.run(None, Some(&[])).is_empty());
```

| Python | Rust |
| --- | --- |
| `@check("tag")` | `register_check(fn, &["tag"])` |
| `run_checks(ctx, tags=..., registry=...)` | `run_checks(ctx, RunChecksOptions { tags, registry })` |
| `run_system_checks(ctx, fail_level=...)` | `run_system_checks(ctx, RunSystemChecksOptions { .. })?` |
| `warning(msg, hint=..., id=...)` | `warning(msg, CheckMessageOptions { hint, id })` |

## Prometheus metrics

`PrometheusMiddleware` declares three series on the shared registry:
`http_requests_total{method, path, status}`,
`http_request_duration_seconds{method, path}` and
`http_requests_in_progress{method}`. `path` is the route template
(`/orders/{order_id}`); a request that matched no route is `<unmatched>`,
and a method outside RFC 9110 is `OTHER`. Apply it with `Router::layer`
after the routes: that is how the layer sees the `MatchedPath`.

```rust
use axum::{Router, routing::get};
use tempest_rust_sdk::api::{
    BusinessMetrics, BusinessMetricsOptions, PrometheusMiddleware, PrometheusMiddlewareOptions,
    PrometheusRouterOptions, TokenAuth, TokenOptions, make_prometheus_registry, make_prometheus_router,
};

let registry = make_prometheus_registry();
let shop = BusinessMetrics::new(&registry, BusinessMetricsOptions { namespace: "shop".to_owned() });
let orders = shop.counter("orders_total", "Orders placed", &["status"]).unwrap();
orders.labels(&["paid"]).unwrap().inc(1.0).unwrap();

let scrape = TokenAuth::new("scrape-secret", TokenOptions::default()).unwrap();
let app: Router = Router::new()
    .route("/orders/{order_id}", get(|| async { "ok" }))
    .merge(make_prometheus_router(registry.clone(), &PrometheusRouterOptions::default()).route_layer(scrape))
    .layer(PrometheusMiddleware::new(&registry, PrometheusMiddlewareOptions::default()).unwrap());

assert!(registry.generate_latest().contains("shop_orders_total{status=\"paid\"} 1.0\n"));
```

!!! warning "`/metrics` starts open"
    As in Python, the router has no gate of its own, and the labels reveal
    the route structure. Put a `TokenAuth` (or your own auth) on it with
    `route_layer`, as above.

The exposition format is `prometheus_client`'s byte for byte: the `_created`
series of counters and histograms, floats in Python's `repr` (`1.0`,
`1.7650656e+09`), label and HELP escaping. The `_created` clock is
injectable (`CollectorRegistry::with_clock`), and so is the latency one
(`PrometheusMiddlewareOptions::clock`).

## Logs router

`make_logs_router` serves `GET /logs` (a page of records, newest first, with
`source`, `q`, `start`, `end`, `page` and `page_size`) and `DELETE /logs`
(truncates the files; `delete_backups=true` also deletes the rotated
backups). Both sit behind the same gate: the secret in `X-Token`, your
`dependencies`, or both added up. With neither, construction fails unless
`allow_unauthenticated` is set.

```rust
use tempest_rust_sdk::api::{LogsRouterOptions, make_logs_router, route_dependency};
use tempest_rust_sdk::ForbiddenException;

let admin_only = route_dependency(|parts| {
    let admin: bool = parts.headers.get("x-role").is_some_and(|role| role == "admin");
    async move { if admin { Ok(()) } else { Err(ForbiddenException::default().into()) } }
});
let logs = make_logs_router(LogsRouterOptions {
    token_secret: "ops-secret".to_owned(),
    dependencies: vec![admin_only],
    ..LogsRouterOptions::default()
})
.unwrap();
# let _ = logs;

let refused = make_logs_router(LogsRouterOptions::default()).unwrap_err();
assert!(refused.to_string().starts_with("make_logs_router() needs a non-empty token_secret"));
```

The reading comes from public functions (`read_log_entries`,
`clear_log_files`, `resolve_log_files`, `rotated_log_files`,
`render_entries_markdown`, `render_entries_json`), for whoever needs another
response contract. Each level file is read with its backups (`info.log.1`,
`info.log.2026-10-20`), at most `max_records_per_file` records (20,000 by
default) across them: a multi-gigabyte directory never goes into memory
whole.

## Differences from Python

- A record that does not fit `LogEntrySchema` (no `logger`, a `level` that is
  not text), an offset-free timestamp under a date filter and a line that is
  not UTF-8 are skipped; in Python each one turns the page into a `500`.
- `/metrics` behind `TokenAuth` answers with `Cache-Control: no-store`; in
  Python the header `make_token_dependency` sets is lost.
- `BusinessMetrics` refuses a name already used by another metric type;
  Python hands back the wrong metric.
