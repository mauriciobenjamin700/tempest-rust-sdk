//! Where a simulation reads and moves orders: in this process, or on a
//! `tempest mercado-pago fake-api`.

use std::fmt;
use std::time::Duration;

use serde::Serialize;
use serde_json::{Map, Value};

use super::provider_for::MercadoPagoConfigError;
use crate::core::BoxFuture;
use crate::python::{quote, repr_str, str_value};
use crate::testing::fakes::{
    FAKE_CONTROL_PREFIX, FakeMercadoPagoOrdersApi, FakeOrdersError, MercadoPagoDelivery,
    MercadoPagoTransition,
};

/// Seconds a request may take when no client is given.
const TIMEOUT: Duration = Duration::from_secs(10);

/// Why an order was not moved, or its webhook not delivered.
///
/// A webhook route that refused the delivery is not here: it is the
/// `delivery` of the result.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum MercadoPagoSimulationError {
    /// No order has this id or `external_reference`: Python's `KeyError`.
    UnknownOrder(String),
    /// The move does not apply to the order's state: Python's `ValueError`.
    Refused(String),
    /// The remote simulator or the service cannot be reached, or answered
    /// something that is not the simulator's: Python's `httpx.HTTPError`.
    Unavailable(String),
    /// The simulator was built without a target: Python's `RuntimeError`.
    NoTarget,
}

impl fmt::Display for MercadoPagoSimulationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownOrder(reference) => write!(formatter, "order {reference} not found"),
            Self::Refused(message) | Self::Unavailable(message) => formatter.write_str(message),
            Self::NoTarget => formatter.write_str(
                "MercadoPagoSimulator::apply needs a `target`; use `apply_to` with one instead.",
            ),
        }
    }
}

impl std::error::Error for MercadoPagoSimulationError {}

impl From<FakeOrdersError> for MercadoPagoSimulationError {
    fn from(error: FakeOrdersError) -> Self {
        match error {
            FakeOrdersError::NotFound(reference) => Self::UnknownOrder(reference),
            FakeOrdersError::Refused(message) => Self::Refused(message),
        }
    }
}

/// The order after a move, and the delivery `action` that announces it.
pub type MercadoPagoSimulatedMove = (Map<String, Value>, String);

/// Where the simulation reads and moves orders.
///
/// [`FakeMercadoPagoOrdersApi`] is one, in this process;
/// [`RemoteMercadoPagoSimulation`] is another, over HTTP. A `reference` is an
/// order id or the `external_reference` the service sent on create, the most
/// recent order when several share it.
pub trait MercadoPagoSimulationBackend: Send + Sync {
    /// List every order, oldest first.
    ///
    /// # Errors
    ///
    /// [`MercadoPagoSimulationError::Unavailable`].
    fn list_orders(
        &self,
    ) -> BoxFuture<'_, Result<Vec<Map<String, Value>>, MercadoPagoSimulationError>>;

    /// Read one order.
    ///
    /// # Errors
    ///
    /// [`MercadoPagoSimulationError`] when no order matches.
    fn find_order<'a>(
        &'a self,
        reference: &'a str,
    ) -> BoxFuture<'a, Result<Map<String, Value>, MercadoPagoSimulationError>>;

    /// Apply a transition, and return the order after it with the delivery
    /// `action` announcing it.
    ///
    /// # Errors
    ///
    /// [`MercadoPagoSimulationError`] when no order matches or the move does
    /// not apply.
    fn apply<'a>(
        &'a self,
        reference: &'a str,
        transition: MercadoPagoTransition,
        amount_cents: Option<i64>,
    ) -> BoxFuture<'a, Result<MercadoPagoSimulatedMove, MercadoPagoSimulationError>>;

    /// The secret this simulator signs with, used when the service
    /// configured none. Only a simulator in the same process has one.
    fn webhook_secret(&self) -> Option<String> {
        None
    }
}

