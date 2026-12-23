//! Mercado Pago Pix over the Orders API.

use serde_json::{Map, Value, json};

use super::MercadoPagoAdapter;
use super::mapping::{
    CANNOT_REFUND_ORDER_CODE, IDEMPOTENCY_KEY_REUSED_CODE, PROVIDER_NAME, cents,
    counted_refund_cents, event_of, payer_block, payment_method, reference_idempotency_key,
    refund_entries, refund_idempotency_key, refund_status, text, to_pix_charge,
};
use super::orders::{
    CANCEL, MercadoPagoOrderDelivery, MercadoPagoProviderOptions, Order, OrdersClient, REFUND,
    amount, applied, has_code, is_refusal, outcome, unreadable,
};
use crate::core::BoxFuture;
use crate::exceptions::{PixRefundExceedsBalanceException, PixRefundReferenceConflictException};
use crate::http_client::HttpClient;
use crate::integrations::payment::refund::check_refund;
use crate::integrations::payment::{
    PaymentClientError, PaymentError, PixCharge, PixChargeRequest, PixEventTypeEnum,
    PixPaymentEvent, PixProvider, PixRefund, PixRefundProvider, PixWebhookProvider,
};
use crate::python::repr_str;

/// Mercado Pago Pix as a [`PixProvider`]: Python's `MercadoPagoPixProvider`.
///
/// A create is idempotent on
/// [`PixChargeRequest::reference`]: the `X-Idempotency-Key` is derived from
/// it ([`reference_idempotency_key`]), and both SDKs derive the same one. The
/// same reference with another amount, payer, description or expiry is a
/// `409` in [`PaymentError::Status`].
///
/// ```
/// use tempest_rust_sdk::http_client::{HttpClient, HttpClientOptions};
/// use tempest_rust_sdk::integrations::payment::PixProvider;
/// use tempest_rust_sdk::integrations::payment::adapters::{
///     MercadoPagoPixProvider, MercadoPagoProviderOptions,
/// };
///
/// let http: HttpClient = HttpClient::new(HttpClientOptions {
///     base_url: "https://api.mercadopago.com".to_owned(),
///     default_headers: vec![("Authorization".to_owned(), "Bearer TEST-token".to_owned())],
///     ..HttpClientOptions::default()
/// })
/// .unwrap();
/// let provider = MercadoPagoPixProvider::new(http, MercadoPagoProviderOptions::default());
/// assert_eq!(provider.provider_name(), "mercado_pago");
/// ```
#[derive(Debug, Clone)]
pub struct MercadoPagoPixProvider {
    orders: OrdersClient,
}

impl MercadoPagoPixProvider {
    /// Charge through `http`, which already carries the access token
    /// (`MercadoPagoSettings::mercado_pago_kwargs`).
    #[must_use]
    pub const fn new(http: HttpClient, options: MercadoPagoProviderOptions) -> Self {
        Self {
            orders: OrdersClient::new(http, options),
        }
    }

    async fn create(&self, request: &PixChargeRequest) -> Result<PixCharge, PaymentError> {
        let amount: String = amount(request.amount_cents)?;
        let mut payment: Value = json!({
            "amount": amount,
            "payment_method": {"id": "pix", "type": "bank_transfer"},
        });
        if let Some(expires_in) = request.expires_in {
            payment["expiration_time"] = format!("PT{}S", expires_in.num_seconds()).into();
        }
        let mut body: Order = Map::from_iter([
            ("type".to_owned(), "online".into()),
            ("processing_mode".to_owned(), "automatic".into()),
            ("total_amount".to_owned(), amount.into()),
            (
                "external_reference".to_owned(),
                request.reference.clone().into(),
            ),
            (
                "payer".to_owned(),
                payer_block(request.payer.as_ref()).into(),
            ),
            ("transactions".to_owned(), json!({"payments": [payment]})),
        ]);
        if let Some(description) = &request.description {
            body.insert("description".to_owned(), description.clone().into());
        }
        let order: Order = self
            .orders
            .create(&body, &request.reference, reference_idempotency_key)
            .await?;
        to_pix_charge(order).map_err(unreadable)
    }

    async fn refund(
        &self,
        charge_id: &str,
        amount_cents: Option<i64>,
        refund_reference: &str,
    ) -> Result<PixRefund, PaymentError> {
        let refund_reference: &str = check_refund(amount_cents, refund_reference)?;
        let order: Order = self.orders.get(charge_id).await?;
        let total: i64 = cents(&order, "total_amount").map_err(PaymentError::Invalid)?;
        let refundable: i64 = total
            .saturating_sub(counted_refund_cents(&order).map_err(PaymentError::Invalid)?)
            .max(0);
        let exceeds: bool = amount_cents.map_or(refundable == 0, |cents| cents > refundable);
        let body: Option<Order> = amount_cents
            .map(|cents| OrdersClient::partial_refund(charge_id, &order, cents))
            .transpose()?;
        let key: String = refund_idempotency_key(charge_id, refund_reference);
        let answer: Order = match self
            .orders
            .action(REFUND, charge_id, body.as_ref(), Some(key))
            .await
        {
            Ok(answer) => answer,
            Err(error) if has_code(&error, IDEMPOTENCY_KEY_REUSED_CODE) => {
                return Err(PixRefundReferenceConflictException {
                    charge_id: charge_id.to_owned(),
                    refund_reference: refund_reference.to_owned(),
                }
                .into());
            }
            Err(error @ PaymentClientError::Status { .. })
                if text(&order, "status") == Some("processed")
                    && refundable > 0
                    && has_code(&error, CANNOT_REFUND_ORDER_CODE) =>
            {
                return Err(applied(error.into()));
            }
            Err(PaymentClientError::Status { response, .. })
                if exceeds && is_refusal(&response) =>
            {
                return Err(PixRefundExceedsBalanceException {
                    charge_id: charge_id.to_owned(),
                    requested_cents: amount_cents,
                    refundable_cents: refundable,
                }
                .into());
            }
            Err(error) => return Err(outcome(error)),
        };
        let entry: &Order = refund_entries(&answer).next_back().ok_or_else(|| {
            unreadable(format!(
                "Mercado Pago answered the refund of {} without listing a refund.",
                repr_str(charge_id)
            ))
        })?;
        let after: Order = self.orders.get(charge_id).await.map_err(applied)?;
        let mut refund: PixRefund = PixRefund::new(
            PROVIDER_NAME,
            charge_id,
            refund_reference,
            cents(entry, "amount").map_err(unreadable)?,
            counted_refund_cents(&after).map_err(unreadable)?,
            refund_status(entry),
            text(entry, "status").unwrap_or_default(),
        );
        refund.provider_refund_id = text(entry, "id").map(str::to_owned);
        refund.raw.clone_from(entry);
        Ok(refund)
    }
}

