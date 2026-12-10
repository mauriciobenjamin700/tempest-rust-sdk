# Third-party tokens: introspection and Firebase

Some services issue no token: they receive one another provider issued and
only need to prove it holds and learn who the caller is. That is the OAuth
2.0 *resource server*. The crate brings both Python formats:

- `IntrospectionAuth`: an opaque token, validated by asking the provider
  (`userinfo` or introspection).
- `FirebaseAuth`: a Firebase ID token, an RS256 JWT verified locally
  against Google's public keys.

Both follow D15: the configuration goes in an `Extension`, and the handler
takes an extractor.

## Introspection

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["auth", "api", "http"] }
```

```rust
use axum::{Extension, Json, Router, routing::get};
use serde_json::{Map, Value};
use tempest_rust_sdk::auth::introspection::{
    IntrospectionAuth, IntrospectionClaims, IntrospectionOptions, IntrospectionUser,
};

async fn me(IntrospectionClaims(claims): IntrospectionClaims) -> Json<Map<String, Value>> {
    Json(claims)
}

async fn things(IntrospectionUser(user_id): IntrospectionUser) -> String {
    user_id.to_string()
}

# fn main() -> Result<(), Box<dyn std::error::Error>> {
let auth: IntrospectionAuth = IntrospectionAuth::new(
    "https://id.example.com/users/me",
    IntrospectionOptions {
        audiences: vec!["my-service".to_owned()],
        required_app: Some("dashboard".to_owned()),
        ..IntrospectionOptions::default()
    },
)?;
let app: Router = Router::new()
    .route("/me", get(me))
    .route("/things", get(things))
    .layer(Extension(auth));
# let _ = app;
# Ok(())
# }
```

On each request `IntrospectionAuth` calls the URL with
`Authorization: Bearer <token>`:

| The provider answers | The route answers |
| --- | --- |
| `200` with the claims JSON | the claims, cached for `cache_ttl_seconds` (30) |
| `401` or `403` | `401 "Invalid or expired token"`, and the token leaves the cache |
| any other status | `401 "Invalid or expired token"` |
| nothing (network, timeout) | `401 "Could not reach the authentication provider"` |

A `200` proves the token is valid at the provider, not that it was issued
to your service. With `audiences`, the response must name one of them in
`aud` (a string or a list), `azp` or `client_id`, or the route answers
`401 "Token was not issued to this service"`; without `audiences`, the
constructor logs a warning.

`required_app` requires the value in the `app_claim` claim
(`access_apps`), or `403`. `IntrospectionUser` reads `subject_claim`
(`sub`) as Python's `UUID(str(...))`. The URL may be a
`UserinfoUrl::Resolver`, read on every call. The HTTP client is a
single-attempt `HttpClient` without a breaker; `http_client` swaps it.

## Firebase

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["firebase"] }
```

```rust
use axum::{Extension, Json, Router, routing::get};
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::auth::firebase::{
    FirebaseAuth, FirebaseIdentity, FirebaseOptions, FirebaseUid, FirebaseUser,
    FirebaseUserResolver,
};

#[derive(Clone)]
struct User {
    id: String,
}

async fn load(identity: FirebaseIdentity) -> Result<Option<User>, AppError> {
    Ok(Some(User { id: format!("local-{}", identity.uid) }))
}

async fn me(identity: FirebaseIdentity) -> Json<FirebaseIdentity> {
    Json(identity)
}

async fn uid(FirebaseUid(uid): FirebaseUid) -> String {
    uid
}

async fn profile(FirebaseUser(user): FirebaseUser<User>) -> String {
    user.id
}

# fn main() -> Result<(), Box<dyn std::error::Error>> {
let auth: FirebaseAuth = FirebaseAuth::new(FirebaseOptions {
    project_id: Some("my-project".to_owned()),
    ..FirebaseOptions::default()
})?;
let app: Router = Router::new()
    .route("/me", get(me))
    .route("/uid", get(uid))
    .route("/profile", get(profile))
    .layer(Extension(FirebaseUserResolver::new(auth.clone(), load)))
    .layer(Extension(auth));
# let _ = app;
# Ok(())
# }
```

