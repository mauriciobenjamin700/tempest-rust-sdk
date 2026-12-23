//! Mercado Pago cards over the Orders API.

use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::MercadoPagoAdapter;
use super::mapping::{PROVIDER_NAME, payer_block, payment_method, text, to_card_charge};
use super::orders::{
    CANCEL, CAPTURE, MercadoPagoOrderDelivery, MercadoPagoProviderOptions, Order, OrdersClient,
    amount, applied, outcome, unreadable,
};
use crate::core::BoxFuture;
use crate::http_client::HttpClient;
use crate::integrations::payment::{CardCharge, CardChargeRequest, CardProvider, PaymentError};

/// Mercado Pago cards as a [`CardProvider`]: Python's
/// `MercadoPagoCardProvider`.
///
/// Each create goes out under a fresh key: a declined card is tried again
/// with another token under the same reference. The transport's own retries
/// repeat the key, but **a second call is a second charge**.
///
/// A create, a capture or a refund answered with [`PaymentError::Status`] was
/// refused. A `408`, `425`, `429` or `5xx`, a `409` that does not name a
/// refusal and an answer that cannot be read are [`PaymentError::Failed`]:
/// the money may have moved. After one, look the reference up before charging again, or
/// give [`MercadoPagoProviderOptions::idempotency_key`] a key of your own.
#[derive(Debug, Clone)]
pub struct MercadoPagoCardProvider {
    orders: OrdersClient,
}

impl MercadoPagoCardProvider {
    /// Charge through `http`, which already carries the access token
    /// (`MercadoPagoSettings::mercado_pago_kwargs`).
    #[must_use]
    pub const fn new(http: HttpClient, options: MercadoPagoProviderOptions) -> Self {
        Self {
            orders: OrdersClient::new(http, options),
        }
    }

    async fn create(&self, request: &CardChargeRequest) -> Result<CardCharge, PaymentError> {
        let amount: String = amount(request.amount_cents)?;
        let payment: Value = json!({
            "amount": amount,
            "payment_method": {
                "id": request.payment_method_id,
                "type": "credit_card",
                "token": request.card_token,
                "installments": request.installments,
            },
        });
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
        if !request.capture {
            body.insert("capture_mode".to_owned(), "manual".into());
        }
        if let Some(description) = &request.description {
            body.insert("description".to_owned(), description.clone().into());
        }
        let order: Order = self
            .orders
            .create(&body, &request.reference, |_| Uuid::new_v4().to_string())
            .await
            .map_err(outcome)?;
        to_card_charge(order).map_err(unreadable)
    }

    /// The card charge a delivery carries, `None` when its order is not a
    /// card's.
    ///
    /// # Errors
    ///
    /// [`PaymentError::Invalid`] when the order has no id or no readable
    /// amount.
    pub fn charge_from_delivery(
        delivery: &MercadoPagoOrderDelivery,
    ) -> Result<Option<CardCharge>, PaymentError> {
        delivery
            .order
            .as_ref()
            .filter(|order| {
                matches!(
                    text(payment_method(order), "type"),
                    Some("credit_card" | "debit_card")
                )
            })
            .map(|order| to_card_charge(order.clone()))
            .transpose()
            .map_err(PaymentError::Invalid)
    }
}

impl super::sealed::Sealed for MercadoPagoCardProvider {
    fn orders(&self) -> &OrdersClient {
        &self.orders
    }

    fn from_orders(orders: OrdersClient) -> Self {
        Self { orders }
    }
}

impl MercadoPagoAdapter for MercadoPagoCardProvider {}

impl CardProvider for MercadoPagoCardProvider {
    fn provider_name(&self) -> &str {
        PROVIDER_NAME
    }

    fn create_card_charge<'a>(
        &'a self,
        request: &'a CardChargeRequest,
    ) -> BoxFuture<'a, Result<CardCharge, PaymentError>> {
        Box::pin(self.create(request))
    }

    fn get_card_charge<'a>(
        &'a self,
        charge_id: &'a str,
    ) -> BoxFuture<'a, Result<CardCharge, PaymentError>> {
        Box::pin(
            async move { to_card_charge(self.orders.get(charge_id).await?).map_err(unreadable) },
        )
    }

    /// Capture, then read the order back: the capture's own answer carries
    /// no total.
    fn capture_card_charge<'a>(
        &'a self,
        charge_id: &'a str,
    ) -> BoxFuture<'a, Result<CardCharge, PaymentError>> {
        Box::pin(async move {
            self.orders
                .action(CAPTURE, charge_id, None, None)
                .await
                .map_err(outcome)?;
            let order: Order = self.orders.get(charge_id).await.map_err(applied)?;
            to_card_charge(order).map_err(unreadable)
        })
    }

    fn cancel_card_charge<'a>(
        &'a self,
        charge_id: &'a str,
    ) -> BoxFuture<'a, Result<CardCharge, PaymentError>> {
        Box::pin(async move {
            let order: Order = self.orders.action(CANCEL, charge_id, None, None).await?;
            to_card_charge(order).map_err(unreadable)
        })
    }

    /// Refund, then read the order back. The key is fresh per call, so **a
    /// second call is a second refund**: after a [`PaymentError::Failed`],
    /// read the charge before refunding again.
    fn refund_card_charge<'a>(
        &'a self,
        charge_id: &'a str,
        amount_cents: Option<i64>,
    ) -> BoxFuture<'a, Result<CardCharge, PaymentError>> {
        Box::pin(async move {
            to_card_charge(self.orders.refund(charge_id, amount_cents).await?).map_err(unreadable)
        })
    }
}
