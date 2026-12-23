//! `/v1/orders` with state: the port of
//! `testing/fakes/mercado_pago/orders_api.py`.

use std::collections::VecDeque;
use std::fmt;
use std::sync::Arc;

use axum::body::Bytes;
use indexmap::IndexMap;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::super::control::Shared;
use super::super::http::{FakeRequest, Outcome, fake_http_client_with};
use super::create::{
    Order, card_payment, decimal, invalid, new_order, pix_payment, read_cents, sent_payment,
};
use super::values::{
    ApiError, FakeOrderReply, FakeOrdersError, FakeOrdersSnapshot, MercadoPagoTransition, deadline,
    iso,
};
use super::{
    FAKE_WEBHOOK_SECRET, MercadoPagoDelivery, MercadoPagoDeliveryOptions,
    build_mercado_pago_delivery,
};
use crate::core::{UtcClock, utc_clock};
use crate::http_client::{HttpClient, HttpClientError, HttpClientOptions};
use crate::integrations::payment::mercado_pago::DEFAULT_BASE_URL;
use crate::python::{dumps_compact, repr_str};
use crate::schemas::link_headers::unquote;

/// The keys of a payment a capture answers with.
const CAPTURED_KEYS: [&str; 6] = [
    "id",
    "amount",
    "paid_amount",
    "status",
    "status_detail",
    "reference_id",
];

/// The keyword arguments of [`FakeMercadoPagoOrdersApi::new`].
#[derive(Clone)]
pub struct FakeMercadoPagoOrdersApiOptions {
    /// Signs every delivery the transitions return. Default:
    /// [`FAKE_WEBHOOK_SECRET`].
    pub webhook_secret: String,
    /// Source of `created_date` and `date_of_expiration`.
    pub clock: UtcClock,
}

impl Default for FakeMercadoPagoOrdersApiOptions {
    fn default() -> Self {
        Self {
            webhook_secret: FAKE_WEBHOOK_SECRET.to_owned(),
            clock: utc_clock(),
        }
    }
}

impl fmt::Debug for FakeMercadoPagoOrdersApiOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FakeMercadoPagoOrdersApiOptions")
            .finish_non_exhaustive()
    }
}

/// Everything the simulator knows.
struct State {
    orders: IndexMap<String, Order>,
    replies: IndexMap<String, FakeOrderReply>,
    declines: VecDeque<String>,
    lose_next_answer: bool,
    calls: Vec<(String, String)>,
    instance: String,
    minted: u64,
    webhook_secret: String,
    clock: UtcClock,
}

/// Mercado Pago's `/v1/orders`, answered in process: Python's
/// `FakeMercadoPagoOrdersAPI`.
///
/// Put its client under the real adapter and nothing else changes. Create is
/// idempotent on `X-Idempotency-Key`, a second body under the same key is a
/// `409`, and an order that was never created is a `404`. The moves only the
/// provider can make are methods, each returning the signed delivery.
///
/// A clone shares the orders.
///
/// ```
/// use tempest_rust_sdk::integrations::payment::adapters::{
///     MercadoPagoPixProvider, MercadoPagoProviderOptions,
/// };
/// use tempest_rust_sdk::integrations::payment::{
///     PaymentStatusEnum, PixCharge, PixChargeRequest, PixPayer, PixProvider,
/// };
/// use tempest_rust_sdk::testing::fakes::FakeMercadoPagoOrdersApi;
///
/// # tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
/// let api = FakeMercadoPagoOrdersApi::default();
/// let provider =
///     MercadoPagoPixProvider::new(api.http_client(), MercadoPagoProviderOptions::default());
/// let mut request: PixChargeRequest = PixChargeRequest::new(1_990, "order-1042").unwrap();
/// request.payer = Some(PixPayer {
///     email: Some("ana@example.com".to_owned()),
///     ..PixPayer::default()
/// });
/// let charge: PixCharge = provider.create_pix_charge(&request).await.unwrap();
/// assert_eq!(charge.status, PaymentStatusEnum::Pending);
///
/// api.pay(&charge.provider_charge_id).unwrap();
/// let paid: PixCharge = provider.get_pix_charge(&charge.provider_charge_id).await.unwrap();
/// assert_eq!(paid.status, PaymentStatusEnum::Paid);
/// # });
/// ```
#[derive(Clone)]
pub struct FakeMercadoPagoOrdersApi {
    state: Shared<State>,
}

