# Alerts

When the API answers a `5xx`, someone has to know before the client
complains. The `alerts` module sends the admins an alert, once per defect
per window, without ever becoming a second error. It is the port of
`tempest_fastapi_sdk.alerts`.

Three pieces, each replaceable:

- `AlertNotifier` decides whether the alert goes out: one delivery per
  fingerprint per window, and a ceiling of deliveries per source per
  window.
- `EmailAlertChannel` delivers it as a plain-text e-mail, through any
  `AdminMailer`. Another `AlertChannel` (push, chat webhook) plugs in the
  same place.
- `static_recipients` (`ALERT_EMAILS`) or a provider of your own says who
  receives it.

The module is always compiled. The part that reads a failed request
(`server_error_alert`, `make_server_error_alert`) needs the `api` feature,
and `AlertSettings` needs the `settings` feature:

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1", features = ["api", "settings"] }
```

## The mailer

The e-mail channel does not speak SMTP: it calls an `AdminMailer`, a
one-method trait. The SDK's e-mail utility implements it; in a test, a fake
is enough:

```rust
use std::sync::{Arc, Mutex};
use tempest_rust_sdk::alerts::AdminMailer;
use tempest_rust_sdk::core::{BoxError, BoxFuture};

#[derive(Default)]
struct FakeMailer {
    sent: Mutex<Vec<(Vec<String>, String, String)>>,
}

impl AdminMailer for FakeMailer {
    fn send<'a>(&'a self, to: &'a [String], subject: &'a str, body: &'a str) -> BoxFuture<'a, Result<(), BoxError>> {
        self.sent.lock().unwrap().push((to.to_vec(), subject.to_owned(), body.to_owned()));
        Box::pin(async { Ok(()) })
    }
}
```

## First alert

Build the notifier with the channel and the recipients, and pass
`make_server_error_alert` as the `on_server_error` of
`register_exception_handlers`:

```rust
use std::sync::{Arc, Mutex};
use axum::{Router, routing::get};
use tempest_rust_sdk::alerts::{
    AdminMailer, AlertNotifier, AlertNotifierOptions, EmailAlertChannel, EmailAlertChannelOptions,
    MakeServerErrorAlertOptions, make_server_error_alert, static_recipients,
};
use tempest_rust_sdk::api::{ExceptionHandlerOptions, RequestIdMiddleware, register_exception_handlers};
use tempest_rust_sdk::core::{BoxError, BoxFuture};

# #[derive(Default)]
# struct FakeMailer {
#     sent: Mutex<Vec<(Vec<String>, String, String)>>,
# }
# impl AdminMailer for FakeMailer {
#     fn send<'a>(&'a self, to: &'a [String], subject: &'a str, body: &'a str) -> BoxFuture<'a, Result<(), BoxError>> {
#         self.sent.lock().unwrap().push((to.to_vec(), subject.to_owned(), body.to_owned()));
#         Box::pin(async { Ok(()) })
#     }
# }
let mailer: Arc<FakeMailer> = Arc::new(FakeMailer::default());
let notifier: AlertNotifier = AlertNotifier::new(
    Arc::new(EmailAlertChannel::new(mailer.clone(), EmailAlertChannelOptions::default())),
    static_recipients(&["ops@example.com"]),
    AlertNotifierOptions {
        environment: Some("production".to_owned()),
        ..AlertNotifierOptions::default()
    },
)
.unwrap();

async fn boom() -> &'static str {
    panic!("token=abc exploded")
}

let routes: Router = Router::new().route("/users/{user_id}", get(boom));
let app: Router = register_exception_handlers(
    routes,
    ExceptionHandlerOptions {
        on_server_error: Some(make_server_error_alert(notifier, MakeServerErrorAlertOptions::default())),
        ..ExceptionHandlerOptions::default()
    },
)
.layer(RequestIdMiddleware::default());
```

A `GET /users/42` that panics answers the client the usual `500` and, on a
task of its own, sends this e-mail:

```text
Subject: [ALERT] [production] 500 GET /users/{user_id}: panic

500 GET /users/{user_id}: panic

token=[REDACTED] exploded

