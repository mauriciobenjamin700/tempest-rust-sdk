//! The extractor of a verified delivery with its order: Python's
//! `make_mercado_pago_webhook_delivery_dependency`.

use std::fmt;
use std::sync::Arc;

use axum::extract::{FromRequest, Request};
use axum::response::{IntoResponse, Response};

use super::{MercadoPagoAdapter, MercadoPagoOrderDelivery};
use crate::exceptions::missing_extension;
use crate::integrations::payment::mercado_pago::{
    MercadoPagoWebhookEvent, MercadoPagoWebhookVerification, MercadoPagoWebhookVerificationOptions,
};

/// What the [`MercadoPagoOrderDelivery`] extractor verifies and reads with,
/// layered on the route as an `Extension`.
///
/// ```
/// use std::sync::Arc;
///
/// use axum::{Extension, Router, routing::post};
/// use tempest_rust_sdk::http_client::{HttpClient, HttpClientOptions};
/// use tempest_rust_sdk::integrations::payment::adapters::{
///     MercadoPagoOrderDelivery, MercadoPagoPixProvider, MercadoPagoProviderOptions,
///     MercadoPagoWebhookDeliveryVerification,
/// };
/// use tempest_rust_sdk::integrations::payment::mercado_pago::MercadoPagoWebhookVerificationOptions;
///
/// async fn webhook(delivery: MercadoPagoOrderDelivery) -> &'static str {
///     if delivery.order_status() == Some("processed") { "paid" } else { "ignored" }
/// }
///
/// let http: HttpClient = HttpClient::new(HttpClientOptions::default()).unwrap();
/// let provider = MercadoPagoPixProvider::new(http, MercadoPagoProviderOptions::default());
/// let verification = MercadoPagoWebhookDeliveryVerification::new(
///     "webhook-secret",
///     Arc::new(provider),
///     MercadoPagoWebhookVerificationOptions::default(),
/// );
/// let app: Router = Router::new()
///     .route("/webhooks/mercado-pago", post(webhook))
///     .layer(Extension(verification));
/// # let _ = app;
/// ```
#[derive(Clone)]
pub struct MercadoPagoWebhookDeliveryVerification {
    verification: MercadoPagoWebhookVerification,
    provider: Arc<dyn MercadoPagoAdapter>,
}

impl fmt::Debug for MercadoPagoWebhookDeliveryVerification {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MercadoPagoWebhookDeliveryVerification")
            .field("verification", &self.verification)
            .finish_non_exhaustive()
    }
}

impl MercadoPagoWebhookDeliveryVerification {
    /// Verify with the webhook secret and read the order with `provider`. A
    /// blank secret refuses every delivery.
    #[must_use]
    pub fn new(
        secret: &str,
        provider: Arc<dyn MercadoPagoAdapter>,
        options: MercadoPagoWebhookVerificationOptions,
    ) -> Self {
        Self {
            verification: MercadoPagoWebhookVerification::new(secret, options),
            provider,
        }
    }
}

impl<S: Send + Sync> FromRequest<S> for MercadoPagoOrderDelivery {
    type Rejection = Response;

    /// `401` before anything is read when the signature does not match; a
    /// `500` when the order cannot be read, so the provider delivers again.
    async fn from_request(mut request: Request, state: &S) -> Result<Self, Self::Rejection> {
        let Some(delivery) = request
            .extensions()
            .get::<MercadoPagoWebhookDeliveryVerification>()
            .cloned()
        else {
            return Err(missing_extension("MercadoPagoWebhookDeliveryVerification").into_response());
        };
        request.extensions_mut().insert(delivery.verification);
        let notification: MercadoPagoWebhookEvent =
            MercadoPagoWebhookEvent::from_request(request, state).await?;
        delivery
            .provider
            .read_delivery(notification)
            .await
            .map_err(IntoResponse::into_response)
    }
}
