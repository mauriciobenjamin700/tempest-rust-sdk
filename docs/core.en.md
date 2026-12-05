# Core: logging, redaction and request id

The `core` module is always compiled, with no feature, just as the Python
`core` package is always installed. It brings four things:

- **JSON logging** on `tracing`, with the same line as the Python
  `JSONFormatter`: same keys, same order, same timestamp, same separators;
- **redaction** of e-mails, tokens, JWTs and URL credentials before they
  reach the log;
- the **request id** of the running request, which every log line carries;
- the **Sentry** `before_send`, which hides credentials by value.

A contract test compares each line with the one Python writes, byte for
byte.

## First log

Call `configure_logging` once, at the start of `main`, and use the `tracing`
macros as usual:

```rust
use tempest_rust_sdk::core::{LoggingOptions, configure_logging};

configure_logging(LoggingOptions {
    file_output: false,
    ..LoggingOptions::default()
})
.unwrap();

tracing::info!(order_id = 7, "Order created");
```

The stdout output:

```json
{"timestamp": "2026-12-05T20:09:57.280555Z", "level": "INFO", "logger": "my_service", "message": "Order created", "order_id": 7}
```

- `logger` is the event's *target*: the module path, or whatever you pass in
  `target: "..."`.
- Each event field (`order_id = 7`) becomes a top-level JSON key, like
  Python's `extra=`.
- The separators are those of Python's `json.dumps` (`", "` and `": "`),
  and a float is written as Python's `repr` (`1e-05`, `2.0`).

!!! info "Same defaults as Python"
    Without `file_output: false`, the call also writes to `logs/`: one file
    per level (`debug.log` … `critical.log`, each with only its own level)
    and `500.log` with only the failures the 500 handler marks with the
    `http_500` field. Files rotate every ~10 MB and keep 5 copies
    (`DEFAULT_LOG_MAX_BYTES`, `DEFAULT_LOG_BACKUP_COUNT`), by the same rule
    as `RotatingFileHandler`.

### The options

`LoggingOptions` has the same names as the Python kwargs:

| Field | Default | What it does |
| --- | --- | --- |
| `level` | `LogLevel::Info` | Minimum level. |
| `json_output` | `true` | `false` switches stdout to `"<time> <LEVEL> <logger> <message>"`. Files stay JSON. |
| `logger_name` | `None` | Configures only the events of that target and its children (`name.child`, `name::child`). |
| `log_dir` | `Some("logs")` | Where the files go. |
| `stdout` / `file_output` | `true` / `true` | Both off is an error: the service would be blind. |
| `max_bytes` / `backup_count` | `10_000_000` / `5` | Size rotation; `max_bytes: 0` turns it off. |
| `rotate_when` / `rotate_interval` | `None` / `1` | Time rotation, instead of size. |
| `redact` | `None` | A `RedactionPolicy` applied to every event. |

Calling it again for the same `logger_name` **replaces** the previous setup
and closes its files. `configure_root_once` only configures the first time;
`reinitialize_logging` clears that latch.

!!! warning "A folder that will not open does not stop the boot"
    If `log_dir` cannot be created (read-only disk, hardened container), the
    files are skipped, a warning goes to stdout and the service carries on.
    That is the Python behavior.

## The request id on every line

