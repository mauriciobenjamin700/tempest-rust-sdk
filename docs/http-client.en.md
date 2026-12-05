# HTTP client

`HttpClient` calls other services with retries, a per-host circuit breaker
and the current request's id in a header. It is the port of
`tempest-fastapi-sdk`'s `HTTPClient`, on `reqwest` with `rustls`. The retry
policy (`RetryPolicy`, `async_retry`) and the egress guard (`EgressGuard`,
`is_public_address`) come with it.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["http"] }
```

The `http` feature is Python's `[http]` extra. The `retry` module needs no
feature: in Python it needs no extra either.

## First call

The client is cheap to clone: clones share the connection pool and the
breakers. Build one at startup and keep it in the application state.

```rust,no_run
use tempest_rust_sdk::http_client::{HttpClient, HttpClientOptions, RequestOptions};

# #[tokio::main(flavor = "current_thread")]
# async fn main() -> Result<(), Box<dyn std::error::Error>> {
let client: HttpClient = HttpClient::new(HttpClientOptions {
    base_url: "https://api.example.com/v1".to_owned(),
    timeout: 5.0,
    default_headers: vec![("Authorization".to_owned(), "Bearer abc".to_owned())],
    ..HttpClientOptions::default()
})?;

let response = client.get("/users/me", RequestOptions::default()).await?;
if response.is_success() {
    let me: serde_json::Value = response.json()?;
    println!("{me}");
}
# Ok(())
# }
```

Any status comes back as a response: the `404` is yours to handle. The
client only returns `Err` when there was no response (connection refused,
timeout), when the host's breaker is open, or when the URL is unusable.

A relative path joins the `base_url` as in `httpx`: the base path always
ends in `/`, and the relative one loses its leading slash. With base
`https://api.example.com/v1`, both `"/users"` and `"users"` go to
`https://api.example.com/v1/users`.

## Body, query and headers

`RequestOptions` gathers what `httpx` takes as keywords:

```rust,no_run
use serde_json::json;
use tempest_rust_sdk::http_client::{FilePart, HttpClient, HttpClientOptions, RequestBody, RequestOptions};

# #[tokio::main(flavor = "current_thread")]
# async fn main() -> Result<(), Box<dyn std::error::Error>> {
let client: HttpClient = HttpClient::new(HttpClientOptions::default())?;

client
    .post(
        "https://api.example.com/orders",
        RequestOptions {
            body: Some(RequestBody::Json(json!({"sku": "A-1", "qty": 2}))),
            headers: vec![("Idempotency-Key".to_owned(), "k-1".to_owned())],
            ..RequestOptions::default()
        },
    )
    .await?;

client
    .get(
        "https://api.example.com/search",
        RequestOptions {
            params: Some(vec![("q".to_owned(), "café com leite".to_owned())]),
            timeout: Some(2.0),
            ..RequestOptions::default()
        },
    )
    .await?;

client
    .post(
        "https://api.example.com/upload",
        RequestOptions {
            body: Some(RequestBody::Multipart {
                data: vec![("title".to_owned(), "Report".to_owned())],
                files: vec![("file".to_owned(), FilePart::new("q1.pdf", b"%PDF-1.4".to_vec()))],
            }),
            ..RequestOptions::default()
        },
    )
    .await?;
# Ok(())
# }
```

| Python | Rust |
| --- | --- |
| `json=` | `RequestBody::Json`: compact JSON, non-ASCII kept, `application/json` |
| `data=` | `RequestBody::Form`: `application/x-www-form-urlencoded` |
| `data=` + `files=` | `RequestBody::Multipart`: each file's type comes from its extension |
| `content=` | `RequestBody::Content` (`Bytes`, or `Stream` for a body read once) |
| `params=` | `params`: **replaces** the URL's own query, as in `httpx` 0.28 |
| `timeout=` | `timeout`, in seconds |

!!! warning "`params` replaces the whole query"
    `client.get("/search?page=2", RequestOptions { params: Some(vec![...]), .. })`
    sends only the `params`: `page=2` is gone. That is what `httpx` 0.28
    does, and the contract pins it. Put everything in `params`, or
    everything in the URL.

## Retry and backoff

`RetryPolicy` says how many tries and how long to wait between them:
`backoff_initial_seconds * 2 ** (attempt - 1)`, capped at
`backoff_max_seconds`.

```rust
use std::num::NonZeroU32;
use tempest_rust_sdk::retry::RetryPolicy;

let policy: RetryPolicy = RetryPolicy::default();
assert_eq!(policy.max_attempts, NonZeroU32::new(3).unwrap());
let waits: Vec<f64> = (1..=6).map(|attempt| policy.sleep_for(attempt)).collect();
assert_eq!(waits, [0.5, 1.0, 2.0, 4.0, 8.0, 8.0]);
assert!(policy.retries_status(503));
assert!(!policy.retries_status(404));
```

The client tries again when:

- the connection did not open (`HttpClientError::Connect`);
- the response did not arrive within `timeout`
  (`HttpClientError::ReadTimeout`), while `retry_on_read_timeout` is on;
