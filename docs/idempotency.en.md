# Idempotency, signed URLs and cookies

Three HTTP security pieces of the `api` feature, each answering as
`tempest-fastapi-sdk` does:

- `IdempotencyMiddleware`: a retried `POST` does not create the row twice.
- `sign_path` and the `SignedPath` extractor: a link to the backend itself
  that an `<img src>` opens without an `Authorization` header.
- `set_cookie` and `clear_cookie`: token cookies with `HttpOnly`, `Secure`
  and `SameSite` on by default.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1", features = ["api"] }
```

## Idempotency-Key

The client sends a `POST` (or `PUT`, `PATCH`, `DELETE`) with a unique
`Idempotency-Key` header. The server processes it once and stores the
response; a retry with the same key gets the stored response without calling
the handler again. It is the Stripe, AWS and GitHub pattern.

```rust
use std::sync::Arc;
use axum::{Router, routing::post};
use tempest_rust_sdk::api::{
    ExceptionHandlerOptions, IdempotencyMiddleware, IdempotencyOptions, MemoryIdempotencyStore,
    register_exception_handlers,
};

let routes: Router = Router::new().route("/api/orders", post(|| async { "created" }));
let app: Router = register_exception_handlers(routes, ExceptionHandlerOptions::default()).layer(
    IdempotencyMiddleware::new(
        Arc::new(MemoryIdempotencyStore::new()),
        IdempotencyOptions {
            ttl_seconds: 24 * 3600,
            ..IdempotencyOptions::default()
        },
    )
    .unwrap(),
);
```

The rules:

- **Opt-in.** A request without the header, with an empty one, or a read
  (`GET`) passes straight through, uncached.
- **The key belongs to the caller.** The entry lives under `(caller, method,
  path, key)`. The caller is a digest of the credential headers
  (`Authorization`, `Cookie`, `X-Token`, `X-API-Key`; change them with
  `credential_headers`). Two clients that pick the same key never see each
  other's response.
- **No credentials, no cache.** Login carries the secret in the body and
  returns tokens: a shared anonymous scope would hand one caller's tokens to
  another. `allow_anonymous: true` turns the anonymous scope on, for
  anonymous mutations that are safe to replay across clients.
- **The key belongs to the request.** The entry stores a digest of method,
  path, query and body. The same key with another body answers `422`:
  `{"detail":"Idempotency-Key was already used for a different request","code":"IDEMPOTENCY_KEY_REUSED","details":{}}`.
- **Concurrency.** Two simultaneous requests with the same key are serialized
  in the process: the second waits and gets the first's response; the handler
  runs once.
- **What is not stored.** `Set-Cookie` is never replayed (it would be someone
  else's session). A `5xx` is not stored, so the retry reaches the handler
  (`cache_server_errors: true` changes that). A body that may never end
  (`text/event-stream`, or of unknown size) passes through unread.

!!! warning "Outside the exception handlers"
    Add the `IdempotencyMiddleware` after `register_exception_handlers`, as in
    the example: the stored response is the final, localized envelope, as in
    Python.

### Your own identity

When identity is not in the credential headers (an API-key id, say), pass a
`principal_resolver`. It runs **before** any extractor, so derive the value
from a credential it verifies itself: a plain client header isolates
nothing. `""` is anonymous.

```rust
use std::sync::Arc;
use axum::http::request::Parts;
use tempest_rust_sdk::api::{IdempotencyOptions, PrincipalResolver};

let resolver: PrincipalResolver = Arc::new(|parts: &Parts| {
    parts
        .headers
        .get("x-api-key")
        .and_then(|value| value.to_str().ok())
        .map(|key| key.chars().take(8).collect())
        .unwrap_or_default()
});
let options: IdempotencyOptions = IdempotencyOptions {
    principal_resolver: Some(resolver),
    ..IdempotencyOptions::default()
};
```

### Store

`MemoryIdempotencyStore` fits one replica. With more, replicas must see each
other's entries: implement the `IdempotencyStore` trait (`get` and `set`) over
your Redis. An `Err` from the store becomes its error response.

```rust
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::api::{CachedResponse, IdempotencyStore, StoreFuture};

struct NoStore;

impl IdempotencyStore for NoStore {
    fn get<'a>(&'a self, _key: &'a str) -> StoreFuture<'a, Option<CachedResponse>> {
        Box::pin(async { Ok(None) })
    }

    fn set<'a>(&'a self, _key: &'a str, _response: CachedResponse, _ttl_seconds: u64) -> StoreFuture<'a, ()> {
        Box::pin(async { Err(AppError::default()) })
    }
}
```

## Signed URLs

`<img src>`, `<video src>` and a download link send no `Authorization`.
Whoever already authorized the caller (the mapper that builds the response)
returns a short-lived link to the backend itself:
`/files/<key>?expires=<ts>&signature=<mac>`. The route checks the signature
before serving.

```rust
use axum::extract::Path;
use axum::{Extension, Router, routing::get};
use chrono::TimeDelta;
use tempest_rust_sdk::api::{SignedPath, SignedPathAuth, sign_path};