impl fmt::Debug for FakeMercadoPagoOrdersApi {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FakeMercadoPagoOrdersApi")
            .finish_non_exhaustive()
    }
}

impl Default for FakeMercadoPagoOrdersApi {
    fn default() -> Self {
        Self::new(FakeMercadoPagoOrdersApiOptions::default())
    }
}

impl FakeMercadoPagoOrdersApi {
    /// Start with no orders.
    #[must_use]
    pub fn new(options: FakeMercadoPagoOrdersApiOptions) -> Self {
        let mut instance: String = Uuid::new_v4().simple().to_string().to_uppercase();
        instance.truncate(8);
        Self {
            state: Shared::new(State {
                orders: IndexMap::new(),
                replies: IndexMap::new(),
                declines: VecDeque::new(),
                lose_next_answer: false,
                calls: Vec::new(),
                instance,
                minted: 0,
                webhook_secret: options.webhook_secret,
                clock: options.clock,
            }),
        }
    }

    /// The secret deliveries are signed with.
    #[must_use]
    pub fn webhook_secret(&self) -> String {
        self.state.lock().webhook_secret.clone()
    }

    /// The method and path of every request answered, in order.
    #[must_use]
    pub fn calls(&self) -> Vec<(String, String)> {
        self.state.lock().calls.clone()
    }

    /// Every order id created, oldest first.
    #[must_use]
    pub fn order_ids(&self) -> Vec<String> {
        self.state.lock().orders.keys().cloned().collect()
    }

    /// Every order created, oldest first, as `GET /v1/orders/{id}` answers
    /// each.
    #[must_use]
    pub fn orders(&self) -> Vec<Map<String, Value>> {
        self.state.lock().orders.values().cloned().collect()
    }

    /// One order, as `GET /v1/orders/{id}` answers it.
    #[must_use]
    pub fn order(&self, order_id: &str) -> Option<Map<String, Value>> {
        self.state.lock().orders.get(order_id).cloned()
    }

    /// Resolve an order id or an `external_reference` to an order id. Of
    /// several orders with one reference, the most recent is meant.
    #[must_use]
    pub fn find_order_id(&self, reference: &str) -> Option<String> {
        self.state.lock().find(reference)
    }

    /// Copy the state that outlives a restart.
    #[must_use]
    pub fn snapshot(&self) -> FakeOrdersSnapshot {
        let state = self.state.lock();
        FakeOrdersSnapshot {
            orders: state.orders.clone(),
            replies: state.replies.clone(),
            instance: state.instance.clone(),
            minted: state.minted,
        }
    }

    /// Replace the orders, the replies and the id counter with a
    /// snapshot's.
    pub fn restore(&self, snapshot: FakeOrdersSnapshot) {
        let mut state = self.state.lock();
        state.orders = snapshot.orders;
        state.replies = snapshot.replies;
        state.instance = snapshot.instance;
        state.minted = snapshot.minted;
    }

    /// Make the next card create answer `402` with a failed order whose
    /// payment carries `status_detail`. The sandbox answered
    /// `rejected_by_issuer`.
    pub fn decline_next_card(&self, status_detail: impl Into<String>) {
        self.state.lock().declines.push_back(status_detail.into());
    }

    /// Apply the next `POST`, then lose the answer: the client sees a read
    /// timeout, and `make_fake_orders_app` a `500`.
    pub fn lose_next_answer(&self) {
        self.state.lock().lose_next_answer = true;
    }

    /// The client the adapters take, answered by this simulator. It retries
    /// with the default policy, so a lost answer is asked again.
    #[must_use]
    pub fn http_client(&self) -> HttpClient {
        self.http_client_with(HttpClientOptions::default())
    }

    /// As [`http_client`](Self::http_client), with your own options, such as
    /// a retry policy of one attempt. An empty `base_url` is Mercado Pago's.
    ///
    /// # Panics
    ///
    /// When [`HttpClient::new`] refuses the options.
    #[must_use]
    pub fn http_client_with(&self, mut options: HttpClientOptions) -> HttpClient {
        if options.base_url.is_empty() {
            DEFAULT_BASE_URL.clone_into(&mut options.base_url);
        }
        let api: Self = self.clone();
        fake_http_client_with(options, move |request: &FakeRequest| {
            let key: String = request.header("X-Idempotency-Key").unwrap_or_default();
            let answered: Option<(u16, Value)> =
                api.answer(request.method.as_str(), &request.path, &key, &request.body);
            match answered {
                Some((status, body)) => {
                    Outcome::bytes(status, Bytes::from(dumps_compact(&body, false)))
                }
                None => Outcome::Transport(HttpClientError::ReadTimeout),
            }
        })
    }