- the status is in `retry_statuses` (`429`, `500`, `502`, `503`, `504` by
  default). On the last attempt, the response with that status comes back
  as a response.

Another `4xx` is never retried. A `RequestContent::Stream` body is sent
once: a retry would send a drained body. `Retry-After` is not read; the
policy decides, as in Python.

`async_retry` applies the same curve to any async operation. You decide
what is transient:

```rust
use std::num::NonZeroU32;
use tempest_rust_sdk::retry::{AsyncRetryOptions, RetryPolicy, async_retry};

# tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap().block_on(async {
let policy: RetryPolicy = RetryPolicy {
    max_attempts: NonZeroU32::new(4).unwrap(),
    backoff_initial_seconds: 0.001,
    ..RetryPolicy::default()
};
let mut calls: u32 = 0;
let connected: Result<&str, std::io::Error> = async_retry(
    &policy,
    |error: &std::io::Error| error.kind() == std::io::ErrorKind::ConnectionRefused,
    &AsyncRetryOptions::named("broker"),
    || {
        calls += 1;
        let attempt: u32 = calls;
        async move {
            if attempt < 3 {
                Err(std::io::ErrorKind::ConnectionRefused.into())
            } else {
                Ok("up")
            }
        }
    },
)
.await;
assert_eq!(connected.unwrap(), "up");
assert_eq!(calls, 3);
# });
```

Each retry logs a `WARNING`
(`async_retry: broker failed on attempt 1/4 (...); retrying in 0.00s`) and
giving up an `ERROR`, Python's lines. The error returned is the last one,
not a wrapper.

!!! tip "Test without waiting"
    `HttpClientOptions::sleep` and `AsyncRetryOptions::sleep` take the
    backoff sleep, and `HttpClientOptions::clock` the breaker's clock. In a
    test, inject a sleep that only records the requested delay: the SDK's
    contract runs that way, without waiting for any backoff.

## Circuit breaker

Every host has a breaker. After `failure_threshold` failed calls in a row
(`5` by default) it opens and refuses calls to that host for
`recovery_seconds` (`30` by default) with `HttpClientError::CircuitOpen`,
without touching the network. Once that time has passed, the next call goes
through (half-open): a success closes the circuit and resets the count; a
failure opens it again at once.

A call counts as failed when it ended without a response, or with a status
of `retry_statuses` once the attempts ran out. `404` and other `4xx` do not
count: the host answered. `failure_threshold: 0` turns the breaker off.

```rust,no_run
use tempest_rust_sdk::http_client::{HttpClient, HttpClientError, HttpClientOptions, RequestOptions};

# #[tokio::main(flavor = "current_thread")]
# async fn main() -> Result<(), Box<dyn std::error::Error>> {
let client: HttpClient = HttpClient::new(HttpClientOptions {
    failure_threshold: 3,
    recovery_seconds: 10.0,
    ..HttpClientOptions::default()
})?;
match client.get("https://flaky.example.com/", RequestOptions::default()).await {
    Err(HttpClientError::CircuitOpen(open)) => eprintln!("{open}"),
    Err(other) => eprintln!("failed: {other}"),
    Ok(response) => println!("{}", response.status),
}
# Ok(())
# }
```

## Request id

Inside `with_request_id` (the `api` feature's `RequestIdMiddleware` does it
per request), every call carries the id in `X-Request-ID`, so the called
service's log lines match yours. A header set on the call wins;
`propagate_request_id: false` turns it off; `request_id_header` renames it.

## Streaming

`stream` yields the body's lines (NDJSON, raw SSE); `stream_bytes`, the
chunks as they arrive (audio, a download). Opening goes through the same
retry and breaker; a final status outside `2xx` becomes
`HttpClientError::Status`, carrying the body of a `4xx`/`5xx`.

```rust,no_run
use serde_json::json;
use tempest_rust_sdk::http_client::reqwest::Method;
use tempest_rust_sdk::http_client::{HttpClient, HttpClientOptions, RequestBody, RequestOptions};

# #[tokio::main(flavor = "current_thread")]
# async fn main() -> Result<(), Box<dyn std::error::Error>> {
let client: HttpClient = HttpClient::new(HttpClientOptions::default())?;
let mut lines = client
    .stream(
        Method::POST,
        "https://llm.example.com/generate",
        RequestOptions {
            body: Some(RequestBody::Json(json!({"prompt": "hi"}))),
            ..RequestOptions::default()
        },
    )
    .await?;
while let Some(line) = lines.next_line().await {
    println!("{}", line?);
}
# Ok(())
# }
```

A failure before the first line was handed over sends the request again;
after it, the failure comes back to you, because a retry would repeat what
was already read.

## Egress guard