async fn download(Path(key): Path<String>, _: SignedPath) -> String {
    format!("bytes of {key}")
}

let url: String = sign_path("/files/relatório 2026.pdf", "s3cret", TimeDelta::minutes(5), "files").unwrap();
assert!(url.starts_with("/files/relat%C3%B3rio%202026.pdf?expires="));

let app: Router = Router::new()
    .route("/files/{*key}", get(download))
    .layer(Extension(SignedPathAuth::new("s3cret", "files").unwrap()));
```

- **The URL is Python's, byte for byte.** A URL signed by one SDK verifies in
  the other. The MAC key is derived from the secret and the `purpose`, so
  reusing the JWT secret is safe, and a `"files"` URL does not work for
  `"email-link"`.
- **The signed path is the decoded one**, the one the route matches:
  `/files/a%2Fb` and `/files/a/b` share a signature. Give `sign_path` the path
  as the route will see it, never an encoded one.
- **Two distinct `403`s.** `SIGNED_URL_INVALID` for a wrong signature, a
  missing parameter or an `expires` that is not a number;
  `SIGNED_URL_EXPIRED` for an authentic but stale one. The client asks for a
  fresh URL in the second case. `403`, not `401`: the URL is a capability,
  not a login, and a `401` would trip the frontend's "session expired".
- The signature is checked before the expiry, so a forged `expires` is
  invalid, not expired. The URL stops working at the `expires` second.
- `SignedPath` reads `SignedPathAuth` from the extensions; a group of routes
  with another `purpose` uses `.route_layer(Extension(...))`. Without the
  extension, `500`. Behind `nest`, the checked path is the original one, not
  the stripped one.

`verify_path` checks without the extractor, and `sign_path_at` /
`verify_path_at` take the instant (for tests).

## Cookies

`set_cookie` writes the `Set-Cookie` Starlette's `Response.set_cookie` would,
with the SDK's hardened defaults: `HttpOnly`, `Secure`, `SameSite=lax`, path
`/`.

```rust
use axum::http::HeaderMap;
use tempest_rust_sdk::api::{ClearCookieOptions, SetCookieOptions, clear_cookie, set_cookie};

let mut headers: HeaderMap = HeaderMap::new();
set_cookie(&mut headers, "access_token", "abc", &SetCookieOptions {
    max_age: Some(900),
    ..SetCookieOptions::default()
})
.unwrap();
set_cookie(&mut headers, "refresh_token", "r.t-1", &SetCookieOptions {
    max_age: Some(1_209_600),
    path: "/api/auth".to_owned(),
    ..SetCookieOptions::default()
})
.unwrap();
assert_eq!(
    headers.get_all("set-cookie").iter().next().unwrap(),
    "access_token=abc; HttpOnly; Max-Age=900; Path=/; SameSite=lax; Secure",
);

let mut logout: HeaderMap = HeaderMap::new();
clear_cookie(&mut logout, "refresh_token", &ClearCookieOptions {
    path: "/api/auth".to_owned(),
    ..ClearCookieOptions::default()
})
.unwrap();
```

- `max_age` `None` or `Some(0)` is a session cookie. Mirror the token's TTL.
- Scope the refresh cookie to its endpoint (`path`) so it is not sent on
  other calls.
- `clear_cookie` needs the same options as `set_cookie`, or the browser
  ignores the deletion.
- A value with characters outside the cookie alphabet is quoted with the
  `http.cookies` escape (`"a\054b"`). A reserved (`Path`) or illegal (`a b`)
  name is a `CookieError`, with Python's message.

## Different from Python

| Where | Python | Rust |
| --- | --- | --- |
| `IdempotencyMiddleware`: repeated header | The response is rebuilt from a `dict` of its headers: only the last value of each name survives, **on the first response too**. A login that sets two `Set-Cookie` delivers one. | Repeated headers stay, in order, on the response and on the replay (`Set-Cookie` is still left out of the replay). |
| `IdempotencyMiddleware`: endless body | No `Content-Length`, or a streaming media type. | The same, with "known size" meaning `Content-Length` or an exact body `size_hint` (axum does not put `Content-Length` on the response). |
| `RedisIdempotencyStore` | Built in. | Not yet: implement `IdempotencyStore` (it comes with the `cache` feature, 0.3). |
| `CachedResponse.media_type` | Stored field (always `None` in the middleware). | Absent. |
| `set_cookie`: control character in `path`/`domain` | Writes the header, which the server rejects later. | `CookieError::InvalidHeaderValue`, nothing written. |
| `set_cookie`: target | Takes the `Response`. | Takes the `HeaderMap` (`response.headers_mut()`). |
| `make_signed_path_dependency` | Dependency factory. | `SignedPath` + `Extension(SignedPathAuth)`, as `BearerToken`. |

## Recap

- `IdempotencyMiddleware` outside the exception handlers; the entry belongs to
  the caller and to the request, and a key reused with another body is `422`.
- `sign_path` in the mapper, `SignedPath` on the route; the URL is Python's.
- `set_cookie` / `clear_cookie` with the same options on both ends.
