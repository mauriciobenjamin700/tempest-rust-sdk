# MFA and opaque tokens

Two pieces the account flow uses before the flow exists: **TOTP** (the
six-digit code of the authenticator app) and the **opaque token** (the
single-use secret sent by e-mail for a password reset or an activation).

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["mfa"] }
```

The `mfa` feature is Python's `[mfa]` extra and turns `auth` on too. Opaque
tokens come with `auth` alone, as in Python they need no extra.

## Secret and provisioning URI

`TotpHelper` keeps only the `issuer`, the name the authenticator app shows
next to the account. The secret is generated once and stored in the user's
row; the `otpauth://` URI is what becomes a QR code.

```rust
use tempest_rust_sdk::auth::TotpHelper;

let totp = TotpHelper::new("My App");
let secret: String = totp.generate_secret();
assert_eq!(secret.len(), 32);

let uri: String = totp.provisioning_uri(&secret, "ana@example.com");
assert!(uri.starts_with("otpauth://totp/My%20App:ana%40example.com?secret="));
assert!(uri.ends_with("&issuer=My%20App"));
```

The URI is byte for byte `pyotp`'s: account and issuer with the same
percent-encoding, `Secret` in place of an empty account, an empty issuer left
out.

!!! danger "The URI is the secret"
    Whoever photographs the QR code generates every future code. Show it
    once, do not store the image, do not log the URI.

## Verifying a code

`verify` says whether the code is valid now; `matching_step` says **which**
30-second step it came from. The default window accepts the previous, the
current and the next step (90 seconds). Spaces, dashes and surrounding
whitespace are removed first.

```rust
use tempest_rust_sdk::auth::{TotpHelper, TotpVerifyOptions};

let secret = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
let totp = TotpHelper::new("My App").with_clock(|| 59);

assert_eq!(totp.verify(secret, "287 082", TotpVerifyOptions::default()), Ok(true));
assert_eq!(totp.matching_step(secret, "287-082", TotpVerifyOptions::default()), Ok(Some(1)));
assert_eq!(totp.verify(secret, "287082", TotpVerifyOptions { window: 0 }), Ok(true));
assert_eq!(totp.verify(secret, "12345", TotpVerifyOptions::default()), Ok(false));
```

The clock is injectable (`with_clock`), which is why the example uses the
RFC 6238 test vector at instant 59.

!!! tip "Single-use code"
    A code is valid for the whole window. To make it work **once**, store the
    last accepted step in the user's row and refuse a `matching_step` lower
    than or equal to it.

A secret that is not base32 is only looked at when the code is well formed,
and then the result is `Err(TotpError::InvalidSecret(..))` with Python's
message.

## Opaque tokens

For the secret that goes to the user and comes back later: the plaintext
appears **once** (in the e-mail) and only its SHA-256 goes to the database. A
database leak hands out no usable token.

```rust
use tempest_rust_sdk::auth::{
    DEFAULT_OPAQUE_TOKEN_BYTES, generate_opaque_token, hash_opaque_token, verify_opaque_token,
};

let (plaintext, token_hash) = generate_opaque_token(DEFAULT_OPAQUE_TOKEN_BYTES);
assert_eq!(plaintext.len(), 43);
assert_eq!(token_hash, hash_opaque_token(&plaintext));
assert!(verify_opaque_token(&plaintext, &token_hash));
assert!(!verify_opaque_token("other", &token_hash));
```

The comparison is constant time and the hash is Python's: a token issued by a
Python service is redeemed by a Rust one.

## Different from Python

- A code with non-ASCII digits (`"١٢٣٤٥٦"`, `"12345²"`) passes Python's
  `str.isdigit` and breaks `hmac.compare_digest`, which raises `TypeError`
  (a `500`). Here it is `Ok(None)`.
- The QR code (`provisioning_qr_terminal`, `provisioning_qr_data_uri`, on top
  of `segno`) is not ported yet: the `qrcode` crate does not build the same
  matrix as `segno` for a real-size URI. Draw the URI with the client's QR
  library.

## Recap

- `TotpHelper::new(issuer)`, `generate_secret`, `provisioning_uri`.
- `verify` / `matching_step` with `TotpVerifyOptions { window }`.
- `generate_opaque_token`, `hash_opaque_token`, `verify_opaque_token`.
