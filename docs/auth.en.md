# Passwords and tokens

The `auth` module (the `auth` feature, Python's `[auth]` extra) holds the
base of any login: bcrypt password hashing, the password policy, generated
passwords and signed JWTs; with the `api` feature, the extractors that
guard a route. Hashes and tokens are Python's: a Rust service
verifies the password Python stored and accepts the token it issued.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["auth"] }
```

## Password hashing

`PasswordUtils` writes `$2b$` hashes at the cost you choose (12 by default)
and verifies hashes written by any bcrypt.

```rust
use tempest_rust_sdk::auth::PasswordUtils;

let passwords = PasswordUtils::new(4, true);
let hashed: String = passwords.hash("correct horse").expect("up to 72 bytes");
assert!(passwords.verify("correct horse", &hashed));
assert!(!passwords.verify("correct horsE", &hashed));
```

bcrypt reads at most **72 UTF-8 bytes**, and accents and emoji get there
before 72 characters. Past that, `hash` returns the `PASSWORD_TOO_LONG`
violation, which becomes a `422` with `?`. Python raises `ValueError` there,
a `500`.

`verify` never fails: a malformed hash is `false`. With
`truncate_legacy_bcrypt` (the second argument), only the first 72 bytes are
compared, as old bcrypt and passlib did, so hashes of long passphrases keep
working.

!!! tip "An account that does not exist"
    When the e-mail does not exist, call `dummy_verify(password)`. It spends
    the time of a real check and answers `false`, so the response time does
    not tell whether the account exists.

## Password policy

`check_password_policy` returns the first broken rule, with Python's message,
`details` and code. As an `AppError`, it is a `ValidationException` (`422`)
with the violation code as `message_key`, so the catalog words each case.

```rust
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::auth::{PasswordPolicy, check_password_policy};

let policy = PasswordPolicy { require_complexity: true, ..Default::default() };
let violation = check_password_policy("abcdefgh", &policy).expect("weak");
assert_eq!(
    violation.message,
    "password must contain at least one uppercase, digit, special character"
);
let error: AppError = violation.into();
assert_eq!(error.status_code, 422);
assert_eq!(error.message_key.as_deref(), Some("PASSWORD_TOO_WEAK"));
```

The minimum counts characters; the maximum counts bytes. With
`require_complexity`, the minimum rises to at least 8 and the password needs
a lowercase letter, an uppercase letter, a digit and a special character.

`generate_password` makes a password that passes the policy: 24 ASCII
characters (fitted to the limits), one of each class, shuffled by the
operating system's generator.

```rust
use tempest_rust_sdk::auth::{PasswordPolicy, check_password_policy, generate_password};

let policy = PasswordPolicy { require_complexity: true, ..Default::default() };
let password: String = generate_password(&policy).expect("satisfiable");
assert!(check_password_policy(&password, &policy).is_none());
```

## JWT

`JwtUtils` signs with HMAC (`HS256`, `HS384` or `HS512`) and adds `iat`,
`exp` and, with an `issuer`, `iss`. For the same claims and clock, the token
is byte for byte what `PyJWT` writes.

```rust
use chrono::TimeDelta;
use serde_json::json;
use tempest_rust_sdk::auth::{JwtOptions, JwtUtils, TokenError};

let tokens = JwtUtils::new(
    "s3cret-key-with-at-least-32-bytes!!",
    JwtOptions { issuer: Some("tempest".to_owned()), ..Default::default() },
);
let payload = json!({"sub": "42", "roles": ["admin"]});
let token: String = tokens.encode(payload.as_object().unwrap(), Some(TimeDelta::minutes(15)));

let claims = tokens.decode(&token).expect("valid");
assert_eq!(claims["sub"], "42");
assert_eq!(claims["iss"], "tempest");
assert_eq!(tokens.decode(&format!("{token}x")), Err(TokenError::Invalid));
```

`decode` applies `PyJWT`'s rules in its order: shape, algorithm, signature,
then `iat` and `nbf` (not in the future), `exp`, `iss` (required with an
`issuer`), `aud` (refused, since the SDK sets no audience), `sub` and `jti`
(must be text). The error becomes a `401`: `TOKEN_EXPIRED` when only `exp`
failed, `INVALID_TOKEN` otherwise.

```rust
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::auth::TokenError;

