//! `RevenueCat` answered from memory: the port of
//! `testing/fakes/subscriptions.py`.

use std::collections::HashMap;

use axum::body::Bytes;
use chrono::{DateTime, Utc};
use reqwest::Method;
use serde_json::{Map, Value, json};

use super::control::{Shared, Steering, steerable};
use super::http::{FakeHttpFailure, FakeRequest, Outcome, fake_http_client};
use crate::integrations::subscriptions::revenuecat::{
    REVENUECAT_API_BASE_URL, RevenueCatClient, RevenueCatSubscriber,
};
use crate::python::repr_str;
use crate::schemas::link_headers::unquote;
use crate::schemas::utc_datetime;

#[derive(Default)]
struct State {
    steering: Steering<FakeHttpFailure>,
    subscribers: HashMap<String, RevenueCatSubscriber>,
    requested: Vec<String>,
}

/// The customers of a `RevenueCat` project, behind a real
/// [`RevenueCatClient`].
///
/// ```
/// use serde_json::json;
/// use tempest_rust_sdk::testing::fakes::FakeRevenueCatClient;
///
/// # tokio::runtime::Runtime::new().unwrap().block_on(async {
/// let fake = FakeRevenueCatClient::default();
/// fake.set_subscriber("user-1", serde_json::from_value(json!({
///     "entitlements": {"pro": {"product_identifier": "pro_monthly"}},
/// }))?);
/// let customer = fake.client().get_subscriber("user-1").await?;
/// assert!(customer.subscriber.entitlements.contains_key("pro"));
/// assert_eq!(fake.requested(), ["user-1"]);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// # }).unwrap();
/// ```
#[derive(Debug, Clone)]
pub struct FakeRevenueCatClient {
    state: Shared<State>,
    client: RevenueCatClient,
}

steerable!(FakeRevenueCatClient, FakeHttpFailure);

impl Default for FakeRevenueCatClient {
    fn default() -> Self {
        let state: Shared<State> = Shared::default();
        let served: Shared<State> = state.clone();
        let client: RevenueCatClient =
            RevenueCatClient::new(fake_http_client(REVENUECAT_API_BASE_URL, move |request| {
                served.lock().answer(request)
            }));
        Self { state, client }
    }
}

impl FakeRevenueCatClient {
    /// The client to give to the application.
    #[must_use]
    pub fn client(&self) -> RevenueCatClient {
        self.client.clone()
    }

    /// Answer `subscriber` for `app_user_id`. A customer that was not set
    /// is a `404`.
    pub fn set_subscriber(&self, app_user_id: impl Into<String>, subscriber: RevenueCatSubscriber) {
        self.state
            .lock()
            .subscribers
            .insert(app_user_id.into(), subscriber);
    }

    /// The ids looked up, in order, the unknown ones included.
    #[must_use]
    pub fn requested(&self) -> Vec<String> {
        self.state.lock().requested.clone()
    }
}

/// `subscriber` as `RevenueCat` sends it, with the attributes that the
/// schema leaves out of its own serialization.
fn wire(subscriber: &RevenueCatSubscriber) -> Value {
    let mut wire: Value = json!(subscriber);
    if let Value::Object(fields) = &mut wire {
        fields.insert(
            "subscriber_attributes".to_owned(),
            Value::Object(subscriber.subscriber_attributes.clone()),
        );
    }
    wire
}

impl State {
    fn answer(&mut self, request: &FakeRequest) -> Outcome {
        let app_user_id: Option<&str> = request.path.strip_prefix("/v1/subscribers/");
        let (&Method::GET, Some(app_user_id)) = (&request.method, app_user_id) else {
            return request.unplayed("FakeRevenueCatClient");
        };
        let app_user_id: String = unquote(app_user_id);
        if let Err(failure) = self.steering.record("get_subscriber") {
            return failure.outcome();
        }
        self.requested.push(app_user_id.clone());
        let Some(subscriber) = self.subscribers.get(&app_user_id) else {
            return Outcome::json(
                404,
                &json!({
                    "message": format!(
                        "FakeRevenueCatClient has no subscriber {}; seed it with set_subscriber()",
                        repr_str(&app_user_id)
                    ),
                }),
            );
        };
        let now: DateTime<Utc> = Utc::now();
        let body: Map<String, Value> = Map::from_iter([
            (
                "request_date".to_owned(),
                utc_datetime::serialize(&now, serde_json::value::Serializer).unwrap_or_default(),
            ),
            ("request_date_ms".to_owned(), json!(now.timestamp_millis())),
            ("subscriber".to_owned(), wire(subscriber)),
        ]);
        Outcome::bytes(200, Bytes::from(Value::Object(body).to_string()))
    }
}
