# Webhooks

Two sides of the same HMAC. Inbound, `WebhookSignatureVerifier` checks the
signature a provider (Stripe, GitHub, a partner) sends in a header, and the
`VerifiedWebhook` extractor does it on an axum route. Outbound,
`WebhookSender` signs a JSON event with the same verifier and delivers it
with retries. It is the port of `tempest_fastapi_sdk.api.webhooks`;
signatures, headers and bodies are compared byte for byte with Python.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["api", "http"] }
```

The verifier comes with either feature. The extractor needs `api`; the
sender needs `http`.

## Sign and check

The verifier holds the secret and the shape of the signature: the algorithm
(`Sha256` by default), the encoding (lower-case hex or base64), the header
and an optional prefix, such as GitHub's `sha256=`.

```rust
use tempest_rust_sdk::webhooks::{
    SignatureEncoding, WebhookAlgorithm, WebhookSignatureVerifier, WebhookSignatureVerifierOptions,
};

let github = WebhookSignatureVerifier::new(
    "whsec_test_secret",
    WebhookSignatureVerifierOptions {
        header_name: "X-Hub-Signature-256".to_owned(),
        prefix: "sha256=".to_owned(),
        ..WebhookSignatureVerifierOptions::default()
    },
)
.unwrap();
let body: &[u8] = br#"{"event":"order.paid"}"#;
let signature: String = github.expected(body);
assert_eq!(signature, "168070fde1db7be3dd8accc0ec5b217f25e62ef13f3809f7c44d3166bf15a59e");
assert!(github.verify(body, &format!("sha256={signature}")));
assert!(github.verify(body, &signature));
assert!(!github.verify(body, &signature.to_uppercase()));

let base64 = WebhookSignatureVerifier::new(
    "whsec_test_secret",
    WebhookSignatureVerifierOptions {
        algorithm: WebhookAlgorithm::Sha512,
        encoding: SignatureEncoding::Base64,
        ..WebhookSignatureVerifierOptions::default()
    },
)
.unwrap();
assert!(base64.expected(body).ends_with("=="));
```

The comparison runs in constant time. An empty or whitespace-only secret is
refused at construction: an HMAC under an empty key is a value anyone can
compute, and a verifier built from a forgotten environment variable would
accept every forged delivery.

```rust
use tempest_rust_sdk::webhooks::{WebhookSignatureVerifier, WebhookSignatureVerifierOptions};

let error = WebhookSignatureVerifier::new("  ", WebhookSignatureVerifierOptions::default()).unwrap_err();
assert_eq!(error.to_string(), "webhook signing secret must not be empty");
```

## On the route: `VerifiedWebhook`

Python's `verifier.dependency(...)` becomes an extractor. The configuration
goes in an `Extension(WebhookVerification)` and the handler gets the raw
body bytes, already checked, to parse itself:

```rust
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::routing::post;
use axum::{Extension, Router};
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::webhooks::{
    VerifiedWebhook, WebhookSignatureVerifier, WebhookSignatureVerifierOptions, WebhookVerification,
    WebhookVerificationOptions,
};
use tower::ServiceExt;

async fn paid(VerifiedWebhook(body): VerifiedWebhook) -> String {
    format!("{} bytes", body.len())
}

# tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
let verifier = WebhookSignatureVerifier::new("whsec_test_secret", WebhookSignatureVerifierOptions::default()).unwrap();
let signature: String = verifier.expected(b"{}");
let app: Router = register_exception_handlers(
    Router::new()
        .route("/hooks/payments", post(paid))
        .layer(Extension(WebhookVerification::new(verifier, WebhookVerificationOptions::default()))),
    ExceptionHandlerOptions::default(),
);

let signed = Request::post("/hooks/payments").header("X-Signature", signature).body(Body::from("{}")).unwrap();
assert_eq!(app.clone().oneshot(signed).await.unwrap().status(), StatusCode::OK);

let forged = Request::post("/hooks/payments").header("X-Signature", "abc").body(Body::from("{}")).unwrap();
assert_eq!(app.oneshot(forged).await.unwrap().status(), StatusCode::UNAUTHORIZED);
# });
```

A missing, empty or wrong signature answers `401 UNAUTHORIZED` with
`"Invalid webhook signature"` (change it in `error_message`). The body goes
through axum's `Bytes` extractor, so the router's `DefaultBodyLimit`
applies. Without the `Extension`, the route answers `500`: it is a wiring
mistake, not the client's.

## Replay window

The signature covers the body only: a captured delivery stays valid
forever. With `timestamp_header`, the extractor also requires a Unix
timestamp (seconds, parsed as Python's `float()`) at most
`max_age_seconds` (`300` by default) from the clock, in either direction,
which absorbs clock skew:

```rust
use tempest_rust_sdk::webhooks::WebhookVerificationOptions;

let options = WebhookVerificationOptions {
    timestamp_header: Some("X-Webhook-Timestamp".to_owned()),
    max_age_seconds: 300,
    ..WebhookVerificationOptions::default()
};
assert_eq!(options.error_message, "Invalid webhook signature");
```

!!! warning "The timestamp is not signed"
    The timestamp header is not covered by the HMAC either, so the window
    stops opportunistic replay, not someone who rewrites the header. A
    provider that signs `timestamp.body` (Stripe) is checked with
    `verifier.verify(...)` over those bytes, in the handler.

## Send: `WebhookSender`

The sender serializes the payload as Python's
`json.dumps(..., separators=(",", ":"))` (non-ASCII escaped), signs it with
the verifier and `POST`s it with the event, delivery id and timestamp
headers:

```rust
use serde_json::json;
use tempest_rust_sdk::webhooks::{
    WebhookSendOptions, WebhookSender, WebhookSenderOptions, WebhookSignatureVerifier,
    WebhookSignatureVerifierOptions,
};