Inside a request that went through
[`RequestIdMiddleware`](api.md#request-id), every line gets `request_id`
right after `message`, without you passing anything. Outside the
middleware, use `with_request_id`:

```rust
use tempest_rust_sdk::core::{get_request_id, with_request_id};

# tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
let id: Option<String> = with_request_id("req-42".to_owned(), async {
    tracing::info!("inside the scope");
    get_request_id()
})
.await;
assert_eq!(id.as_deref(), Some("req-42"));
# });
```

!!! tip "A new task does not inherit the id"
    The id lives in a tokio task-local. A `tokio::spawn` starts without it:
    wrap the spawned future in `with_request_id`.

## Hiding secrets

A service that handles personal data cannot leave e-mails, tokens or
verification codes in the log, including in logs it did not write. Turn on
redaction with the default policy:

```rust
use tempest_rust_sdk::core::{LoggingOptions, RedactionPolicy, configure_logging};

configure_logging(LoggingOptions {
    file_output: false,
    redact: Some(RedactionPolicy::default()),
    ..LoggingOptions::default()
})
.unwrap();

tracing::info!(password = "hunter2", "Login from a@b.com");
```

```json
{"timestamp": "...", "level": "INFO", "logger": "my_service", "message": "Login from [REDACTED]", "password": "[REDACTED]"}
```

The policy does two things together:

- **Sensitive keys.** A field whose name, lowercased and with `-` turned
  into `_`, *contains* a fragment of `DEFAULT_REDACT_KEYS` (`password`,
  `token`, `secret`, `authorization`, `email`…) has its whole value
  replaced. The same keys apply to free text: `password=hunter2` becomes
  `password=[REDACTED]`.
- **Text patterns.** JWTs, `Bearer <credential>`, e-mails and the token of
  the SDK's capability routes (`/password-reset/<token>`) vanish from any
  string.

### Fitting your domain

```rust
use fancy_regex::Regex;
use tempest_rust_sdk::core::{RedactionPolicy, RedactionPolicyOptions};

let policy: RedactionPolicy = RedactionPolicy::new(RedactionPolicyOptions {
    extra_keys: vec!["cpf".to_owned()],
    exact_keys: vec!["code".to_owned()],
    extra_patterns: vec![Regex::new(r"\d{3}\.\d{3}\.\d{3}-\d{2}").unwrap()],
    ..RedactionPolicyOptions::default()
});

assert_eq!(policy.redact_text("cpf 123.456.789-01"), "cpf [REDACTED]");
assert_eq!(policy.redact_text("code=9 status_code=200"), "code=[REDACTED] status_code=200");
```

- `extra_keys` and `extra_patterns` **add** to the defaults; `keys` and
  `patterns` replace them.
- `exact_keys` compares by equality: `code` hides `code` but not
  `status_code`. Use it for a short name a fragment would over-match.
- Patterns are `fancy_regex::Regex` (the crate is re-exported as
  `tempest_rust_sdk::core::fancy_regex`), so they accept *lookaround* like
  Python's `re`.

### Outside the log

The policy also works on a payload about to leave the process:

```rust
use serde_json::{Value, json};
use tempest_rust_sdk::core::RedactionPolicy;

let policy: RedactionPolicy = RedactionPolicy::default();
let event: Value = json!({"user": {"email": "a@b.com", "id": 1}});
assert_eq!(policy.redact_value(&event), json!({"user": {"email": "[REDACTED]", "id": 1}}));

let mut payload: Value = json!({"headers": {"Authorization": "Bearer abc"}});
policy.redact_in_place(&mut payload);
assert_eq!(payload, json!({"headers": {"Authorization": "[REDACTED]"}}));
```

`redact_value` returns a copy and, below eight levels, redacts the rest as
text. `redact_in_place` changes the value and has no depth limit.

### Capability URLs

`redact_capability_url` hides only what the SDK itself puts in a URL: the
token of `/activate/{token}`, `/password-reset/{token}`,
`/email-change/{token}` and `/email-verify/{token}`, and the value of
`signature=` and `*token=` in the query.

```rust
use tempest_rust_sdk::core::{RedactCapabilityUrlOptions, redact_capability_url};

let options: RedactCapabilityUrlOptions = RedactCapabilityUrlOptions::default();
assert_eq!(redact_capability_url("/auth/password-reset/abc123", &options), "/auth/password-reset/[REDACTED]");
assert_eq!(redact_capability_url("/auth/password-reset/request", &options), "/auth/password-reset/request");
assert_eq!(redact_capability_url("expires=60&signature=deadbeef", &options), "expires=60&signature=[REDACTED]");
```

[`AccessLogMiddleware`](api.md#access-log) applies this function to the
path and query of every request.

## Using only the formatter

`JsonFormatter` also works without `configure_logging`, as a
`tracing_subscriber` layer, for whoever builds their own subscriber:

```rust
use tracing_subscriber::Registry;
use tracing_subscriber::layer::SubscriberExt;
use tempest_rust_sdk::core::{JsonFormatter, RedactionFilter};

let layer = JsonFormatter::with_redaction(RedactionFilter::default()).layer(std::io::stdout);
let subscriber = Registry::default().with(layer);
tracing::subscriber::with_default(subscriber, || {
    tracing::warn!(token = "abc", "Careful");
});
```

## Per-layer timing

`Timed` is Python's `@timed`: it measures one operation of a layer, adds the
duration to the request's accumulator and logs
`"<layer>.<op> <outcome> <ms>ms"` with the fields `layer`, `op`,
`duration_ms` (3 places), `outcome` (`"ok"` or `"error"`) and, on error,
`error` with the error type's name. A success below `threshold_ms` is added
but not logged; an error always is.

```rust
use tempest_rust_sdk::core::{Timed, with_layer_timings};

# tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
let service: Timed = Timed::new("service").unwrap().threshold_ms(5.0).unwrap();
let ((), timings) = with_layer_timings(async {
    let total: Result<u64, std::io::Error> = service.run("count", async { Ok(3) }).await;
    assert_eq!(total.unwrap(), 3);
})
.await;
assert_eq!(timings[0].0, "service");
# });
```

With the `otel` feature, each `run` also opens an OpenTelemetry span
`"<layer>.<op>"`, and the log line carries its `trace_id` and `span_id`: see
[Tracing](otel.md).

With `AccessLogOptions { include_layer_timings: true, .. }`, the access log
binds the accumulator per request and adds
`"layers": {"service_ms": 2.5, "repository_ms": 0.375}` to the line. A
contract test compares the lines with Python's, with the clock fixed on both
sides.

!!! tip "Nested JSON field"
    A `tracing` field is a scalar. A `<key>_json` field holding a valid JSON
    document is written nested under `<key>`: that is how `layers` reaches
    the JSON. Use the same suffix for a structured `extra=` of your own.

## Time-based rotation

`rotate_when` swaps size rotation for time rotation, like Python's
`TimedRotatingFileHandler` with `utc=True`: `S`, `M`, `H`, `D`,
`midnight` or `W0`–`W6` (`W0` is Monday), in any case, every
`rotate_interval` units. The rotated file carries the start of the interval
in its name (`info.log.2026-12-05`) and only the `backup_count` newest stay.

```rust
use tempest_rust_sdk::core::{LoggingOptions, validate_rotate_when};

let options: LoggingOptions = LoggingOptions {
    rotate_when: Some("midnight".to_owned()),
    rotate_interval: 1,
    ..LoggingOptions::default()
};
assert_eq!(options.max_bytes, 10_000_000);
assert!(validate_rotate_when("w7").is_err());
```

A value outside the list makes `configure_logging` return
`LoggingConfigError::InvalidRotateWhen` before any file is opened. A
contract test rotates the files with a fixed clock and compares names and
content with what Python leaves on disk, across ten scenarios.

## Sentry

Sentry's scrubber hides a value by the **name of its key**. A credential
with no key of its own passes: with frame variables on, a request's headers
show up in `vars` as a list of pairs, and the token reaches Sentry in clear
text. `make_sentry_before_send` builds a `before_send` that runs a
`RedactionPolicy` over **every string** of the event, at any depth, without
changing the event's shape:

```rust
use serde_json::{Value, json};
use tempest_rust_sdk::core::{SENTRY_FILTERED, make_sentry_before_send};

let before_send = make_sentry_before_send(None);
let event: Value = before_send.call(json!({
    "message": "Authorization: Bearer abc123",
    "exception": {"values": [{"stacktrace": {"frames": [{"vars": {
        "headers": [["b'authorization'", "b'Bearer eyJ0eXAi.eyJzdWIi.c2ln'"]],
        "token": "abc",
    }}]}}]},
    "_meta": {"token": {"": {"rem": [["!limit", "x"]]}}},
}));
assert_eq!(event["message"], "Authorization: [Filtered]");
let vars: &Value = &event["exception"]["values"][0]["stacktrace"]["frames"][0]["vars"];
assert_eq!(vars["headers"][0][1], "b'Bearer [Filtered]'");
assert_eq!(vars["token"], SENTRY_FILTERED);
assert_eq!(event["_meta"]["token"][""]["rem"][0][0], "!limit");
```

- The default is the default policy (e-mail, `Bearer`, JWT, capability
  URLs) plus `SECRET_KEY_PATTERN` (`sk_live_...`), written as `[Filtered]`,
  the text Sentry's scrubber writes. Pass `Some(policy)` to replace it.
- The top-level `_meta` (the Sentry SDK's annotations) is left alone and
  goes back last, as in Python.
- `call` takes and returns the event as JSON. For a `serde` type, such as
  the `sentry` crate's `Event`, use `redact`, which serializes, redacts and
  reads it back; in `before_send`, drop the event when it fails rather than
  send it unredacted: `before_send.redact(event).ok()`.

The crate does not depend on `sentry`, as Python does not import
`sentry_sdk`: the callback only needs the event's shape. A contract test
compares eleven events, key order included, with Python's output.

`AppErrorSeverityEnum` (`info` < `warning` < `error` < `fatal`) and the
`DEFAULT_ALERT_*` defaults also live in `core`; the [Alerts](alerts.md) page
uses them.

## Different from Python

| Where | Python | Rust |
| --- | --- | --- |
| Levels | `CRITICAL`; no `TRACE`. | `tracing` has no `CRITICAL` and has `TRACE`. `WARN` is written `"WARNING"`, `TRACE` as `"TRACE"`; `LogLevel::Critical` exists for a hand-built `LogRecord`. |
| Redaction `replacement` | Goes through `re.sub` as a template: `\o` crashes the call and `\n` becomes a line break in part of the text. | Literal: `$` and `\` mean nothing. |
| `set_request_id` / `clear_request_id` | Set and reset a `ContextVar`. | `with_request_id(id, future)`: a task-local only exists in a scope. |
| `\w`, `\s` and `\b` in patterns | Python's `re` ones. | The SDK's patterns spell Python's classes out (letter, number or `_`; Unicode space plus `\x1c`–`\x1f`). In a pattern of yours, `fancy-regex`'s classes apply. |
| A pattern that blows the backtracking budget | Hangs the thread. | `fancy-regex` gives up, and the whole text becomes `[REDACTED]`. |
| `@timed` / `instrument_layer` | Function and class decorator (wraps every public method, inherited ones too). | `Timed::run` around each future; Rust has no class decorator. The OpenTelemetry span comes with the `otel` feature ([Tracing](otel.md)); the error needs `Display`. |
| `error` of `@timed` | The exception class name. | The `Err` type's name. |
| `make_sentry_before_send` | Generic over any `Mapping`; `tuple`, `set` and `bytes` keep their type. | Takes a `serde_json::Value`; `redact` covers any `serde` type through JSON. |

## Not here yet

- The `exception` key with the traceback: it comes with the operations
  layer (0.5). The OpenTelemetry `trace_id` / `span_id` already come with the
  `otel` feature ([Tracing](otel.md)).
- `enums`, `docs_locale` and `typed`.

## Recap

- `configure_logging(LoggingOptions::default())` at the start of `main`:
  JSON on stdout, one file per level, `500.log` and rotation.
- An event field becomes a JSON key; `request_id` comes in by itself inside
  a request.
- `Timed` measures a layer; `include_layer_timings` puts the summary in the
  access log.
- `redact: Some(RedactionPolicy::default())` hides e-mails, tokens, JWTs and
  sensitive keys from every line.
- `RedactionPolicy` also redacts a `serde_json::Value` outside the log.
