# Passwords and tokens

The `auth` module (the `auth` feature, Python's `[auth]` extra) holds the
base of any login: bcrypt password hashing, the password policy, generated
passwords and signed JWTs. Hashes and tokens are Python's: a Rust service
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

## Recap

- `PasswordUtils` writes and verifies bcrypt hashes compatible with Python.
- `check_password_policy` and `generate_password` follow the same policy.
- `JwtUtils` issues and checks `PyJWT`'s tokens, with `401` `TOKEN_EXPIRED`
  or `INVALID_TOKEN`.