A URL someone else chose (a subscriber's webhook, an image by link, a feed)
must not point into your network: `169.254.169.254` is the cloud metadata
endpoint, `10.0.0.5:6379` is your Redis. `is_public_address` says what is
public, with the tables of Python 3.13's `ipaddress`:

```rust
use tempest_rust_sdk::http_client::is_public_address;

assert_eq!(is_public_address("8.8.8.8"), Ok(true));
assert_eq!(is_public_address("169.254.169.254"), Ok(false));
assert_eq!(is_public_address("100.64.0.1"), Ok(false));
assert_eq!(is_public_address("::ffff:127.0.0.1"), Ok(false));
assert!(is_public_address("localhost").is_err());
```

`EgressGuard` applies the rule to a URL. `pin_destination` is the check the
Python SDK repeats in each consumer (`_pin_destination`): an `http`/`https`
scheme, a public IP literal, and a name whose DNS answer holds **only**
public addresses.

```rust
use std::net::IpAddr;
use std::sync::Arc;
use tempest_rust_sdk::http_client::reqwest::Url;
use tempest_rust_sdk::http_client::{EgressGuard, EgressGuardOptions, Resolver};

# tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
let resolver: Resolver = Arc::new(|host: String| {
    Box::pin(async move {
        let address: &str = if host == "internal.example.com" { "10.0.0.5" } else { "93.184.216.34" };
        Ok(vec![address.parse::<IpAddr>().unwrap()])
    })
});
let guard = EgressGuard::new(EgressGuardOptions { allow_private_networks: false, resolver });

let public = Url::parse("https://example.com/feed").unwrap();
assert_eq!(guard.pin_destination(&public).await.unwrap(), Some("93.184.216.34".parse().unwrap()));

let internal = Url::parse("http://internal.example.com/").unwrap();
assert!(guard.pin_destination(&internal).await.is_err());
assert!(guard.pin_destination(&Url::parse("file:///etc/passwd").unwrap()).await.is_err());
# });
```

In Rust the guard also plugs into the client: with `HttpClientOptions::egress`
it becomes `reqwest`'s DNS resolver. Every connection goes to an address the
guard just validated, from the same DNS answer: a DNS reply that changes
between the check and the connection (DNS rebinding) never opens a socket. A
private IP literal is refused before any connection, and a guarded client
ignores environment proxies.

```rust,no_run
use tempest_rust_sdk::http_client::{EgressGuard, HttpClient, HttpClientError, HttpClientOptions, RequestOptions};

# #[tokio::main(flavor = "current_thread")]
# async fn main() -> Result<(), Box<dyn std::error::Error>> {
let untrusted: HttpClient = HttpClient::new(HttpClientOptions {
    egress: Some(EgressGuard::default()),
    ..HttpClientOptions::default()
})?;
let outcome = untrusted.get("http://169.254.169.254/latest/meta-data", RequestOptions::default()).await;
assert!(matches!(outcome, Err(HttpClientError::BlockedDestination(_))));
# Ok(())
# }
```

!!! danger "The gaps of Python's tables"
    The tables are Python's, gaps included: NAT64 (`64:ff9b::a9fe:a9fe`
    reaches `169.254.169.254` through a NAT64 gateway), IPv4-compatible
    (`::127.0.0.1`) and site-local (`fec0::/10`) addresses pass as public in
    both SDKs. The fix ships in both at once, so the table stays the same.

## Different from Python

- `max_attempts` is `NonZeroU32`: `HTTPClient(max_attempts=0)`, an
  `AssertionError` in Python, does not compile.
- A connect timeout is `Connect`: retried and counted by the breaker. In
  Python `ConnectTimeout` is neither retried nor counted, so a host that
  swallows the SYN never opens the breaker.
- A connection dropped without a response (`RemoteProtocolError` and
  friends in `httpx`, `HttpClientError::Transport` here) is retried by
  neither, but counts against the breaker in Rust.
- The breaker keys on the host of the merged URL. Python concatenates
  `base_url + url`: `"health"` against a base with a port is an
  `InvalidURL`, and without a port the key becomes `api.x.comhealth`.
- A `404` on `stream` does not count against the breaker, as with
  `request`; in Python it does.
- The body is an enum (`RequestBody`), one kind at a time; `httpx` takes
  four keywords and uses the first one set.
- `stream` always decodes UTF-8 (with replacement); `httpx` reads the
  `Content-Type` charset.
- `HttpClientError` groups the `httpx` classes: `Connect` (`ConnectError`,
  `ConnectTimeout`), `ReadTimeout`, `Transport` (the rest of
  `TransportError`), `Status` (`HTTPStatusError`), `InvalidUrl`.
- `egress` on the client is new surface: in Python every consumer calls the
  private `_pin_destination` by hand and `HTTPClient` has no guard.
- Python's `transport=` parameter does not exist; the contract test uses an
  in-process fake HTTP server.

## Recap

- `HttpClient` with `base_url`, default headers, a timeout and per-call
  `RequestOptions`.
- `RetryPolicy` is the curve; `async_retry` applies it to any operation.
- The per-host breaker opens after `failure_threshold` failures in a row.
- `stream`/`stream_bytes` for long bodies.
- A third-party URL goes through the `EgressGuard`.