    /// Answer one request, whose `path` is still percent-encoded. `None` when
    /// [`lose_next_answer`](Self::lose_next_answer) took the answer.
    pub(super) fn answer(
        &self,
        method: &str,
        path: &str,
        key: &str,
        content: &[u8],
    ) -> Option<(u16, Value)> {
        let mut state = self.state.lock();
        let path: String = unquote(path);
        state.calls.push((method.to_owned(), path.clone()));
        match state.handle(method, &path, key, content) {
            Ok(answer) => answer,
            Err(error) => Some(error.answer()),
        }
    }

    /// Build the signed delivery about an order's current state.
    ///
    /// # Errors
    ///
    /// [`FakeOrdersError`] when no such order was created, or when the
    /// simulator's secret is blank.
    pub fn delivery(
        &self,
        order_id: &str,
        options: MercadoPagoDeliveryOptions,
    ) -> Result<MercadoPagoDelivery, FakeOrdersError> {
        self.state.lock().delivery(order_id, options)
    }

    /// Mark a pending Pix order paid, as the payer's bank would.
    ///
    /// # Errors
    ///
    /// [`FakeOrdersError`] when no such order was created, or it is not a
    /// pending Pix order.
    pub fn pay(&self, order_id: &str) -> Result<MercadoPagoDelivery, FakeOrdersError> {
        self.apply(order_id, MercadoPagoTransition::Pay, None)
    }

    /// Let a pending Pix order run out, as its deadline would.
    ///
    /// # Errors
    ///
    /// [`FakeOrdersError`] when no such order was created, or it is not a
    /// pending Pix order.
    pub fn expire(&self, order_id: &str) -> Result<MercadoPagoDelivery, FakeOrdersError> {
        self.apply(order_id, MercadoPagoTransition::Expire, None)
    }

    /// Fail a pending order, with `status_detail` on its payment
    /// (`rejected_by_issuer` when applied by name).
    ///
    /// # Errors
    ///
    /// [`FakeOrdersError`] when no such order was created, or it is not
    /// pending.
    pub fn fail(
        &self,
        order_id: &str,
        status_detail: &str,
    ) -> Result<MercadoPagoDelivery, FakeOrdersError> {
        let mut state = self.state.lock();
        state
            .moving(order_id, |order| fail(order, status_detail))
            .map(|(_, delivery)| delivery)
    }

    /// Cancel a pending order, as `POST /v1/orders/{id}/cancel` does.
    ///
    /// # Errors
    ///
    /// [`FakeOrdersError`] when no such order was created, or it is not
    /// pending.
    pub fn cancel(&self, order_id: &str) -> Result<MercadoPagoDelivery, FakeOrdersError> {
        self.apply(order_id, MercadoPagoTransition::Cancel, None)
    }

    /// Capture a card authorization, as `POST /v1/orders/{id}/capture` does.
    ///
    /// # Errors
    ///
    /// [`FakeOrdersError`] when no such order was created, or it is not
    /// waiting on capture.
    pub fn capture(&self, order_id: &str) -> Result<MercadoPagoDelivery, FakeOrdersError> {
        self.apply(order_id, MercadoPagoTransition::Capture, None)
    }

    /// Refund a processed order, as `POST /v1/orders/{id}/refund` does;
    /// `None` refunds what is left.
    ///
    /// # Errors
    ///
    /// [`FakeOrdersError`] when no such order was created, it is not
    /// `processed`, or the amount is not positive or exceeds what is left.
    pub fn refund(
        &self,
        order_id: &str,
        amount_cents: Option<i64>,
    ) -> Result<MercadoPagoDelivery, FakeOrdersError> {
        self.apply(order_id, MercadoPagoTransition::Refund, amount_cents)
    }