impl MercadoPagoSimulationBackend for FakeMercadoPagoOrdersApi {
    fn list_orders(
        &self,
    ) -> BoxFuture<'_, Result<Vec<Map<String, Value>>, MercadoPagoSimulationError>> {
        Box::pin(async { Ok(self.orders()) })
    }

    fn find_order<'a>(
        &'a self,
        reference: &'a str,
    ) -> BoxFuture<'a, Result<Map<String, Value>, MercadoPagoSimulationError>> {
        Box::pin(async move {
            self.find_order_id(reference)
                .and_then(|id| self.order(&id))
                .ok_or_else(|| MercadoPagoSimulationError::UnknownOrder(reference.to_owned()))
        })
    }

    fn apply<'a>(
        &'a self,
        reference: &'a str,
        transition: MercadoPagoTransition,
        amount_cents: Option<i64>,
    ) -> BoxFuture<'a, Result<MercadoPagoSimulatedMove, MercadoPagoSimulationError>> {
        Box::pin(async move {
            let (order, delivery): (Map<String, Value>, MercadoPagoDelivery) =
                self.move_order(reference, transition, amount_cents)?;
            Ok((order, delivery.action().to_owned()))
        })
    }

    fn webhook_secret(&self) -> Option<String> {
        Some(Self::webhook_secret(self))
    }
}

/// The client a simulation sends with when none is given. It never retries,
/// because a repeated transition would refund twice, and follows no redirect.
pub(super) fn network_client(
    client: Option<reqwest::Client>,
) -> Result<reqwest::Client, MercadoPagoConfigError> {
    client.map_or_else(
        || {
            reqwest::Client::builder()
                .connect_timeout(TIMEOUT)
                .timeout(TIMEOUT)
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|error| MercadoPagoConfigError::Invalid(error.to_string()))
        },
        Ok,
    )
}

/// A transport failure, without the URL's query.
pub(super) fn unavailable(what: &str, error: reqwest::Error) -> MercadoPagoSimulationError {
    MercadoPagoSimulationError::Unavailable(format!("{what}: {}", error.without_url()))
}

/// Drive a `tempest mercado-pago fake-api` running in another process:
/// Python's `RemoteMercadoPagoSimulation`.
///
/// The simulator in memory lives in one process. When a worker also reads
/// orders, run the fake-api once, point every process's
/// `MERCADOPAGO_BASE_URL` at it, and simulate over this backend. It only ever
/// calls [`FAKE_CONTROL_PREFIX`], which Mercado Pago does not have.
#[derive(Clone)]
pub struct RemoteMercadoPagoSimulation {
    base_url: String,
    client: reqwest::Client,
}

impl fmt::Debug for RemoteMercadoPagoSimulation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RemoteMercadoPagoSimulation")
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

/// An answer of the fake-api, read whole.
struct Answer {
    status: u16,
    content_type: String,
    text: String,
}

impl RemoteMercadoPagoSimulation {
    /// Point at a running fake-api, such as `http://mp-fake:8090`. `client`
    /// `None` builds one that gives up after 10 seconds.
    ///
    /// # Errors
    ///
    /// [`MercadoPagoConfigError`] when no client can be built.
    pub fn new(
        base_url: &str,
        client: Option<reqwest::Client>,
    ) -> Result<Self, MercadoPagoConfigError> {
        Ok(Self {
            base_url: base_url.trim_end_matches('/').to_owned(),
            client: network_client(client)?,
        })
    }

    /// The URL of `reference`'s control route. A dot segment is no order: a
    /// URL would swallow it and reach another route.
    fn url(&self, reference: &str) -> Result<String, MercadoPagoSimulationError> {
        if matches!(reference, "" | "." | "..") {
            return Err(MercadoPagoSimulationError::UnknownOrder(
                reference.to_owned(),
            ));
        }
        Ok(format!(
            "{}{FAKE_CONTROL_PREFIX}/orders/{}",
            self.base_url,
            quote(reference, b"")
        ))
    }