let error: AppError = TokenError::Expired.into();
assert_eq!(
    error.envelope(),
    r#"{"detail":"Token expired","code":"TOKEN_EXPIRED","details":{}}"#
);
```

`encode_at` and `decode_at` take the clock, so a test does not depend on the
time.

## Token type

One secret signs the access token, the refresh token and the token that
bridges the two steps of an MFA login. Without a type marker the three verify
alike, and the token handed out after the password and **before** the second
factor would count as a full session. The marker is the `typ` claim:
`ACCESS_TOKEN_TYPE` (`"access"`), `REFRESH_TOKEN_TYPE`, `MFA_TOKEN_TYPE` and
`STREAM_TOKEN_TYPE`.

`token_type_allowed` tells whether a decoded token is of an accepted type.
Without `typ`, it reads the `legacy_claims` in order; without them, the SDK's
old markers (`refresh: true`, `purpose: "mfa_pending"`) and any other
`purpose`, which passes only where accepted. A token with no marker at all
passes, unless `strict`:

```rust
use serde_json::json;
use tempest_rust_sdk::auth::{ACCESS_TOKEN_TYPE, TokenTypeOptions, token_type_allowed};

let accepted = [ACCESS_TOKEN_TYPE];
let refresh = json!({"typ": "refresh"});
let untyped = json!({"sub": "42"});
let options = TokenTypeOptions::default();
assert!(!token_type_allowed(refresh.as_object().unwrap(), &accepted, options));
assert!(token_type_allowed(untyped.as_object().unwrap(), &accepted, options));

let strict = TokenTypeOptions { strict: true, ..options };
assert!(!token_type_allowed(untyped.as_object().unwrap(), &accepted, strict));
```

!!! warning "A service with its own type claim"
    An old token that marked its type under `type` or `token_type` has neither
    `typ` nor an SDK marker, so under the default it passes as an access
    token even when it is a refresh token. That service wants `strict: true`
    with `legacy_claims: vec!["type".into()]`.

`token_amr` returns the methods of the `amr` claim (RFC 8176): `PASSWORD_AMR`
(`["pwd"]`) after the password, `MFA_AMR` (`["pwd", "otp"]`) after the second
factor. `None` when the claim is missing or not a list of text. `token_actor`
returns the `sub` of whoever acts behind an impersonation token (`act` claim,
RFC 8693): `None` without `act`, `"unknown"` for a malformed `act`.

## Protected route

`BearerToken` is the extractor of `make_bearer_token_dependency` (it also
needs the `api` feature). It looks for the token in the
`Authorization: Bearer` header (scheme case-insensitive), then in the
`cookie_name` cookie and last in the `query_param` parameter, decodes it,
checks its type and hands over the claims. The configuration
(`BearerTokenAuth`: the `JwtUtils` and the `BearerTokenOptions`) rides on the
request as an `Extension`:

```rust
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::{Extension, Json, Router, routing::get};
use serde_json::{Map, Value};
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::auth::{
    BearerToken, BearerTokenAuth, BearerTokenOptions, JwtOptions, JwtUtils, REFRESH_TOKEN_TYPE,
};
use tower::ServiceExt;

async fn me(BearerToken(claims): BearerToken) -> Json<Map<String, Value>> {
    Json(claims)
}

async fn maybe_me(token: Option<BearerToken>) -> String {
    token.map_or("anonymous".to_owned(), |BearerToken(claims)| claims["sub"].to_string())
}

let tokens = Arc::new(JwtUtils::new("s3cret-key-with-at-least-32-bytes!!", JwtOptions::default()));
let refresh_only = BearerTokenAuth::new(
    Arc::clone(&tokens),
    BearerTokenOptions {
        accepted_typ: vec![REFRESH_TOKEN_TYPE.to_owned()],
        ..BearerTokenOptions::default()
    },
);
let routes: Router = Router::new()
    .route("/me", get(me))
    .route("/home", get(maybe_me))
    .route("/refresh", get(me).route_layer(Extension(refresh_only)))
    .layer(Extension(BearerTokenAuth::new(tokens, BearerTokenOptions::default())));