    /// Apply a transition by name. `amount_cents` is read by a refund only.
    ///
    /// # Errors
    ///
    /// [`FakeOrdersError`] when no such order was created, or the move does
    /// not apply to its state.
    pub fn apply(
        &self,
        order_id: &str,
        transition: MercadoPagoTransition,
        amount_cents: Option<i64>,
    ) -> Result<MercadoPagoDelivery, FakeOrdersError> {
        self.state
            .lock()
            .transition(order_id, transition, amount_cents)
            .map(|(_, delivery)| delivery)
    }

    /// Resolve `reference`, move the order and read it, as one step.
    #[cfg(feature = "api")]
    pub(crate) fn move_order(
        &self,
        reference: &str,
        transition: MercadoPagoTransition,
        amount_cents: Option<i64>,
    ) -> Result<(Map<String, Value>, MercadoPagoDelivery), FakeOrdersError> {
        let mut state = self.state.lock();
        let order_id: String = state
            .find(reference)
            .ok_or_else(|| FakeOrdersError::NotFound(reference.to_owned()))?;
        state.transition(&order_id, transition, amount_cents)
    }
}

impl State {
    /// Mint an id shaped like the provider's: 29 letters and digits, the
    /// middle ones this simulator's own.
    fn mint(&mut self, prefix: &str) -> String {
        self.minted += 1;
        format!("{prefix}FAKE{}{:014}", self.instance, self.minted)
    }

    fn find(&self, reference: &str) -> Option<String> {
        if self.orders.contains_key(reference) {
            return Some(reference.to_owned());
        }
        self.orders
            .iter()
            .rev()
            .find(|(_, order)| {
                order.get("external_reference").and_then(Value::as_str) == Some(reference)
            })
            .map(|(id, _)| id.clone())
    }

    fn handle(
        &mut self,
        method: &str,
        path: &str,
        key: &str,
        content: &[u8],
    ) -> Result<Option<(u16, Value)>, ApiError> {
        let segments: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
        if segments.get(..2) != Some(&["v1", "orders"]) || segments.len() > 4 {
            return Err(ApiError::new(
                404,
                "not_found",
                format!("No route for {path}"),
            ));
        }
        if method == "GET" && segments.len() == 3 {
            let order: Order = self.stored(segments[2])?.clone();
            return Ok(Some((200, Value::Object(order))));
        }
        if method != "POST" || segments.len() == 3 {
            return Err(ApiError::new(405, "method_not_allowed", path));
        }
        let route: String = format!("{method} {path}");
        if let Some(reply) = self.replies.get(key).filter(|_| !key.is_empty()) {
            if reply.route != route || reply.content != content {
                return Err(ApiError::new(
                    409,
                    "idempotency_key_already_used",
                    "The idempotency key was already used with another request.",
                ));
            }
            return Ok(Some((reply.status, reply.answer.clone())));
        }
        let (status, answer): (u16, Value) = self.post(&segments, content)?;
        if !key.is_empty() {
            self.replies.insert(
                key.to_owned(),
                FakeOrderReply {
                    route,
                    content: content.to_vec(),
                    status,
                    answer: answer.clone(),
                },
            );
        }
        if std::mem::take(&mut self.lose_next_answer) {
            return Ok(None);
        }
        Ok(Some((status, answer)))
    }

    /// Run a `POST` route.
    fn post(&mut self, segments: &[&str], content: &[u8]) -> Result<(u16, Value), ApiError> {
        let body: Option<Value> = if content.is_empty() {
            None
        } else {
            serde_json::from_slice(content)
                .map_err(|error| ApiError::new(400, "invalid_json", error.to_string()))?
        };
        let [_, _, order_id, action] = segments else {
            return self.create(body.as_ref());
        };
        let clock: UtcClock = Arc::clone(&self.clock);
        self.stored(order_id)?;
        match *action {
            "cancel" => {
                let order: &mut Order = self.stored(order_id)?;
                cancel(order)?;
                touch(order, &clock);
                Ok((200, Value::Object(order.clone())))
            }
            "capture" => {
                let order: &mut Order = self.stored(order_id)?;
                capture(order)?;
                touch(order, &clock);
                let captured: Map<String, Value> = CAPTURED_KEYS
                    .iter()
                    .filter_map(|key| Some(((*key).to_owned(), payment(order)?.get(*key)?.clone())))
                    .collect();
                Ok((200, moved(order, "payments", json!([captured]))))
            }
            "refund" => {
                let amount: Option<i64> = refund_amount(self.stored(order_id)?, body.as_ref())?;
                self.refund(order_id, amount)?;
                let order: &mut Order = self.stored(order_id)?;
                let refunds: Value = order["transactions"]["refunds"].clone();
                Ok((201, moved(order, "refunds", refunds)))
            }
            other => Err(ApiError::new(
                404,
                "not_found",
                format!("No order action {}", repr_str(other)),
            )),
        }
    }

