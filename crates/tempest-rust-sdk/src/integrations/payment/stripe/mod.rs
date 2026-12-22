//! Stripe: customers, payment intents, refunds, catalog, subscriptions,
//! invoices, Checkout and webhooks. The port of
//! `tempest_fastapi_sdk.integrations.payment.stripe`, behind `http`.
//!
//! - **Client**: [`stripe_http_client`] pins the API version and
//!   [`StripeClient`] exposes one [`StripeResource`] per object, with an
//!   idempotency key on every write.
//! - **Money**: [`to_minor_units`] and [`from_minor_units`], because Stripe
//!   charges an integer whose scale depends on the currency.
//! - **Webhooks**: [`verify_signature`] and [`parse_event`], or, behind
//!   `api`, the [`StripeWebhookEvent`] extractor over
//!   `StripeWebhookVerification`.
//!
//! The response types name the fields that carry decisions and keep the rest
//! in `extra`. No `Debug` of this module shows a client secret, a payload or
//! a signing secret.

mod client;
mod environment;
mod events;
mod money;
mod schemas;
mod webhooks;

pub use client::{
    StripeClient, StripeClientError, StripeError, StripeObjectMismatchError, StripePager,
    StripePaginateOptions, StripeRequestOptions, StripeResource,
};
pub use environment::{
    STRIPE_API_VERSION, STRIPE_BASE_URL, STRIPE_IDEMPOTENCY_HEADER, STRIPE_VERSION_HEADER,
    StripeHttpClientOptions, stripe_http_client,
};
pub use events::StripeEvent;
pub use money::{
    StripeMoneyError, THREE_DECIMAL_CURRENCIES, ZERO_DECIMAL_CURRENCIES, currency_exponent,
    format_amount, from_minor_units, to_minor_units,
};
pub use schemas::{
    StripeCheckoutSession, StripeCustomer, StripeDeleted, StripeEventObject, StripeExpandable,
    StripeInvoice, StripeList, StripeModel, StripeObject, StripePaymentIntent, StripePrice,
    StripeProduct, StripeRefund, StripeSubscription,
};
pub use webhooks::{
    DEFAULT_TOLERANCE_SECONDS, STRIPE_SIGNATURE_HEADER, StripeWebhookEvent, VerifySignatureOptions,
    parse_event, parse_signature_header, sign_payload, verify_signature,
};
#[cfg(feature = "api")]
pub use webhooks::{StripeWebhookVerification, StripeWebhookVerificationOptions};