# async fn run() -> Result<(), Box<dyn std::error::Error>> {
let signer = WebhookSignatureVerifier::new("whsec_test_secret", WebhookSignatureVerifierOptions::default())?;
let sender = WebhookSender::new(WebhookSenderOptions {
    signer: Some(signer),
    ..WebhookSenderOptions::default()
})?;

let delivery = sender
    .send(
        "https://subscriber.example.com/hooks",
        "order.paid",
        &json!({"id": "8c5e", "total": 4200}),
        WebhookSendOptions::default(),
    )
    .await;
if !delivery.delivered {
    eprintln!("{} failed after {} attempts: {:?}", delivery.delivery_id, delivery.attempts, delivery.error);
}

let results = sender
    .send_many(
        vec![
            ("https://a.example.com/hook".to_owned(), json!({"n": 1})),
            ("https://b.example.com/hook".to_owned(), json!({"n": 2})),
        ],
        "batch",
    )
    .await;
assert_eq!(results.len(), 2);
# Ok(())
# }
```

| Header | Default | Content |
| --- | --- | --- |
| `event_header` | `X-Webhook-Event` | the event type |
| `id_header` | `X-Webhook-Id` | `uuid4().hex`, the same on every attempt |
| `timestamp_header` | `X-Webhook-Timestamp` | Unix seconds, an integer |
| the `signer`'s `header_name` | `X-Signature` | prefix + signature |

Connect errors, timeouts, `5xx` and `429` are retried up to `max_attempts`
(`3` by default), waiting `backoff_base * 2 ** (attempt - 1)` seconds
(`0.5`, `1.0`, ...). Another `4xx` and any `3xx` end the delivery at once;
redirects are never followed. `send` does not return `Err`: the
`WebhookDelivery` says whether it was delivered, the last status and the
last error (`"HTTP 503"`, `"ConnectError: ..."`), for you to enqueue again.

Extra headers in `WebhookSendOptions::headers` go along, except one named
after a header the sender writes, in any case: an extra cannot change the
event, the body type or the signature.

## A subscriber does not pick your network

The delivery URL is the subscriber's, and the sender calls it from inside
your network. That is why the sender starts with the egress guard on
(`allow_private_networks: false`): a private IP literal is not even tried
(`attempts == 0`), and a name is resolved by the guard, which refuses an
answer with any private address and hands `reqwest` only the validated
address. A DNS answer that changes between the check and the connection
does not change the destination.

```rust
use serde_json::json;
use tempest_rust_sdk::webhooks::{WebhookSendOptions, WebhookSender, WebhookSenderOptions};

# tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
let sender = WebhookSender::new(WebhookSenderOptions::default()).unwrap();
let delivery = sender
    .send("http://169.254.169.254/latest/meta-data", "e", &json!({}), WebhookSendOptions::default())
    .await;
assert!(!delivery.delivered);
assert_eq!(delivery.attempts, 0);
assert_eq!(
    delivery.error.as_deref(),
    Some("destination not allowed: http://169.254.169.254/latest/meta-data")
);
# });
```

`allow_private_networks: true` turns the address check off, to deliver to
internal services you register yourself. The address rules are in
[HTTP client](http-client.md#egress-guard).

## Different from Python

- `WebhookAlgorithm` closes the algorithms to SHA-1 and SHA-2 (`sha1`,
  `sha224`, `sha256`, `sha384`, `sha512`), what providers use. Python
  accepts any `hashlib` name (MD5, SHA-3, BLAKE2).
- A signature with a non-ASCII character answers `401`. In Python
  `hmac.compare_digest` raises `TypeError`: `500`.
- The sender starts with an egress guard. Python's posts to any address,
  the cloud metadata endpoint included, and the injected `httpx` client may
  follow redirects.
- The sender owns its HTTP client (that is where the guard lives); Python's
  takes an `httpx.AsyncClient`.
- An extra header named after one of the sender's in another case
  (`x-webhook-event`, `content-type`, `X-SIGNATURE`) is dropped. In Python
  it goes **too**, before the real header, and a receiver that reads the
  first value sees the forged one.
- The transport error text is `reqwest`'s; the class follows `httpx`
  (`ConnectError`, `ReadTimeout`), and the rest is `TransportError`.
- `RSAWebhookSignatureVerifier` is `RsaWebhookSignatureVerifier` and needs the
  `openpix` feature, the only one that uses it. The key is read when the
  verifier is built: an invalid key fails there, not as a signature that never
  matches. RUSTSEC-2023-0071 of the `rsa` crate is about the private key, which
  is never here.

## Recap

- `WebhookSignatureVerifier`: `expected` signs, `verify` checks in constant
  time.
- `VerifiedWebhook` + `Extension(WebhookVerification)` guards the route;
  the timestamp bounds replay.
- `WebhookSender` signs, delivers with retries and returns a
  `WebhookDelivery`.
- The sender's egress guard keeps the subscriber's URL out of your network.