let app: Router = register_exception_handlers(routes, ExceptionHandlerOptions::default());

let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
let response = runtime
    .block_on(app.oneshot(Request::get("/me").body(Body::empty()).unwrap()))
    .unwrap();
assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
```

- Without a token, or with a type outside `accepted_typ` (only `"access"` by
  default), the answer is `401 UNAUTHORIZED` with `error_message`
  (`MISSING_TOKEN_MESSAGE` by default).
- A token that does not verify: `401 INVALID_TOKEN`; expired:
  `401 TOKEN_EXPIRED`.
- `Option<BearerToken>` is Python's `soft=True`: `None` instead of the `401`.
- A `route_layer(Extension(...))` on a route swaps the configuration for that
  route only, as a different dependency per route does in FastAPI.

!!! danger "`query_param` leaks the token"
    A token in the query string lands in the access log, the browser history
    and `Referer`. Use it only with short-lived tokens (the SSE ticket), never
    with the refresh token, and always over TLS.

### Requiring MFA

`MfaToken` is the extractor of `make_mfa_required_dependency`. It reads the
access token as `BearerToken` does (header and `cookie_name`, no query) and
requires its `amr` to hold one of `methods` (`MFA_AMR_METHODS`, `["otp"]`,
by default). Without a second factor, including a token without `amr`, the
answer is `403 MFA_REQUIRED`:

```rust
use std::sync::Arc;

use axum::{Extension, Router, routing::post};
use tempest_rust_sdk::auth::{
    AMR_HARDWARE_KEY, AMR_OTP, JwtOptions, JwtUtils, MfaRequiredAuth, MfaRequiredOptions, MfaToken,
};

async fn create_staff(MfaToken(claims): MfaToken) -> String {
    claims["sub"].to_string()
}

let tokens = Arc::new(JwtUtils::new("s3cret-key-with-at-least-32-bytes!!", JwtOptions::default()));
let mfa = MfaRequiredAuth::new(
    tokens,
    MfaRequiredOptions {
        methods: vec![AMR_OTP.to_owned(), AMR_HARDWARE_KEY.to_owned()],
        ..MfaRequiredOptions::default()
    },
);
let app: Router = Router::new()
    .route("/staff", post(create_staff))
    .layer(Extension(mfa));
```

Without the matching `Extension`, the extractor answers `500` and logs the
wiring error: a bug of whoever built the router, not of the client.

## Differences from Python

- `hash` past 72 bytes returns `PASSWORD_TOO_LONG` (`422`); Python raises
  `ValueError` (`500`).
- `encode` with `Some(TimeDelta::zero())` makes an already expired token. In
  Python, `ttl=timedelta(0)` falls back to the default TTL, because the code
  does `ttl or default`.
- HMAC algorithms only. RSA and ECDSA wait for a need and an implementation
  without an open security advisory.
- Character classes use Rust's Unicode: `½` is a digit for Rust and not for
  Python (`str.isdigit`).
- `make_bearer_token_dependency(soft=True)` is `Option<BearerToken>`;
  `bearer_scheme` does not exist, since the header is read without
  `HTTPBearer`.
- `tokens` takes no function of the request: the `JwtUtils` built in
  `create_app` goes into the `Extension`, which is already read per request.

## Recap

- `PasswordUtils` writes and verifies bcrypt hashes compatible with Python.
- `check_password_policy` and `generate_password` follow the same policy.
- `JwtUtils` issues and checks `PyJWT`'s tokens, with `401` `TOKEN_EXPIRED`
  or `INVALID_TOKEN`.
- `token_type_allowed`, `token_amr` and `token_actor` read `typ`, `amr` and
  `act` as Python does.
- `BearerToken` and `MfaToken` guard a route with the HTTP contract of
  `make_bearer_token_dependency` and `make_mfa_required_dependency`.