    fn stored(&mut self, order_id: &str) -> Result<&mut Order, ApiError> {
        self.orders.get_mut(order_id).ok_or_else(|| {
            ApiError::new(
                404,
                "order_not_found",
                format!("Order {order_id} not found"),
            )
        })
    }

    fn create(&mut self, body: Option<&Value>) -> Result<(u16, Value), ApiError> {
        let body: &Map<String, Value> = body
            .and_then(Value::as_object)
            .ok_or_else(|| invalid("The body must be an object."))?;
        let (sent, method): (&Value, &Order) = sent_payment(body)?;
        let total: String = decimal(read_cents(body.get("total_amount"), "total_amount")?)?;
        let amount_cents: i64 = read_cents(sent.get("amount"), "amount")?;
        let amount: String = decimal(amount_cents)?;
        let now = (self.clock)();
        let pix: bool = method.get("id").and_then(Value::as_str) == Some("pix");
        let payment_id: String = self.mint("PAY");
        let order_id: String = self.mint("ORD");
        let expires = if pix {
            Some(deadline(now, sent.get("expiration_time"))?)
        } else {
            None
        };
        let mut paid: Map<String, Value> = Map::from_iter([
            ("id".to_owned(), payment_id.clone().into()),
            ("amount".to_owned(), amount.clone().into()),
            ("reference_id".to_owned(), "0000000000".into()),
        ]);
        let (order_status, detail, declined): (&str, &str, Option<String>) =
            if let Some(expires) = expires {
                pix_payment(&mut paid, sent, &order_id, expires);
                ("action_required", "waiting_transfer", None)
            } else {
                card_payment(&mut paid, method, amount_cents)?;
                if let Some(reason) = self.declines.pop_front() {
                    ("failed", "failed", Some(reason))
                } else if body.get("capture_mode").and_then(Value::as_str) == Some("manual") {
                    ("action_required", "waiting_capture", None)
                } else {
                    ("processed", "accredited", None)
                }
            };
        let mut order: Order = new_order(body, &order_id, &total, now, &paid);
        set(&mut order, order_status, detail, None, declined.as_deref());
        touch(&mut order, &self.clock);
        self.orders.insert(order_id, order.clone());
        Ok(match declined {
            None => (201, Value::Object(order)),
            Some(reason) => (
                402,
                json!({
                    "errors": [{
                        "code": "failed",
                        "message": "The following transactions failed",
                        "details": [format!("{payment_id}: {reason}")],
                    }],
                    "data": order,
                }),
            ),
        })
    }

    /// Refund a processed order: `None` is what is left.
    fn refund(&mut self, order_id: &str, amount_cents: Option<i64>) -> Result<(), ApiError> {
        let clock: UtcClock = Arc::clone(&self.clock);
        let order: &mut Order = self.stored(order_id)?;
        let status: &str = field(order, "status");
        if status != "processed" {
            return Err(ApiError::new(
                409,
                "cannot_refund_order",
                format!(
                    "the order cannot be refunded because the current status, '{status}', \
                     doesn't allow refunds. The order must be in 'processed' status to be refunded."
                ),
            ));
        }
        let total: i64 = read_cents(order.get("total_amount"), "total_amount")?;
        let left: i64 = total - refunded(order)?;
        let amount: i64 = amount_cents.unwrap_or(left);
        if amount <= 0 || amount > left {
            return Err(ApiError::new(
                400,
                "invalid_refund_amount",
                format!("Cannot refund {amount} cents; {left} left."),
            ));
        }
        let refund_id: String = self.mint("REF");
        let order: &mut Order = self.stored(order_id)?;
        let entry: Value = json!({
            "id": refund_id,
            "transaction_id": payment(order).and_then(|payment| payment.get("id")).cloned(),
            "reference_id": "0000000000",
            "amount": decimal(amount)?,
            "status": "processed",
        });
        if let Some(transactions) = order.get_mut("transactions").and_then(Value::as_object_mut)
            && let Some(refunds) = transactions
                .entry("refunds")
                .or_insert_with(|| json!([]))
                .as_array_mut()
        {
            refunds.push(entry);
        }
        let refunded: i64 = refunded(order)?;
        if let Some(payment) = payment_mut(order) {
            payment.insert("refunded_amount".to_owned(), decimal(refunded)?.into());
        }
        if refunded == total {
            set(order, "refunded", "refunded", None, None);
        } else {
            set(order, "processed", "partially_refunded", None, None);
        }
        touch(order, &clock);
        Ok(())
    }

