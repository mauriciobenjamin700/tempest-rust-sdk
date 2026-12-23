//! Mercado Pago: the API client, money, notification topics and verified
//! webhooks. The port of
//! `tempest_fastapi_sdk.integrations.payment.mercado_pago`, behind
//! `mercado-pago`.
//!
//! - **API**: [`MercadoPagoClient`] and its types, generated from the Python
//!   client by `scripts/generate_payment_clients.py`. There is one host,
//!   [`DEFAULT_BASE_URL`]: test and production differ only in the access
//!   token, so a production token moves real money.
//! - **Money**: [`to_cents`] and [`from_cents`], because Mercado Pago states
//!   reais where the rest of the crate uses integer cents.
//! - **Webhooks**: [`verify_signature`] and [`parse_notification`], or, behind
//!   `api`, the [`MercadoPagoWebhookEvent`] extractor over
//!   `MercadoPagoWebhookVerification`.
//!
//! The signature covers the resource id, the request id and the timestamp,
//! **never the body**: read the resource again from the API before acting.
//! No `Debug` of this module shows a secret, a digest, a payload, card data or
//! what identifies a payer.

mod client;
#[cfg(any(feature = "testing", feature = "cli"))]
pub(crate) mod delivery;
mod events;
mod money;
mod schemas;
mod webhooks;

pub use client::*;
pub use events::MercadoPagoEventEnum;
#[allow(unused_imports)]
pub(crate) use money::value_cents;
pub use money::{MercadoPagoAmount, MercadoPagoMoneyError, format_amount, from_cents, to_cents};
pub use schemas::*;
pub use webhooks::{
    DEFAULT_SIGNATURE_VERSIONS, DEFAULT_TOLERANCE_SECONDS, MERCADO_PAGO_DATA_ID_QUERY,
    MERCADO_PAGO_REQUEST_ID_HEADER, MERCADO_PAGO_SIGNATURE_HEADER, MercadoPagoWebhookEvent,
    SignatureHeader, SignedIds, VerifySignatureOptions, build_manifest, parse_notification,
    parse_signature_header, sign_manifest, verify_signature,
};
#[cfg(feature = "api")]
pub use webhooks::{MercadoPagoWebhookVerification, MercadoPagoWebhookVerificationOptions};