source: api_server_error
environment: production
occurred_at: 2026-03-04T05:06:07.000890+00:00
status: 500
method: GET
route: /users/{user_id}
exception: panic
request_id: 6f1c...
fingerprint: 3d22db07e424dd5e
```

`occurred_at` and `request_id` change with every request. The fingerprint
is `fingerprint_of(&["api", "panic", "GET", "/users/{user_id}"])`.

What goes in and what stays out:

- **The route, not the path.** The alert carries the template
  `/users/{user_id}`, never `/users/42`: the concrete path holds an
  identifier (sometimes a token) and would split one defect into one
  fingerprint per id.
- **The message goes through redaction.** E-mails, `Bearer`, JWTs and
  sensitive `key=value` pairs become `[REDACTED]`. Change the policy with
  `MakeServerErrorAlertOptions::policy`.
- **Never in:** headers, query string, body and client address.
- **Plain text on purpose.** The body carries the error message; rendering
  it as HTML would turn an attacker-shaped message into markup in an
  admin's inbox.

`on_server_error` fires on the three `5xx` paths (panic, `AppError` with a
`5xx` status, bare `5xx` status) and never on a `4xx`. It runs after the
response, on a task of its own: it neither delays nor alters what the client
gets, and an `Err` from it only reaches the log.

## Only some statuses

`statuses` limits the statuses that alert. A `502` from a gateway that goes
down every night can stay out:

```rust
use std::collections::HashSet;
use tempest_rust_sdk::alerts::MakeServerErrorAlertOptions;

let options = MakeServerErrorAlertOptions {
    statuses: Some(HashSet::from([500, 503])),
    ..MakeServerErrorAlertOptions::default()
};
```

## Deduplication and ceiling

Two counters decide whether the alert goes out:

- **Per fingerprint.** The first occurrence inside `window_seconds` (15
  minutes by default) is delivered; the rest are counted and arrive as
  `suppressed` on the next delivery of the same fingerprint: "suppressed:
  37 earlier occurrence(s) of this fingerprint were not e-mailed".
- **Per source.** At most `max_per_window` (20) deliveries per window,
  across every fingerprint of the same `AlertSourceEnum`. An incident that
  takes down a hundred routes sends twenty e-mails, not a hundred. The
  ceiling is per source on purpose: the app-error endpoint is public, and a
  shared ceiling would let anyone spend the window with `fatal` reports and
  silence the next real API `5xx`.

The fingerprint of a `5xx` is error kind + method + route template: the
same bug on the same route deduplicates; the same error on another route is
another alert.

The counters live in a `ThrottleBackend`. The default is in memory, which
counts **per process**: with several workers, each delivers its own first
occurrence. Pass a shared backend in `AlertNotifierOptions::backend` to
share the counters. When that backend fails, the notifier counts in its own
memory instead of losing the alert or sending one e-mail per error: the
moment Redis goes down is the moment every request fails.

Nothing in the notifier fails outward. `notify` returns `true` when the
channel accepted the alert and `false` when it was disabled, deduplicated,
had no recipient, or something failed (logged on the `tempest.alerts`
target).

## An alert of your own

A failure the SDK does not see (a task, a queue consumer) builds its own
`AlertSchema`. `dispatch` schedules the delivery without waiting; `drain`
waits for the pending ones, in a test or at shutdown:

```rust
use std::sync::{Arc, Mutex};
use tempest_rust_sdk::alerts::{
    AlertChannel, AlertNotifier, AlertNotifierOptions, AlertSchema, AlertSourceEnum, fingerprint_of,
    static_recipients,
};
use tempest_rust_sdk::core::{BoxError, BoxFuture};

#[derive(Default)]
struct Keep(Mutex<Vec<AlertSchema>>);

impl AlertChannel for Keep {
    fn send<'a>(&'a self, alert: &'a AlertSchema, _recipients: &'a [String]) -> BoxFuture<'a, Result<(), BoxError>> {
        self.0.lock().unwrap().push(alert.clone());
        Box::pin(async { Ok(()) })
    }
}

# tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
let channel: Arc<Keep> = Arc::new(Keep::default());
let notifier = AlertNotifier::new(
    channel.clone(),
    static_recipients(&["ops@example.com"]),
    AlertNotifierOptions::default(),
)
.unwrap();
let mut alert = AlertSchema::new(
    AlertSourceEnum::ApiServerError,
    fingerprint_of(&["import", "nightly"]),
    "Nightly import failed",
    "3 files rejected",
)
.unwrap();
alert.details.insert("job".to_owned(), "nightly-import".to_owned());
notifier.dispatch(alert.clone()).unwrap();
notifier.dispatch(alert).unwrap();
notifier.drain().await;
assert_eq!(channel.0.lock().unwrap().len(), 1);
# });
```

## Configuration

`AlertSettings` is the settings fragment of the alerts:

| Variable | Default | What |
| --- | --- | --- |
| `ALERT_ENABLED` | `false` | Turns the alerts on. |
| `ALERT_EMAILS` | `[]` | Recipients, as JSON (`'["ops@example.com"]'`). |
| `ALERT_WINDOW_SECONDS` | `900` | Silence window per fingerprint (`> 0`). |
| `ALERT_MAX_PER_WINDOW` | `20` | Ceiling per window, per source (`>= 1`). |
| `ALERT_SUBJECT_PREFIX` | `[ALERT]` | Start of every subject, for mail filters. |
| `ALERT_APP_MIN_SEVERITY` | `fatal` | Lowest app-report severity that alerts. |

`alert_kwargs()` and `email_alert_kwargs()` carry the values to the
notifier and channel options; fill the rest with struct update syntax:

```rust
use std::sync::Arc;
use tempest_rust_sdk::alerts::{
    AdminMailer, AlertNotifier, AlertNotifierOptions, EmailAlertChannel, static_recipients,
};
use tempest_rust_sdk::core::{BoxError, BoxFuture};
use tempest_rust_sdk::settings::{AlertSettings, BaseAppSettings, SettingsSources};

struct Discard;

impl AdminMailer for Discard {
    fn send<'a>(&'a self, _to: &'a [String], _subject: &'a str, _body: &'a str) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async { Ok(()) })
    }
}

let settings: AlertSettings = AlertSettings::load_from(
    SettingsSources::new()
        .with_env("ALERT_ENABLED", "true")
        .with_env("ALERT_EMAILS", r#"["ops@example.com"]"#),
)
.unwrap();
let notifier = AlertNotifier::new(
    Arc::new(EmailAlertChannel::new(Arc::new(Discard), settings.email_alert_kwargs().into())),
    static_recipients(&settings.alert_emails),
    AlertNotifierOptions {
        environment: Some("production".to_owned()),
        ..settings.alert_kwargs().into()
    },
)
.unwrap();
assert!(notifier.enabled());
```

With `ALERT_ENABLED` off, `disabled_integrations()` lists `"alerts"`.

## Sentry

`make_sentry_before_send` lives in `core` and is covered on the
[Core](core.md#sentry) page: it hides credentials **by value** in every
event sent to Sentry.

## Different from Python

| Where | Python | Rust |
| --- | --- | --- |
| Error `kind` (`exception` and fingerprint) | The dotted name of the exception class (`app.errors.PaymentError`). | Rust has no exception class: `"panic"` for a panic, the `code` of an `AppError`, `"HTTPException"` for a bare `5xx` status. The message follows Python's `str(exc)` (`"502: Gateway down"`). |
| Alert `traceback` | Up to 20 `file:line in function` frames (`frames_of`). | Empty: a panic carries no usable backtrace. `frames_of` and `ALERT_TRACEBACK_MAX_FRAMES` do not exist. |
| `redact_exception` | Replaces a database error's text before the message is read. | Does not exist: the `AppError` the handler sees already is the public message. |
| `on_server_error` | Receives `(request, exc)`. | Receives a `ServerError`: method, path, route template, status, kind, message and request id. |
| `dispatch` outside a loop | `RuntimeError`. | `Err(TryCurrentError)`. |
| Negative `window_seconds` | `ValueError`. | The type is `u64`: it does not compile. |

## Not here yet

- `app_error_alert` and `ALERT_APP_MIN_SEVERITY` in use: they come with
  `app_errors`.
- `admin_recipients`, which reads the active admins from the user table: it
  comes with the user model.
- The concrete `EmailUtils` (SMTP) that implements `AdminMailer`.

## Recap

- `AlertNotifier` + `EmailAlertChannel` + `static_recipients`, and
  `make_server_error_alert` as `on_server_error`.
- One alert per fingerprint per window; repeats arrive as `suppressed`; a
  ceiling per source.
- The route goes as a template and the message goes through redaction.
- A shared backend for several workers; if it goes down, counting falls
  back to memory.
- `AlertSettings` brings `ALERT_*` from the `.env`.