    fn delivery(
        &self,
        order_id: &str,
        options: MercadoPagoDeliveryOptions,
    ) -> Result<MercadoPagoDelivery, FakeOrdersError> {
        let order: &Order = self
            .orders
            .get(order_id)
            .ok_or_else(|| FakeOrdersError::NotFound(order_id.to_owned()))?;
        build_mercado_pago_delivery(order, &self.webhook_secret, options)
            .map_err(FakeOrdersError::Refused)
    }

    /// Move an order with `change` and announce it.
    fn moving(
        &mut self,
        order_id: &str,
        change: impl FnOnce(&mut Order) -> Result<(), ApiError>,
    ) -> Result<(Order, MercadoPagoDelivery), FakeOrdersError> {
        let clock: UtcClock = Arc::clone(&self.clock);
        let order: &mut Order = self
            .orders
            .get_mut(order_id)
            .ok_or_else(|| FakeOrdersError::NotFound(order_id.to_owned()))?;
        change(order)?;
        touch(order, &clock);
        self.announce(order_id)
    }

    fn announce(&self, order_id: &str) -> Result<(Order, MercadoPagoDelivery), FakeOrdersError> {
        let delivery: MercadoPagoDelivery =
            self.delivery(order_id, MercadoPagoDeliveryOptions::default())?;
        let order: Order = self.orders.get(order_id).cloned().unwrap_or_default();
        Ok((order, delivery))
    }

    fn transition(
        &mut self,
        order_id: &str,
        transition: MercadoPagoTransition,
        amount_cents: Option<i64>,
    ) -> Result<(Order, MercadoPagoDelivery), FakeOrdersError> {
        match transition {
            MercadoPagoTransition::Pay => self.moving(order_id, pay),
            MercadoPagoTransition::Expire => self.moving(order_id, expire),
            MercadoPagoTransition::Fail => {
                self.moving(order_id, |order| fail(order, "rejected_by_issuer"))
            }
            MercadoPagoTransition::Cancel => self.moving(order_id, cancel),
            MercadoPagoTransition::Capture => self.moving(order_id, capture),
            MercadoPagoTransition::Refund => {
                if !self.orders.contains_key(order_id) {
                    return Err(FakeOrdersError::NotFound(order_id.to_owned()));
                }
                self.refund(order_id, amount_cents)?;
                self.announce(order_id)
            }
        }
    }
}

fn field<'a>(order: &'a Order, key: &str) -> &'a str {
    order.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn payment(order: &Order) -> Option<&Map<String, Value>> {
    order
        .get("transactions")?
        .get("payments")?
        .get(0)?
        .as_object()
}

fn payment_mut(order: &mut Order) -> Option<&mut Map<String, Value>> {
    order
        .get_mut("transactions")?
        .get_mut("payments")?
        .get_mut(0)?
        .as_object_mut()
}

fn is_pix(order: &Order) -> bool {
    payment(order).and_then(|payment| payment.get("payment_method")?.get("id")?.as_str())
        == Some("pix")
}

/// Move an order and its payment to a state; the payment follows the order
/// unless told otherwise.
fn set(
    order: &mut Order,
    status: &str,
    detail: &str,
    payment_status: Option<&str>,
    payment_detail: Option<&str>,
) {
    order.insert("status".to_owned(), status.into());
    order.insert("status_detail".to_owned(), detail.into());
    if let Some(payment) = payment_mut(order) {
        payment.insert("status".to_owned(), payment_status.unwrap_or(status).into());
        payment.insert(
            "status_detail".to_owned(),
            payment_detail.unwrap_or(detail).into(),
        );
    }
}

fn touch(order: &mut Order, clock: &UtcClock) {
    order.insert("last_updated_date".to_owned(), iso(clock()).into());
}