    async fn send(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<Answer, MercadoPagoSimulationError> {
        let failed = |error: reqwest::Error| unavailable(&self.base_url, error);
        let response: reqwest::Response = request.send().await.map_err(failed)?;
        Ok(Answer {
            status: response.status().as_u16(),
            content_type: response
                .headers()
                .get("content-type")
                .and_then(|value| value.to_str().ok())
                .unwrap_or("no content-type")
                .to_owned(),
            text: response.text().await.map_err(failed)?,
        })
    }

    /// The JSON of a `2xx`, or what the status means.
    fn checked(
        &self,
        answer: &Answer,
        reference: &str,
    ) -> Result<Value, MercadoPagoSimulationError> {
        let body: Option<Value> = serde_json::from_str(&answer.text).ok();
        match answer.status {
            404 => Err(MercadoPagoSimulationError::UnknownOrder(
                reference.to_owned(),
            )),
            409 => Err(MercadoPagoSimulationError::Refused(body.map_or_else(
                || answer.text.clone(),
                |body| str_value(body.get("error").unwrap_or(&body)),
            ))),
            200..=299 => body.ok_or_else(|| {
                MercadoPagoSimulationError::Unavailable(format!(
                    "{} answered {} ({}) with a body that is not JSON; is it the fake-api?",
                    self.base_url, answer.status, answer.content_type
                ))
            }),
            status => Err(MercadoPagoSimulationError::Unavailable(format!(
                "{} answered {status}",
                self.base_url
            ))),
        }
    }

    /// One key the fake-api always sends.
    fn member(
        &self,
        answer: &Answer,
        body: &mut Value,
        key: &str,
    ) -> Result<Value, MercadoPagoSimulationError> {
        body.get_mut(key).map(Value::take).ok_or_else(|| {
            MercadoPagoSimulationError::Unavailable(format!(
                "{} answered {} without {}; is it the fake-api?",
                self.base_url,
                answer.status,
                repr_str(key)
            ))
        })
    }

    /// An order, which is an object.
    fn order(
        &self,
        answer: &Answer,
        order: Value,
    ) -> Result<Map<String, Value>, MercadoPagoSimulationError> {
        match order {
            Value::Object(order) => Ok(order),
            _ => Err(MercadoPagoSimulationError::Unavailable(format!(
                "{} answered {} without an order; is it the fake-api?",
                self.base_url, answer.status
            ))),
        }
    }
}

impl MercadoPagoSimulationBackend for RemoteMercadoPagoSimulation {
    fn list_orders(
        &self,
    ) -> BoxFuture<'_, Result<Vec<Map<String, Value>>, MercadoPagoSimulationError>> {
        Box::pin(async {
            let url: String = format!("{}{FAKE_CONTROL_PREFIX}/orders", self.base_url);
            let answer: Answer = self.send(self.client.get(url)).await?;
            let mut body: Value = self.checked(&answer, "")?;
            let listed: Value = self.member(&answer, &mut body, "orders")?;
            let mut orders: Vec<Map<String, Value>> = Vec::new();
            for id in listed.as_array().into_iter().flatten() {
                orders.push(self.find_order(&str_value(id)).await?);
            }
            Ok(orders)
        })
    }

    fn find_order<'a>(
        &'a self,
        reference: &'a str,
    ) -> BoxFuture<'a, Result<Map<String, Value>, MercadoPagoSimulationError>> {
        Box::pin(async move {
            let answer: Answer = self.send(self.client.get(self.url(reference)?)).await?;
            let body: Value = self.checked(&answer, reference)?;
            self.order(&answer, body)
        })
    }

    fn apply<'a>(
        &'a self,
        reference: &'a str,
        transition: MercadoPagoTransition,
        amount_cents: Option<i64>,
    ) -> BoxFuture<'a, Result<MercadoPagoSimulatedMove, MercadoPagoSimulationError>> {
        Box::pin(async move {
            let query: String =
                amount_cents.map_or_else(String::new, |cents| format!("?amount_cents={cents}"));
            let url: String = format!("{}/{transition}{query}", self.url(reference)?);
            let answer: Answer = self.send(self.client.post(url)).await?;
            let mut body: Value = self.checked(&answer, reference)?;
            let order: Value = self.member(&answer, &mut body, "order")?;
            let action: Value = self.member(&answer, &mut body, "action")?;
            Ok((self.order(&answer, order)?, str_value(&action)))
        })
    }
}

/// What the service's webhook route answered to a simulated delivery.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MercadoPagoSimulatedDeliverySchema {
    /// The delivery's `action`.
    pub action: String,
    /// The webhook route's status: `401` for a signature mismatch, `500`
    /// when the handler failed.
    pub status_code: u16,
    /// The webhook route's body, decoded when it is JSON.
    pub body: Value,
}

/// The answer of a simulation route.
#[derive(Clone, PartialEq, Serialize)]
pub struct MercadoPagoSimulationResultSchema {
    /// The order after the move, as `GET /v1/orders/{id}` answers it.
    pub order: Map<String, Value>,
    /// How the webhook went.
    pub delivery: MercadoPagoSimulatedDeliverySchema,
}

impl fmt::Debug for MercadoPagoSimulationResultSchema {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MercadoPagoSimulationResultSchema")
            .field("order_status", &self.order.get("status"))
            .field("delivery", &self.delivery)
            .finish_non_exhaustive()
    }
}
