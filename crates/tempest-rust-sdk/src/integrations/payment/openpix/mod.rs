//! `OpenPix` (Woovi): the API client, money, events and verified webhooks.
//! The port of `tempest_fastapi_sdk.integrations.payment.openpix`, behind
//! `openpix`.
//!
//! - **API**: [`OpenPixClient`] and its types, generated from the Python
//!   client by `scripts/generate_payment_clients.py`.
//!   [`OpenPixEnvironmentEnum`] names the production and the test host.
//! - **Money**: every amount of the API is in integer cents. [`to_cents`]
//!   reads one from a raw payload and [`reais_to_cents`] converts from BRL.
//! - **Webhooks**: [`webhook_verifier`] and [`parse_event`], or, behind `api`,
//!   the [`OpenPixWebhookEvent`] extractor over `OpenPixWebhookVerification`.
//!
//! No `Debug` of this module shows a credential, a payload or a body.

mod client;
mod events;
mod money;
mod schemas;
mod webhooks;

pub use super::environment::OpenPixEnvironmentEnum;
pub use client::*;
pub use events::OpenPixEventEnum;
pub use money::{OpenPixAmount, OpenPixMoneyError, cents_to_reais, reais_to_cents, to_cents};
pub use schemas::*;
#[cfg(feature = "api")]
pub use webhooks::OpenPixWebhookVerification;
pub use webhooks::{
    OPENPIX_WEBHOOK_PUBLIC_KEY, OPENPIX_WEBHOOK_SIGNATURE_HEADER, OpenPixWebhookEvent,
    OpenPixWebhookVerifierOptions, decode_public_key, parse_event, webhook_verifier,
};