impl super::sealed::Sealed for MercadoPagoPixProvider {
    fn orders(&self) -> &OrdersClient {
        &self.orders
    }

    fn from_orders(orders: OrdersClient) -> Self {
        Self { orders }
    }
}

impl MercadoPagoAdapter for MercadoPagoPixProvider {}

impl PixProvider for MercadoPagoPixProvider {
    fn provider_name(&self) -> &str {
        PROVIDER_NAME
    }

    /// Open a Pix order. Without `expires_in` it expires in 24 hours. The
    /// provider refuses an order without a payer's email with a `400`.
    fn create_pix_charge<'a>(
        &'a self,
        request: &'a PixChargeRequest,
    ) -> BoxFuture<'a, Result<PixCharge, PaymentError>> {
        Box::pin(self.create(request))
    }

    fn get_pix_charge<'a>(
        &'a self,
        charge_id: &'a str,
    ) -> BoxFuture<'a, Result<PixCharge, PaymentError>> {
        Box::pin(
            async move { to_pix_charge(self.orders.get(charge_id).await?).map_err(unreadable) },
        )
    }

    fn cancel_pix_charge<'a>(
        &'a self,
        charge_id: &'a str,
    ) -> BoxFuture<'a, Result<PixCharge, PaymentError>> {
        Box::pin(async move {
            let order: Order = self.orders.action(CANCEL, charge_id, None, None).await?;
            to_pix_charge(order).map_err(unreadable)
        })
    }

    fn refund_provider(&self) -> Option<&dyn PixRefundProvider> {
        Some(self)
    }
}

impl PixRefundProvider for MercadoPagoPixProvider {
    /// Refund a paid order. The key is derived from the order id and the
    /// reference, as the Python SDK derives it.
    ///
    /// Asking for more than is left still sends the request: when the refund
    /// already landed, which is why nothing is left, the provider replays it.
    /// Only its refusal becomes [`PaymentError::RefundExceedsBalance`].
    ///
    /// The reference counts without surrounding whitespace, as
    /// [`PixRefund::refund_reference`] keeps it, and a blank one is refused.
    ///
    /// [`PaymentError::Status`] means nothing was refunded. A `408`, `425`,
    /// `429` or `5xx`, a `409` that does not name a refusal and an answer
    /// that cannot be read are [`PaymentError::Failed`]: repeat the call with
    /// the same reference. So is a refusal that says the order is not paid
    /// when it was read as paid just before: a first attempt whose answer was
    /// lost may be what changed it.
    fn refund_pix_charge<'a>(
        &'a self,
        charge_id: &'a str,
        amount_cents: Option<i64>,
        refund_reference: &'a str,
    ) -> BoxFuture<'a, Result<PixRefund, PaymentError>> {
        Box::pin(self.refund(charge_id, amount_cents, refund_reference))
    }

    fn get_refunded_cents<'a>(
        &'a self,
        charge_id: &'a str,
    ) -> BoxFuture<'a, Result<i64, PaymentError>> {
        Box::pin(async move {
            counted_refund_cents(&self.orders.get(charge_id).await?).map_err(unreadable)
        })
    }
}

impl PixWebhookProvider for MercadoPagoPixProvider {
    type Event = MercadoPagoOrderDelivery;

    /// The event type comes from the order that was read, never from the
    /// notification, whose body is not signed: `provider_event_name` and
    /// `raw` are for the log, not for a decision. A card order gives no
    /// charge and [`PixEventTypeEnum::Unknown`].
    fn parse_webhook(&self, event: &Self::Event) -> Result<PixPaymentEvent, PaymentError> {
        let notification = &event.notification;
        let charge: Option<PixCharge> = event
            .order
            .as_ref()
            .filter(|order| text(payment_method(order), "id") == Some("pix"))
            .map(|order| to_pix_charge(order.clone()))
            .transpose()
            .map_err(PaymentError::Invalid)?;
        Ok(PixPaymentEvent {
            provider: PROVIDER_NAME.to_owned(),
            event_type: charge
                .as_ref()
                .map_or(PixEventTypeEnum::Unknown, |charge| event_of(charge.status)),
            provider_event_name: text(&notification.payload, "action")
                .unwrap_or(&notification.topic)
                .to_owned(),
            charge,
            raw: notification.payload.clone(),
        })
    }
}
