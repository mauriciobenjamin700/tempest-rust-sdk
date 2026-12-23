//! The simulated Orders API over HTTP: the port of
//! `testing/fakes/mercado_pago/server.py`.

use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, RawQuery, State};
use axum::http::header::CONTENT_TYPE;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use sea_orm::DbErr;
use serde_json::{Map, Value, json};
use tokio::sync::Mutex;

use super::{
    FAKE_CONTROL_PREFIX, FakeMercadoPagoOrdersApi, FakeOrdersError, MercadoPagoDelivery,
    MercadoPagoTransition, SqliteOrdersStateStore,
};
use crate::api::extract::reject;
use crate::python::dumps_compact;
use crate::schemas::Loc;
use crate::schemas::input::{FromInput, InputErrors, gt, query_pairs};

/// What the routes share.
#[derive(Clone)]
struct Served {
    api: FakeMercadoPagoOrdersApi,
    store: Option<Arc<Mutex<SqliteOrdersStateStore>>>,
}

impl Served {
    /// Save the state. The snapshot is taken under the store's lock, so an
    /// older one never replaces a newer one.
    async fn save(&self) -> Result<(), DbErr> {
        match &self.store {
            None => Ok(()),
            Some(store) => {
                let store = store.lock().await;
                store.save(&self.api.snapshot()).await
            }
        }
    }
}

fn answer(status: u16, body: &Value) -> Response {
    (
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        [(CONTENT_TYPE, "application/json")],
        dumps_compact(body, false),
    )
        .into_response()
}

fn failed() -> Response {
    (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
}

fn unsaved(error: &DbErr) -> Response {
    tracing::error!(%error, "the simulated orders could not be saved");
    failed()
}

fn refused(error: &FakeOrdersError) -> Response {
    let status: u16 = match error {
        FakeOrdersError::NotFound(_) => 404,
        FakeOrdersError::Refused(_) => 409,
    };
    answer(status, &json!({"error": error.to_string()}))
}

/// The `amount_cents` of a query string, the last one when repeated.
pub(crate) fn amount_cents_query(
    query: Option<&str>,
    positive: bool,
    errors: &mut InputErrors,
) -> Option<i64> {
    let (_, sent) = query_pairs(query?)
        .into_iter()
        .rfind(|(name, _)| name == "amount_cents")?;
    let sent: Value = sent.into();
    let loc: [Loc; 2] = [Loc::from("query"), Loc::from("amount_cents")];
    let cents: i64 = i64::from_input(&sent, &loc, errors)?;
    if positive {
        gt(cents, 0, "0", &loc, &sent, errors);
    }
    Some(cents)
}

async fn list_orders(State(served): State<Served>) -> Response {
    answer(200, &json!({"orders": served.api.order_ids()}))
}

async fn find_order(State(served): State<Served>, Path(reference): Path<String>) -> Response {
    let order: Option<Map<String, Value>> = served
        .api
        .find_order_id(&reference)
        .and_then(|id| served.api.order(&id));
    order.map_or_else(
        || refused(&FakeOrdersError::NotFound(reference)),
        |order| answer(200, &Value::Object(order)),
    )
}

async fn control(
    State(served): State<Served>,
    Path((reference, transition)): Path<(String, String)>,
    RawQuery(query): RawQuery,
) -> Response {
    let mut errors: InputErrors = InputErrors::default();
    let amount_cents: Option<i64> = amount_cents_query(query.as_deref(), false, &mut errors);
    let amount_cents: Option<i64> = match errors.finish(Some(amount_cents)) {
        Ok(amount_cents) => amount_cents,
        Err(error) => return reject(error),
    };
    if served.api.find_order_id(&reference).is_none() {
        return refused(&FakeOrdersError::NotFound(reference));
    }
    let moved: Result<(Map<String, Value>, MercadoPagoDelivery), FakeOrdersError> =
        MercadoPagoTransition::parse(&transition)
            .and_then(|transition| served.api.move_order(&reference, transition, amount_cents));
    let (order, delivery) = match moved {
        Ok(moved) => moved,
        Err(error) => return refused(&error),
    };
    if let Err(error) = served.save().await {
        return unsaved(&error);
    }
    answer(200, &json!({"order": order, "action": delivery.action()}))
}

async fn orders_api(
    State(served): State<Served>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    content: Bytes,
) -> Response {
    if method != Method::GET && method != Method::POST {
        return answer(405, &json!({"detail": "Method Not Allowed"}));
    }
    let key: &str = headers
        .get("x-idempotency-key")
        .and_then(|key| key.to_str().ok())
        .unwrap_or_default();
    let answered: Option<(u16, Value)> =
        served
            .api
            .answer(method.as_str(), uri.path(), key, &content);
    if method == Method::POST
        && let Err(error) = served.save().await
    {
        return unsaved(&error);
    }
    answered.map_or_else(failed, |(status, body)| answer(status, &body))
}

/// Serve a simulator over HTTP, for a service running on its own: what
/// `tempest mercado-pago fake-api` runs.
///
/// Every `/v1/orders` route answers as the in-process client does, and
/// [`FAKE_CONTROL_PREFIX`] adds:
///
/// - `GET /_fake/orders`: every order id.
/// - `GET /_fake/orders/{reference}`: one order, by id or by
///   `external_reference`.
/// - `POST /_fake/orders/{reference}/{transition}`: apply a transition
///   (`?amount_cents=` for a partial refund) and answer
///   `{"order": ..., "action": ...}`. The delivery is not sent: the server
///   does not know the service's secret.
///
/// With `state_file`, the state is loaded into `api` here and saved after
/// every `POST`; a save that fails is a `500`.
///
/// **Nothing here authenticates.** Bind it to `127.0.0.1` or to a private
/// network.
///
/// # Errors
///
/// [`DbErr`] when `state_file` exists and cannot be read.
pub async fn make_fake_orders_app(
    api: FakeMercadoPagoOrdersApi,
    state_file: Option<PathBuf>,
) -> Result<Router, DbErr> {
    let store: Option<SqliteOrdersStateStore> = state_file.map(SqliteOrdersStateStore::new);
    if let Some(store) = &store
        && let Some(saved) = store.load().await?
    {
        api.restore(saved);
    }
    let served: Served = Served {
        api,
        store: store.map(|store| Arc::new(Mutex::new(store))),
    };
    Ok(Router::new()
        .route(&format!("{FAKE_CONTROL_PREFIX}/orders"), get(list_orders))
        .route(
            &format!("{FAKE_CONTROL_PREFIX}/orders/{{reference}}"),
            get(find_order),
        )
        .route(
            &format!("{FAKE_CONTROL_PREFIX}/orders/{{reference}}/{{transition}}"),
            post(control),
        )
        .fallback(orders_api)
        .method_not_allowed_fallback(orders_api)
        .with_state(served))
}
