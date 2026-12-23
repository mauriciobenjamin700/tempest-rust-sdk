//! The signed notification Mercado Pago sends about an order, for tests and
//! local simulations: the port of `testing/fakes/mercado_pago/delivery.py`.
//!
//! Public as `testing::fakes`; compiled for `cli` alone too, because
//! `tempest mercado-pago simulate-webhook` sends one. It signs with
//! [`sign_manifest`], which the verifier recomputes, so there is no second
//! copy of the manifest rules to drift.
#![cfg_attr(not(feature = "testing"), allow(dead_code))]

use std::fmt;

use axum::body::{Body, Bytes};
use axum::http::Request;
use indexmap::IndexMap;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::events::MercadoPagoEventEnum;
use super::webhooks::{
    MERCADO_PAGO_DATA_ID_QUERY, MERCADO_PAGO_REQUEST_ID_HEADER, MERCADO_PAGO_SIGNATURE_HEADER,
    SignedIds, sign_manifest,
};
use crate::core::unix_time;
use crate::python::{dumps_ascii, quote};

/// Prefix of the control routes of `make_fake_orders_app`. Mercado Pago has
/// nothing under it.
pub const FAKE_CONTROL_PREFIX: &str = "/_fake";

/// The secret `FakeMercadoPagoOrdersApi` signs with by default.
///
/// A fixed, **public** value: it only authenticates the simulator to a
/// service under test.
pub const FAKE_WEBHOOK_SECRET: &str = "tempest-fake-mercado-pago-webhook-secret";

/// `application_id` of a simulated order and delivery, not a real
/// application.
pub const FAKE_APPLICATION_ID: &str = "2000000002";

/// `user_id` of a simulated order and delivery.
pub const FAKE_USER_ID: &str = "1000000001";

/// The `action` of a delivery about `order`: `order.<status>`, or
/// `order.updated` when the order has no status.
///
/// Only `order.canceled` was observed on a live delivery; the other names
/// extend the same rule. Do not branch on the action: read the order again.
#[must_use]
pub fn order_action(order: &Map<String, Value>) -> String {
    let status: &str = order
        .get("status")
        .and_then(Value::as_str)
        .filter(|status| !status.is_empty())
        .unwrap_or("updated");
    format!("{}.{status}", MercadoPagoEventEnum::Order.value())
}

/// The keyword arguments of [`build_mercado_pago_delivery`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MercadoPagoDeliveryOptions {
    /// The body's `action`; [`order_action`] when `None` or empty.
    pub action: Option<String>,
    /// The `x-request-id`; a UUID4 when `None` or empty.
    pub request_id: Option<String>,
    /// The signature's timestamp in seconds; now when `None`. An old one
    /// tests the verifier's window.
    pub ts: Option<i64>,
    /// The body's `live_mode`. Default: `false`.
    pub live_mode: bool,
    /// The body's `application_id`. Default: [`FAKE_APPLICATION_ID`].
    pub application_id: String,
    /// The body's `user_id`. Default: [`FAKE_USER_ID`].
    pub user_id: String,
}

impl Default for MercadoPagoDeliveryOptions {
    fn default() -> Self {
        Self {
            action: None,
            request_id: None,
            ts: None,
            live_mode: false,
            application_id: FAKE_APPLICATION_ID.to_owned(),
            user_id: FAKE_USER_ID.to_owned(),
        }
    }
}

/// One signed notification, ready to send to a webhook route.
#[derive(Clone, PartialEq)]
pub struct MercadoPagoDelivery {
    /// The query string: `data.id`, `type` and, when the order has one,
    /// `data.external_reference`.
    pub query: IndexMap<String, String>,
    /// `x-signature`, `x-request-id` and `content-type`.
    pub headers: IndexMap<String, String>,
    /// The decoded body.
    pub payload: Map<String, Value>,
    /// The body exactly as it goes on the wire.
    pub body: Bytes,
    /// The order id the signature covers.
    pub data_id: String,
    /// The `x-request-id` the signature covers.
    pub request_id: String,
    /// The `ts` the signature covers, in seconds.
    pub timestamp: String,
}

impl fmt::Debug for MercadoPagoDelivery {
    /// What the signature covers, without the digest or the payload: a
    /// digest is valid until the window closes.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MercadoPagoDelivery")
            .field("action", &self.action())
            .field("data_id", &self.data_id)
            .field("request_id", &self.request_id)
            .field("timestamp", &self.timestamp)
            .finish_non_exhaustive()
    }
}

impl MercadoPagoDelivery {
    /// The body's `action`.
    #[must_use]
    pub fn action(&self) -> &str {
        self.payload
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or_default()
    }

    /// `endpoint` with this delivery's query string.
    #[must_use]
    pub fn url(&self, endpoint: &str) -> String {
        let query: Vec<String> = self
            .query
            .iter()
            .map(|(name, value)| format!("{name}={}", quote(value, b"").replace("%20", "+")))
            .collect();
        let separator: char = if endpoint.contains('?') { '&' } else { '?' };
        format!("{endpoint}{separator}{}", query.join("&"))
    }

