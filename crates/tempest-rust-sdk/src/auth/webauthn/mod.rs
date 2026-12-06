//! Passkeys: `WebAuthn` registration and passwordless login, the port of
//! `tempest_fastapi_sdk.auth.webauthn` with the part of `fido2` it uses.
//!
//! [`WebAuthnService`] runs the two ceremonies over a
//! [`UserAuthService`](crate::auth::service::UserAuthService); the
//! credentials live in
//! [`user_webauthn_credential_model`](crate::db::user_webauthn_credential_model);
//! the state between *begin* and *complete* waits in a
//! [`WebAuthnChallengeStore`]. `make_auth_router` mounts the six
//! `/auth/webauthn/*` routes when `AUTH_WEBAUTHN_ENABLED` is on.
//!
//! The CBOR and the COSE map are read as `fido2` reads them, so a row the
//! Python SDK stored verifies here and the other way round; the signature
//! arithmetic is `p256`, `ed25519-dalek` and `rsa` (D41). Only verification
//! runs: the relying party never holds a private key.

mod cbor;
mod cose;
mod data;
mod rpid;
mod service;
mod store;

pub use cose::{COSE_EDDSA, COSE_ES256, COSE_RS256, SUPPORTED_ALGORITHMS};
pub(crate) use data::{websafe_decode, websafe_encode};
pub use service::{
    CHALLENGE_BYTES, CHALLENGE_ID_BYTES, ChallengeFactory, ChallengeIdFactory, WebAuthnConfigError,
    WebAuthnService, WebAuthnServiceOptions,
};
#[cfg(feature = "cache")]
pub use store::RedisWebAuthnChallengeStore;
pub use store::{CeremonyState, MemoryWebAuthnChallengeStore, WebAuthnChallengeStore};
