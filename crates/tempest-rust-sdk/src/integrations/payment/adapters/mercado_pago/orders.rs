//! The Orders API client the Pix and card adapters share.

use std::fmt;
use std::sync::Arc;

use reqwest::Method;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::mapping::{
    DEFAULT_ACTION_RETRY_DELAYS, IDEMPOTENCY_KEY_REUSED_CODE, ORDER_TOPIC, REFUND_RETRYABLE_ERRORS,
    REFUSED_CONFLICT_CODES, RETRYABLE_ACTION_ERRORS, error_codes, first_payment, is_order_id, text,
};
use crate::http_client::{HttpClient, HttpResponse};
use crate::integrations::payment::api::{Call, Key, PaymentApi};
use crate::integrations::payment::mercado_pago::{MercadoPagoWebhookEvent, from_cents};
use crate::integrations::payment::{PaymentClientError, PaymentError};
use crate::python::{loads, repr_str};
use crate::retry::{Sleep, seconds, tokio_sleep};
#[cfg(feature = "testing")]
use crate::testing::fakes::FakeMercadoPagoOrdersApi;

/// An order as decoded.
pub(super) type Order = Map<String, Value>;

/// Builds the `X-Idempotency-Key` of a create from the charge's reference.
pub type MercadoPagoIdempotencyKey = Arc<dyn Fn(&str) -> String + Send + Sync>;

/// The keyword arguments of [`MercadoPagoPixProvider`](super::MercadoPagoPixProvider)
/// and [`MercadoPagoCardProvider`](super::MercadoPagoCardProvider).
#[derive(Clone)]
pub struct MercadoPagoProviderOptions {
    /// Builds the key of a create. `None` is the adapter's default: for Pix
    /// [`reference_idempotency_key`](super::reference_idempotency_key), so
    /// two creates of one reference are one order; for a card a UUID4 per
    /// call, because a declined card is tried again with another token.
    pub idempotency_key: Option<MercadoPagoIdempotencyKey>,
    /// Seconds before each retry of a capture, cancel or refund answered
    /// with one of [`RETRYABLE_ACTION_ERRORS`]. Empty turns the retry off.
    pub action_retry_delays: Vec<f64>,
    /// What the retry awaits between attempts.
    pub sleep: Sleep,
}

impl Default for MercadoPagoProviderOptions {
    fn default() -> Self {
        Self {
            idempotency_key: None,
            action_retry_delays: DEFAULT_ACTION_RETRY_DELAYS.to_vec(),
            sleep: tokio_sleep(),
        }
    }
}

impl fmt::Debug for MercadoPagoProviderOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MercadoPagoProviderOptions")
            .field("idempotency_key", &self.idempotency_key.is_some())
            .field("action_retry_delays", &self.action_retry_delays)
            .finish_non_exhaustive()
    }
}

/// A verified notification, plus the order read because of it: Python's
/// `MercadoPagoOrderDelivery`.
///
/// Behind `api`, a handler takes it as an argument: see
/// `MercadoPagoWebhookDeliveryVerification`.
#[derive(Clone, PartialEq)]
pub struct MercadoPagoOrderDelivery {
    /// The verified notification. Only its `data_id` is signed.
    pub notification: MercadoPagoWebhookEvent,
    /// The order as the API answered it now. `None` when the delivery is
    /// not about an order, its `data.id` is not an order id, or the API
    /// answered `404`: the dashboard's test notification signs a made-up id,
    /// and an error there would make the provider retry forever.
    pub order: Option<Map<String, Value>>,
}

impl fmt::Debug for MercadoPagoOrderDelivery {
    /// The notification and the order's state: the order describes a payer.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MercadoPagoOrderDelivery")
            .field("notification", &self.notification)
            .field("order_status", &self.order_status())
            .finish_non_exhaustive()
    }
}

impl MercadoPagoOrderDelivery {
    /// The order's `status`, as the provider spells it.
    #[must_use]
    pub fn order_status(&self) -> Option<&str> {
        self.order.as_ref()?.get("status")?.as_str()
    }
}

/// An error after which the call may have been applied, and is not to be sent
/// again without looking.
pub(super) fn applied(error: PaymentError) -> PaymentError {
    match error {
        PaymentError::Failed(_) => error,
        other => PaymentError::Failed(Box::new(other)),
    }
}

/// A `2xx` whose body lacks what the contract needs.
pub(super) fn unreadable(message: String) -> PaymentError {
    PaymentError::Failed(message.into())
}