/// Remove the QR fields, as a paid or expired Pix order reads.
fn drop_qr(order: &mut Order) {
    if let Some(method) = payment_mut(order)
        .and_then(|payment| payment.get_mut("payment_method"))
        .and_then(Value::as_object_mut)
    {
        for key in ["ticket_url", "qr_code", "qr_code_base64"] {
            method.shift_remove(key);
        }
    }
}

fn pay(order: &mut Order) -> Result<(), ApiError> {
    if !is_pix(order) || field(order, "status_detail") != "waiting_transfer" {
        return Err(ApiError::new(
            409,
            "cannot_pay_order",
            "Not a pending Pix order.",
        ));
    }
    let id: String = field(order, "id").to_owned();
    let tail: &str = id.get(id.len().saturating_sub(12)..).unwrap_or(&id);
    if let Some(payment) = payment_mut(order) {
        let amount: Value = payment.get("amount").cloned().unwrap_or_default();
        payment.insert("paid_amount".to_owned(), amount);
        if let Some(method) = payment
            .get_mut("payment_method")
            .and_then(Value::as_object_mut)
        {
            method.insert("e2e_id".to_owned(), format!("E2EFAKE{tail}").into());
        }
    }
    drop_qr(order);
    set(order, "processed", "accredited", None, None);
    Ok(())
}

fn expire(order: &mut Order) -> Result<(), ApiError> {
    if !is_pix(order) || field(order, "status") != "action_required" {
        return Err(ApiError::new(
            409,
            "cannot_expire_order",
            "Not a pending Pix order.",
        ));
    }
    drop_qr(order);
    set(order, "canceled", "expired", Some("expired"), None);
    Ok(())
}

fn fail(order: &mut Order, status_detail: &str) -> Result<(), ApiError> {
    if field(order, "status") != "action_required" {
        return Err(ApiError::new(
            409,
            "cannot_fail_order",
            "Not a pending order.",
        ));
    }
    set(order, "failed", "failed", None, Some(status_detail));
    Ok(())
}

fn cancel(order: &mut Order) -> Result<(), ApiError> {
    let status: &str = field(order, "status");
    if status != "action_required" {
        return Err(ApiError::new(
            409,
            "cannot_cancel_order",
            format!(
                "The order cannot be canceled in status {}.",
                repr_str(status)
            ),
        ));
    }
    set(
        order,
        "canceled",
        "canceled",
        None,
        Some("canceled_transaction"),
    );
    if is_pix(order) {
        drop_qr(order);
    }
    Ok(())
}

fn capture(order: &mut Order) -> Result<(), ApiError> {
    if field(order, "status_detail") != "waiting_capture" {
        return Err(ApiError::new(
            409,
            "cannot_capture_order",
            format!(
                "The order cannot be captured in status {}.",
                repr_str(field(order, "status"))
            ),
        ));
    }
    set(order, "processed", "accredited", None, None);
    Ok(())
}

/// Sum the cents already refunded.
fn refunded(order: &Order) -> Result<i64, ApiError> {
    order
        .get("transactions")
        .and_then(|transactions| transactions.get("refunds"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|refund| read_cents(refund.get("amount"), "amount"))
        .sum()
}

/// The amount a refund request asks for, `None` without a body.
fn refund_amount(order: &Order, body: Option<&Value>) -> Result<Option<i64>, ApiError> {
    let Some(body) = body.filter(|body| !body.is_null()) else {
        return Ok(None);
    };
    let entry: Option<&Map<String, Value>> = body
        .get("transactions")
        .and_then(|entries| entries.get(0))
        .and_then(Value::as_object);
    let payment_id: Option<&Value> = payment(order).and_then(|payment| payment.get("id"));
    match entry.filter(|entry| entry.get("id") == payment_id) {
        Some(entry) => read_cents(entry.get("amount"), "amount").map(Some),
        None => Err(invalid("transactions[0].id is not the payment.")),
    }
}

/// The partial order a capture or a refund answers with.
fn moved(order: &Order, key: &str, entries: Value) -> Value {
    let mut transactions: Map<String, Value> = Map::new();
    transactions.insert(key.to_owned(), entries);
    json!({
        "id": order.get("id"),
        "status": order.get("status"),
        "status_detail": order.get("status_detail"),
        "transactions": transactions,
    })
}