    /// This delivery as a request to `endpoint`, for a router called in
    /// process (`tower::ServiceExt::oneshot`).
    ///
    /// # Errors
    ///
    /// [`axum::http::Error`] when `endpoint` is not a URI.
    pub fn request(&self, endpoint: &str) -> Result<Request<Body>, axum::http::Error> {
        let mut request = Request::post(self.url(endpoint));
        for (name, value) in &self.headers {
            request = request.header(name, value);
        }
        request.body(Body::from(self.body.clone()))
    }

    /// Post this delivery to `endpoint`, an absolute URL, in one attempt.
    ///
    /// # Errors
    ///
    /// The `reqwest` error when the route cannot be reached.
    pub async fn send(
        &self,
        client: &reqwest::Client,
        endpoint: &str,
    ) -> Result<reqwest::Response, reqwest::Error> {
        let mut request: reqwest::RequestBuilder =
            client.post(self.url(endpoint)).body(self.body.clone());
        for (name, value) in &self.headers {
            request = request.header(name, value);
        }
        request.send().await
    }
}

/// The `keys` of `source` it has, in the order of `keys`.
fn pick(source: &Map<String, Value>, keys: &[&str]) -> Map<String, Value> {
    keys.iter()
        .filter_map(|key| Some(((*key).to_owned(), source.get(*key)?.clone())))
        .collect()
}

/// An order cut down to what a delivery's `data` carries. A key the order
/// lacks is left out rather than invented.
fn summary(order: &Map<String, Value>) -> Map<String, Value> {
    let mut summary: Map<String, Value> = pick(
        order,
        &[
            "id",
            "type",
            "external_reference",
            "status",
            "status_detail",
            "total_amount",
            "total_paid_amount",
            "version",
        ],
    );
    let payments: Option<&Vec<Value>> = order
        .get("transactions")
        .and_then(|transactions| transactions.get("payments"))
        .and_then(Value::as_array);
    if let Some(payments) = payments {
        let payments: Vec<Value> = payments
            .iter()
            .filter_map(Value::as_object)
            .map(|payment| {
                let method: Map<String, Value> = payment
                    .get("payment_method")
                    .and_then(Value::as_object)
                    .map(|method| pick(method, &["id", "type"]))
                    .unwrap_or_default();
                let mut payment: Map<String, Value> =
                    pick(payment, &["id", "amount", "status", "status_detail"]);
                payment.insert("payment_method".to_owned(), Value::Object(method));
                Value::Object(payment)
            })
            .collect();
        summary.insert("transactions".to_owned(), json!({"payments": payments}));
    }
    summary
}

/// Build the notification Mercado Pago sends about `order`, signed with
/// `secret`. The shape is the one of a real production delivery.
///
/// # Errors
///
/// The message, when the order has no `id` or the secret is blank: the
/// verifier refuses every delivery signed with one, and the `401` would look
/// like a signing bug.
pub fn build_mercado_pago_delivery(
    order: &Map<String, Value>,
    secret: &str,
    options: MercadoPagoDeliveryOptions,
) -> Result<MercadoPagoDelivery, String> {
    let topic: &str = MercadoPagoEventEnum::Order.value();
    let data_id: &str = order
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or("A delivery needs an order with a non-empty string 'id'.")?;
    let request_id: String = options
        .request_id
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let timestamp: String = options.ts.map_or_else(
        || format!("{:.0}", unix_time().floor()),
        |ts| ts.to_string(),
    );
    let ids: SignedIds<'_> = SignedIds {
        data_id,
        request_id: &request_id,
    };
    let digest: String = sign_manifest(secret, ids, &timestamp).map_err(|_| {
        "An empty secret signs nothing the SDK's verifier accepts; pass the secret the receiving \
         service is configured with."
            .to_owned()
    })?;
    let mut query: IndexMap<String, String> = IndexMap::new();
    if let Some(reference) = order
        .get("external_reference")
        .and_then(Value::as_str)
        .filter(|reference| !reference.is_empty())
    {
        query.insert("data.external_reference".to_owned(), reference.to_owned());
    }
    query.insert(MERCADO_PAGO_DATA_ID_QUERY.to_owned(), data_id.to_owned());
    query.insert("type".to_owned(), topic.to_owned());
    let action: String = options
        .action
        .filter(|action| !action.is_empty())
        .unwrap_or_else(|| order_action(order));
    let payload: Map<String, Value> = Map::from_iter([
        ("action".to_owned(), Value::from(action)),
        ("api_version".to_owned(), Value::from("v1")),
        (
            "application_id".to_owned(),
            Value::from(options.application_id),
        ),
        ("data".to_owned(), Value::Object(summary(order))),
        ("live_mode".to_owned(), Value::from(options.live_mode)),
        ("type".to_owned(), Value::from(topic)),
        ("user_id".to_owned(), Value::from(options.user_id)),
    ]);
    let headers: IndexMap<String, String> = IndexMap::from([
        (
            MERCADO_PAGO_SIGNATURE_HEADER.to_owned(),
            format!("ts={timestamp},v1={digest}"),
        ),
        (
            MERCADO_PAGO_REQUEST_ID_HEADER.to_owned(),
            request_id.clone(),
        ),
        ("content-type".to_owned(), "application/json".to_owned()),
    ]);
    Ok(MercadoPagoDelivery {
        query,
        headers,
        body: Bytes::from(dumps_ascii(&Value::Object(payload.clone()), false)),
        payload,
        data_id: data_id.to_owned(),
        request_id,
        timestamp,
    })
}