The token goes through `firebase_admin`'s checks: a `kid`, `alg` `RS256`,
`aud` equal to the project (a custom token is refused), `iss`
`https://securetoken.google.com/<project>`, a `sub` of 1 to 128
characters, the signature of the `kid`'s key, `iat` not ahead and `exp` not
past, both within `clock_skew_seconds` (0 to 60).

| Case | Answer |
| --- | --- |
| no `Authorization: Bearer` | `401 FIREBASE_TOKEN_MISSING` |
| `exp` past | `401 FIREBASE_TOKEN_EXPIRED` |
| Google's keys unreachable | `401 FIREBASE_UNAVAILABLE` |
| any other failure | `401 FIREBASE_TOKEN_INVALID` |
| `enabled: false` | `503 INTEGRATION_DISABLED`, before the token is read |
| resolver without a user | `401 FIREBASE_TOKEN_INVALID` with `details.uid` |

`Option<FirebaseIdentity>` and `Option<FirebaseUser<U>>` are the soft
variants: no token, or one failing with `401`, gives `None`.

The project comes from `project_id`, the service account's `project_id`
(`credentials_json`, then `credentials_path`) or `GOOGLE_CLOUD_PROJECT` /
`GCLOUD_PROJECT`. Without `check_revoked`, the service account is only read
for that: verifying needs no private key.

The keys come from `FIREBASE_JWKS_URL` and are cached for the response's
`max-age`.

### Revoked tokens and disabled users: `check_revoked`

The signature and the lifetime say the token is good; they do not say
whether the user signed out everywhere or was disabled after getting it.
With `check_revoked: true`, every verification asks the Firebase backend
(`accounts:lookup`), signed in with the service account:

```rust
use tempest_rust_sdk::auth::firebase::{FirebaseAuth, FirebaseOptions};

# fn build(service_account: String) -> Result<(), Box<dyn std::error::Error>> {
let auth = FirebaseAuth::new(FirebaseOptions {
    credentials_json: Some(service_account),
    check_revoked: true,
    ..FirebaseOptions::default()
})?;
# let _ = auth;
# Ok(())
# }
```

| Case | Response |
| --- | --- |
| disabled user | `403 FIREBASE_USER_DISABLED` (the soft variants raise too) |
| `iat` before the user's `validSince` | `401 FIREBASE_TOKEN_REVOKED` |
| unknown user, backend down, service account refused | `500` |

It costs one call per request: the service-account token is cached until
3 min 45 s before it expires, a backend `401` refreshes it (at most twice)
and `500`/`503` are retried four times. Without `credentials_json` or
`credentials_path`, `new` fails.

## Different from Python

- Firebase reads Google's JWKS (`FIREBASE_JWKS_URL`), not the X.509
  certificates `firebase_admin` downloads: the same keys, and the JWKS
  spares an X.509 parser (D48).
- `check_revoked` needs the service account; Python falls back to the
  application-default credential (ADC). The emulator
  (`FIREBASE_AUTH_EMULATOR_HOST`) was not ported (D70).
- With no project, or `clock_skew_seconds` above 60, `FirebaseAuth::new`
  fails; in Python the constructor passes and every request answers `401`.
- There is no global app registry (`app_name`, the `app` property): a
  cloned `FirebaseAuth` shares the key cache.
- In introspection, a string app claim counts as one name: `"superadmin"`
  does not grant `"admin"`. Python's `in` tests a substring.
- A `200` whose body is no JSON object answers `500`; in Python, without
  `audiences` or `required_app`, the list comes back as the claims.

## Recap

- `IntrospectionAuth` + `IntrospectionClaims` / `IntrospectionUser` for an
  opaque token; bind it with `audiences`.
- `FirebaseAuth` + `FirebaseIdentity` / `FirebaseUid` and
  `FirebaseUserResolver` + `FirebaseUser<U>` for a Firebase ID token;
  `check_revoked` when signing out everywhere must take effect at once.
- Neither issues tokens: both only validate another provider's.
