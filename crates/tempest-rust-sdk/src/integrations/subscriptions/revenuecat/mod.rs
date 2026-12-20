//! `RevenueCat`: in-app subscriptions from the App Store and Google Play.
//!
//! Port of `tempest_fastapi_sdk.integrations.subscriptions.revenuecat`,
//! behind the `http` Cargo feature, the Python `http` extra the client needs.
//!
//! Five pieces, each written from `RevenueCat`'s documentation:
//!
//! - **Webhook authentication** — the `Authorization` value configured in the
//!   dashboard ([`verify_authorization`]) and, when enabled, the
//!   `X-RevenueCat-Webhook-Signature` HMAC ([`verify_signature`]). Constant-time
//!   comparison; an empty secret refuses every delivery.
//! - **An extractor and a router that records and answers** — with `api`,
//!   [`RevenueCatWebhookDelivery`] extracts and authenticates a delivery from
//!   an `Extension(RevenueCatWebhookVerification)` (D15); with `api` and `db`,
//!   [`make_revenuecat_webhook_router`] records the event in a
//!   [`WebhookInbox`](crate::db::WebhookInbox) keyed by `event.id` and answers
//!   `200` before any business logic runs.
//! - **Typed models** of the webhook body and of the v1 customer info, with
//!   unknown fields kept in `extra` and `subscriber_attributes` excluded from
//!   serialization.
//! - **[`normalize`]** — one [`RevenueCatEvent`] in, one
//!   [`SubscriptionSnapshot`] out, covering every documented event type and
//!   answering [`SubscriptionStatusEnum::Unknown`] for an unknown type.
//! - **[`RevenueCatClient`]** — `GET /v1/subscribers/{app_user_id}` for
//!   reconciliation.

mod client;
mod events;
mod schemas;
mod snapshot;
mod webhooks;

pub use client::{
    REVENUECAT_API_BASE_URL, RevenueCatClient, RevenueCatClientError, RevenueCatHttpClientOptions,
    revenuecat_http_client,
};
pub use events::{
    RevenueCatEnvironmentEnum, RevenueCatEventTypeEnum, RevenueCatPeriodTypeEnum,
    RevenueCatReasonEnum, RevenueCatStoreEnum,
};
pub use schemas::{
    RevenueCatCustomerInfo, RevenueCatEntitlement, RevenueCatEvent, RevenueCatExperiment,
    RevenueCatSubscriber, RevenueCatSubscription, RevenueCatWebhook, StoreTransactionId,
};
pub use snapshot::{SubscriptionSnapshot, SubscriptionStatusEnum, normalize};
pub use webhooks::{
    DEFAULT_SIGNATURE_TOLERANCE_SECONDS, REVENUECAT_AUTHORIZATION_HEADER, REVENUECAT_PROVIDER,
    REVENUECAT_SIGNATURE_HEADER, RevenueCatWebhookAck, RevenueCatWebhookDelivery,
    VerifySignatureOptions, parse_signature_header, parse_webhook, sign_payload,
    verify_authorization, verify_signature,
};
#[cfg(feature = "api")]
pub use webhooks::{
    INVALID_REVENUECAT_CREDENTIALS_MESSAGE, RevenueCatWebhookConfigError,
    RevenueCatWebhookVerification, RevenueCatWebhookVerificationOptions, SecretSource,
};
#[cfg(all(feature = "api", feature = "db"))]
pub use webhooks::{
    OnRecordedCallback, RevenueCatWebhookRouterOptions, make_revenuecat_webhook_router,
};