/// Create, read and act on an order.
#[derive(Clone)]
pub struct OrdersClient {
    api: PaymentApi,
    options: MercadoPagoProviderOptions,
    #[cfg(feature = "testing")]
    simulation: Option<FakeMercadoPagoOrdersApi>,
}

impl fmt::Debug for OrdersClient {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OrdersClient")
            .field("api", &self.api)
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl OrdersClient {
    pub(super) const fn new(http: HttpClient, options: MercadoPagoProviderOptions) -> Self {
        Self {
            api: PaymentApi::new(http),
            options,
            #[cfg(feature = "testing")]
            simulation: None,
        }
    }

    /// The same client, known to run over `api`.
    #[cfg(feature = "testing")]
    pub(super) fn simulated(mut self, api: FakeMercadoPagoOrdersApi) -> Self {
        self.simulation = Some(api);
        self
    }

    /// The simulator this client runs over.
    #[cfg(feature = "testing")]
    pub(super) const fn simulation(&self) -> Option<&FakeMercadoPagoOrdersApi> {
        self.simulation.as_ref()
    }

    /// Create an order. A declined card is a `402` whose `data` is the
    /// order, which is the answer and not an error.
    pub(super) async fn create(
        &self,
        body: &Order,
        reference: &str,
        default_key: fn(&str) -> String,
    ) -> Result<Order, PaymentClientError> {
        let key: String = self
            .options
            .idempotency_key
            .as_ref()
            .map_or_else(|| default_key(reference), |build| build(reference));
        let call: Call = Call::new(Method::POST, "/v1/orders", &[])
            .header("X-Idempotency-Key", Some(&key))
            .object(body)
            .once_without(&Key::Header("X-Idempotency-Key"));
        match self.api.send(call).await {
            Ok(answer) => answer.object(),
            Err(error) => match declined(&error) {
                Some(order) => Ok(order),
                None => Err(error),
            },
        }
    }

    pub(super) async fn get(&self, order_id: &str) -> Result<Order, PaymentError> {
        let call: Call = Call::new(Method::GET, "/v1/orders/{order_id}", &[&order_id]);
        Ok(self.api.send(call).await?.object()?)
    }

    /// Post `cancel`, `capture` or `refund`. An answer that means "not yet"
    /// is retried after each delay with the **same** key, so a retry cannot
    /// apply the action twice.
    ///
    /// When a retry of a capture or a refund is refused, the error is the
    /// first one: the refusal may be about what that attempt did.
    pub(super) async fn action(
        &self,
        route: &'static str,
        order_id: &str,
        body: Option<&Order>,
        key: Option<String>,
    ) -> Result<Order, PaymentClientError> {
        let key: String = key.unwrap_or_else(|| Uuid::new_v4().to_string());
        let mut delays = self.options.action_retry_delays.iter();
        let mut doubt: Option<PaymentClientError> = None;
        loop {
            let mut call: Call = Call::new(Method::POST, route, &[&order_id])
                .header("X-Idempotency-Key", Some(&key));
            if let Some(body) = body {
                call = call.object(body);
            }
            let error: PaymentClientError = match self.api.send(call).await {
                Ok(answer) => return answer.object(),
                Err(error) => error,
            };
            match delays.next() {
                Some(delay) if is_retryable(&error, route == REFUND) => {
                    if route != CANCEL && !refuses(&error) {
                        doubt.get_or_insert(error);
                    }
                    (self.options.sleep)(seconds(*delay)).await;
                }
                _ if refuses(&error) && !has_code(&error, IDEMPOTENCY_KEY_REUSED_CODE) => {
                    return Err(doubt.unwrap_or(error));
                }
                _ => return Err(error),
            }
        }
    }

    /// The body of a refund of `amount_cents` of the order's payment.
    pub(super) fn partial_refund(
        order_id: &str,
        order: &Order,
        amount_cents: i64,
    ) -> Result<Order, PaymentError> {
        let payment_id: &str = text(first_payment(order), "id").ok_or_else(|| {
            PaymentError::Invalid(format!(
                "Order {} has no payment to refund.",
                repr_str(order_id)
            ))
        })?;
        let entry: Value = json!({"id": payment_id, "amount": amount(amount_cents)?});
        Ok(Map::from_iter([(
            "transactions".to_owned(),
            Value::Array(vec![entry]),
        )]))
    }

    /// Refund an order in full or in part, then read it back: the refund's
    /// own answer carries no amount of the order.
    pub(super) async fn refund(
        &self,
        order_id: &str,
        amount_cents: Option<i64>,
    ) -> Result<Order, PaymentError> {
        let body: Option<Order> = match positive(amount_cents)? {
            Some(cents) => Some(Self::partial_refund(
                order_id,
                &self.get(order_id).await?,
                cents,
            )?),
            None => None,
        };
        self.action(REFUND, order_id, body.as_ref(), None)
            .await
            .map_err(outcome)?;
        self.get(order_id).await.map_err(applied)
    }

    /// Read the order a verified notification points at, by the one value
    /// the signature covers.
    pub(super) async fn read_delivery(
        &self,
        notification: MercadoPagoWebhookEvent,
    ) -> Result<MercadoPagoOrderDelivery, PaymentError> {
        let about_order: bool = notification.topic == ORDER_TOPIC
            || notification
                .payload
                .get("action")
                .and_then(Value::as_str)
                .is_some_and(|action| action.starts_with("order."));
        let order: Option<Order> = if about_order && is_order_id(&notification.data_id) {
            match self.get(&notification.data_id).await {
                Ok(order) => Some(order),
                Err(PaymentError::Status { status: 404, .. }) => None,
                Err(error) => return Err(error),
            }
        } else {
            None
        };
        Ok(MercadoPagoOrderDelivery {
            notification,
            order,
        })
    }
}

/// Route of a cancel.
pub(super) const CANCEL: &str = "/v1/orders/{order_id}/cancel";

/// Route of a capture.
pub(super) const CAPTURE: &str = "/v1/orders/{order_id}/capture";

/// Route of a refund.
pub(super) const REFUND: &str = "/v1/orders/{order_id}/refund";

/// Cents as the decimal string the Orders API takes.
pub(super) fn amount(cents: i64) -> Result<String, PaymentError> {
    from_cents(cents)
        .map(|amount| amount.to_string())
        .map_err(|error| PaymentError::Invalid(error.to_string()))
}

/// Refuse a partial amount that is not positive, before anything is sent.
pub(super) fn positive(amount_cents: Option<i64>) -> Result<Option<i64>, PaymentError> {
    match amount_cents {
        Some(cents) if cents <= 0 => Err(PaymentError::Invalid(format!(
            "amount_cents must be positive: {cents}"
        ))),
        other => Ok(other),
    }
}

/// The order of a declined card.
fn declined(error: &PaymentClientError) -> Option<Order> {
    let PaymentClientError::Status { response, .. } = error else {
        return None;
    };
    if response.status != 402 {
        return None;
    }
    match loads(&response.content).ok()?.get_mut("data")?.take() {
        Value::Object(order) => Some(order),
        _ => None,
    }
}

/// The error of a call that moves money: only an answer that proves nothing
/// was done stays a [`PaymentError::Status`].
///
/// `408`, `425`, `429`, a `409` whose code is not in
/// [`REFUSED_CONFLICT_CODES`] and any status outside the refusals become
/// [`PaymentError::Failed`], as a timeout does.
pub(super) fn outcome(error: PaymentClientError) -> PaymentError {
    let unclear: bool = matches!(error, PaymentClientError::Status { .. }) && !refuses(&error);
    let error: PaymentError = error.into();
    if unclear { applied(error) } else { error }
}

/// Whether the error is an answer that proves the call was not applied.
fn refuses(error: &PaymentClientError) -> bool {
    matches!(error, PaymentClientError::Status { response, .. } if is_refusal(response))
}

/// Whether the error is an answer that carries `code`.
pub(super) fn has_code(error: &PaymentClientError, code: &str) -> bool {
    matches!(error, PaymentClientError::Status { response, .. }
        if error_codes(response).iter().any(|found| found == code))
}

/// Whether an answer that is not `2xx` proves the call was not applied.
pub(super) fn is_refusal(response: &HttpResponse) -> bool {
    match response.status {
        400..=406 | 411 | 413..=415 | 422 | 431 => true,
        409 => error_codes(response)
            .iter()
            .any(|code| REFUSED_CONFLICT_CODES.contains(&code.as_str())),
        _ => false,
    }
}

/// Whether the provider said "not yet".
fn is_retryable(error: &PaymentClientError, refund: bool) -> bool {
    let PaymentClientError::Status { response, .. } = error else {
        return false;
    };
    let response: &HttpResponse = response;
    let refund_codes: &[(u16, &str)] = if refund {
        &REFUND_RETRYABLE_ERRORS
    } else {
        &[]
    };
    let mut listed = RETRYABLE_ACTION_ERRORS
        .iter()
        .chain(refund_codes)
        .filter(|(status, _)| *status == response.status)
        .peekable();
    if listed.peek().is_none() {
        return false;
    }
    let codes: Vec<String> = error_codes(response);
    listed.any(|(_, code)| codes.iter().any(|found| found == code))
}
