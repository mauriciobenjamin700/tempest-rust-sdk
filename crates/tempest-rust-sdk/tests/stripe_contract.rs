//! Contract tests: the Stripe integration matches Python v1.0.0.
//!
//! `tests/fixtures/stripe.json` is recorded by
//! `scripts/python_stripe_fixtures.py`. Every client call runs over a local
//! server, and the requests are compared with the ones Python sends.

#![cfg(all(feature = "http", feature = "api"))]

use std::num::NonZeroU32;
use std::sync::{Arc, Mutex, PoisonError};

use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::http::Method;
use axum::response::Response;
use axum::routing::post;
use axum::{Extension, Json, Router};
use serde::Serialize;
use serde_json::{Map, Value, json};
use tempest_rust_sdk::decimal::Decimal;
use tempest_rust_sdk::http_client::form_encode;
use tempest_rust_sdk::integrations::payment::stripe::{
    DEFAULT_TOLERANCE_SECONDS, STRIPE_API_VERSION, STRIPE_BASE_URL, STRIPE_IDEMPOTENCY_HEADER,
    STRIPE_SIGNATURE_HEADER, STRIPE_VERSION_HEADER, StripeClient, StripeClientError,
    StripeCustomer, StripeError, StripeEvent, StripeExpandable, StripeHttpClientOptions,
    StripeModel, StripeMoneyError, StripeObject, StripePaginateOptions, StripePaymentIntent,
    StripeProduct, StripeRequestOptions, StripeResource, StripeWebhookEvent,
    StripeWebhookVerification, StripeWebhookVerificationOptions, THREE_DECIMAL_CURRENCIES,
    VerifySignatureOptions, ZERO_DECIMAL_CURRENCIES, currency_exponent, format_amount,
    from_minor_units, parse_event, parse_signature_header, sign_payload, stripe_http_client,
    to_minor_units, verify_signature,
};
use tempest_rust_sdk::retry::RetryPolicy;
use tower::ServiceExt;

const FIXTURES: &str = include_str!("fixtures/stripe.json");
const KEY: &str = "sk_test_fixture";
const SECRET: &str = "whsec_fixture";
const NOW: i64 = 1_737_052_800;
const SENT_HEADERS: [&str; 6] = [
    "authorization",
    "stripe-version",
    "accept",
    "idempotency-key",
    "content-type",
    "stripe-account",
];

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

fn text(value: &Value) -> &str {
    value.as_str().expect("string")
}

fn list(value: &Value) -> &Vec<Value> {
    value.as_array().expect("array")
}

fn whole(value: &Value) -> i64 {
    value.as_i64().expect("integer")
}

/// A local server that answers scripted replies and keeps what it received.
struct Server {
    url: String,
    sent: Arc<Mutex<Vec<Value>>>,
}

impl Server {
    async fn start(replies: Vec<Value>) -> Self {
        let sent: Arc<Mutex<Vec<Value>>> = Arc::default();
        let kept: Arc<Mutex<Vec<Value>>> = Arc::clone(&sent);
        let replies: Arc<Vec<Value>> = Arc::new(replies);
        let app: Router = Router::new().fallback(move |request: Request| {
            let (kept, replies) = (Arc::clone(&kept), Arc::clone(&replies));
            async move {
                let (parts, body) = request.into_parts();
                let body = to_bytes(body, usize::MAX).await.expect("body");
                let headers: Map<String, Value> = SENT_HEADERS
                    .iter()
                    .map(|name| {
                        let value = parts.headers.get(*name).map(|value| value.to_str());
                        (
                            (*name).to_owned(),
                            json!(value.transpose().expect("ASCII header")),
                        )
                    })
                    .collect();
                let mut kept = kept.lock().unwrap_or_else(PoisonError::into_inner);
                let reply: &Value = &replies[kept.len()];
                kept.push(json!([
                    parts.method.as_str(),
                    parts.uri.path_and_query().expect("path").as_str(),
                    headers,
                    String::from_utf8_lossy(&body),
                ]));
                let mut response = Response::builder()
                    .status(u16::try_from(whole(&reply["status"])).expect("status"));
                for (name, value) in reply["headers"].as_object().expect("headers") {
                    response = response.header(name, text(value));
                }
                let content: String = reply["body"]
                    .as_str()
                    .map_or_else(|| reply["body"].to_string(), str::to_owned);
                response.body(Body::from(content)).expect("response")
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let address = listener.local_addr().expect("address");
        tokio::spawn(async move { axum::serve(listener, app).await });
        Self {
            url: format!("http://{address}"),
            sent,
        }
    }

    fn sent(&self) -> Vec<Value> {
        self.sent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn client(&self, max_attempts: u32) -> StripeClient {
        let http = stripe_http_client(
            KEY,
            StripeHttpClientOptions {
                base_url: self.url.clone(),
                retry_policy: Some(RetryPolicy {
                    max_attempts: NonZeroU32::new(max_attempts).expect("positive"),
                    backoff_initial_seconds: 0.0,
                    ..RetryPolicy::default()
                }),
                extra_headers: vec![("Stripe-Account".to_owned(), "acct_1".to_owned())],
                ..StripeHttpClientOptions::default()
            },
        )
        .expect("client");
        StripeClient::new(http)
    }
}

fn reply(status: u16, body: &Value) -> Value {
    json!({"status": status, "body": body, "headers": {}})
}

fn api_error(error: &StripeError) -> Value {
    json!({
        "error": "StripeError",
        "message": error.message,
        "status_code": error.status_code,
        "error_type": error.error_type,
        "code": error.code,
        "param": error.param,
        "decline_code": error.decline_code,
        "request_id": error.request_id,
        "payload": error.payload,
    })
}

fn failure(error: &StripeClientError) -> Value {
    match error {
        StripeClientError::Invalid(message) => json!({"error": "ValueError", "message": message}),
        StripeClientError::Api(error) => api_error(error),
        StripeClientError::ObjectMismatch(mismatch) => json!({
            "error": "StripeObjectMismatchError",
            "message": mismatch.to_string(),
            "status_code": mismatch.status_code,
            "error_type": "",
            "code": "",
            "param": "",
            "decline_code": "",
            "request_id": mismatch.request_id,
            "payload": mismatch.payload,
            "expected_object": mismatch.expected_object,
            "received_object": mismatch.received_object,
        }),
        other => panic!("unexpected {other:?}"),
    }
}

fn outcome<T: Serialize>(result: Result<T, StripeClientError>) -> Value {
    match result {
        Ok(answer) => json!({"ok": answer}),
        Err(error) => failure(&error),
    }
}

async fn on_resource<T: StripeModel + Serialize>(
    resource: &StripeResource<T>,
    verb: &str,
    arguments: &Value,
) -> Value {
    let id: &str = arguments["id"].as_str().unwrap_or_default();
    let params: Option<&Value> = arguments.get("params");
    let key: Option<&str> = arguments.get("idempotency_key").and_then(Value::as_str);
    match verb {
        "create" => outcome(resource.create(params.expect("params"), key).await),
        "retrieve" => outcome(resource.retrieve(id, params).await),
        "update" => outcome(resource.update(id, params.expect("params"), key).await),
        "delete" => outcome(resource.delete(id).await),
        "list" => outcome(resource.list(params).await),
        "auto_paginate" => {
            let options: StripePaginateOptions =
                arguments
                    .get("page_size")
                    .map_or_else(StripePaginateOptions::default, |size| {
                        StripePaginateOptions {
                            page_size: u32::try_from(whole(size)).expect("size"),
                        }
                    });
            let mut pager = resource.auto_paginate(params, options);
            let mut seen: Vec<String> = Vec::new();
            while let Some(item) = pager.next().await {
                match item {
                    Ok(item) => seen.push(item.id().to_owned()),
                    Err(error) => {
                        assert!(pager.next().await.is_none(), "an error ends the walk");
                        let mut failed: Value = failure(&error);
                        failed["seen"] = json!(seen);
                        return failed;
                    }
                }
            }
            json!({"ok": seen})
        }
        other => panic!("unknown verb {other}"),
    }
}

async fn run(client: &StripeClient, case: &Value) -> Value {
    let verb: &str = text(&case["verb"]);
    let arguments: &Value = &case["arguments"];
    match text(&case["resource"]) {
        "customers" => on_resource(&client.customers, verb, arguments).await,
        "payment_intents" => on_resource(&client.payment_intents, verb, arguments).await,
        "refunds" => on_resource(&client.refunds, verb, arguments).await,
        "products" => on_resource(&client.products, verb, arguments).await,
        "prices" => on_resource(&client.prices, verb, arguments).await,
        "subscriptions" => on_resource(&client.subscriptions, verb, arguments).await,
        "invoices" => on_resource(&client.invoices, verb, arguments).await,
        "checkout_sessions" => on_resource(&client.checkout_sessions, verb, arguments).await,
        "events" => on_resource(&client.events, verb, arguments).await,
        "" => {
            let method: Method = text(&arguments["method"]).parse().expect("method");
            let options: StripeRequestOptions = StripeRequestOptions {
                params: arguments.get("params").cloned(),
                data: arguments.get("data").cloned(),
                idempotency_key: arguments
                    .get("idempotency_key")
                    .map(|key| text(key).to_owned()),
                expected_object: None,
            };
            outcome(
                client
                    .request(method, text(&arguments["path"]), options)
                    .await,
            )
        }
        other => panic!("unknown resource {other}"),
    }
}

/// Compare the requests, a generated idempotency key by its shape.
fn assert_sent(mut ours: Vec<Value>, recorded: &Value, case: &str) {
    for (request, expected) in ours.iter_mut().zip(list(recorded)) {
        if expected[2]["idempotency-key"] == "<generated>" {
            let key = uuid::Uuid::parse_str(text(&request[2]["idempotency-key"])).expect("UUID");
            assert_eq!(key.get_version_num(), 4);
            request[2]["idempotency-key"] = json!("<generated>");
        }
    }
    assert_eq!(json!(ours), *recorded, "{case}");
}

#[test]
fn constants_match_python() {
    assert_eq!(
        json!({
            "base_url": STRIPE_BASE_URL,
            "api_version": STRIPE_API_VERSION,
            "version_header": STRIPE_VERSION_HEADER,
            "idempotency_header": STRIPE_IDEMPOTENCY_HEADER,
            "signature_header": STRIPE_SIGNATURE_HEADER,
            "tolerance_seconds": DEFAULT_TOLERANCE_SECONDS,
        }),
        fixtures()["constants"]
    );
    assert_eq!(json!(StripeEvent::MEMBERS), fixtures()["events"]);
    let options: StripeHttpClientOptions = StripeHttpClientOptions::default();
    assert_eq!(options.base_url, STRIPE_BASE_URL);
    assert_eq!(options.api_version, STRIPE_API_VERSION);
    assert!((options.timeout - 30.0).abs() < f64::EPSILON);
}

#[test]
fn money_matches_python_but_for_the_ugandan_shilling() {
    let fixture: Value = fixtures();
    let money: &Value = &fixture["money"];
    let zero: Vec<&str> = list(&money["zero"])
        .iter()
        .map(text)
        .filter(|code| *code != "ugx")
        .collect();
    assert_eq!(ZERO_DECIMAL_CURRENCIES.to_vec(), zero);
    assert_eq!(json!(THREE_DECIMAL_CURRENCIES), money["three"]);
    for case in list(&money["exponents"]) {
        assert_eq!(json!(currency_exponent(text(&case[0]))), case[1], "{case}");
    }
    for case in list(&money["to_minor"]) {
        let currency: &str = text(&case[1]);
        let converted: Result<i64, StripeMoneyError> = match &case[0] {
            Value::String(amount) => to_minor_units(amount.as_str(), currency),
            amount => to_minor_units(whole(amount), currency),
        };
        match converted {
            Ok(units) => assert_eq!(json!(units), case[2], "{case}"),
            Err(_) => assert!(case[2].get("error").is_some(), "{case}"),
        }
    }
    for case in list(&money["from_minor"]) {
        let (amount, currency) = (whole(&case[0]), text(&case[1]));
        assert_eq!(from_minor_units(amount, currency).to_string(), case[2]);
        assert_eq!(format_amount(amount, currency), case[3]);
    }
    assert_eq!(fixture["bugs"]["ugx"], 5);
    assert_eq!(to_minor_units(5, "ugx"), Ok(500));
    let exact: Decimal = "19.90".parse().expect("decimal");
    assert_eq!(to_minor_units(exact, "brl"), Ok(1990));
    assert_eq!(
        to_minor_units("92233720368547758.08", "brl"),
        Err(StripeMoneyError::OutOfRange)
    );
}

#[test]
fn forms_match_python() {
    for case in list(&fixtures()["forms"]) {
        assert_eq!(json!(form_encode(&case[0])), case[1], "{case}");
    }
}

#[test]
fn signatures_match_python() {
    let fixture: Value = fixtures();
    let body: &[u8] = text(&fixture["body"]).as_bytes();
    for case in list(&fixture["signature_headers"]) {
        assert_eq!(
            json!(parse_signature_header(text(&case[0]))),
            case[1],
            "{case}"
        );
    }
    assert_eq!(
        sign_payload(body, SECRET, NOW).expect("secret"),
        fixture["signed"]
    );
    assert!(sign_payload(body, " ", NOW).is_err());
    for case in list(&fixture["verified"]) {
        let options: VerifySignatureOptions = VerifySignatureOptions {
            tolerance_seconds: case[2].as_u64().expect("tolerance"),
            now: case[3].as_f64(),
        };
        let verdict: bool = verify_signature(body, text(&case[0]), text(&case[1]), options);
        assert_eq!(json!(verdict), case[4], "{case}");
    }
}

#[test]
fn a_delivery_outside_the_real_clock_is_refused() {
    let body: &[u8] = b"{}";
    let header: String = sign_payload(body, SECRET, NOW).expect("secret");
    let options: VerifySignatureOptions = VerifySignatureOptions::default();
    assert!(!verify_signature(body, &header, SECRET, options));
}

#[test]
fn decoded_deliveries_match_python() {
    let fixture: Value = fixtures();
    for expected in list(&fixture["parsed"]) {
        let event: StripeWebhookEvent = parse_event(text(&expected["body"]).as_bytes());
        assert_eq!(
            json!({
                "event_type": event.event_type,
                "event": event.event,
                "event_id": event.event_id,
                "payload": event.payload,
                "data_object": event.data_object,
                "body": String::from_utf8_lossy(&event.body),
            }),
            *expected
        );
    }
    assert_eq!(fixture["bugs"]["null_event"], json!(["None", "None"]));
    let event: StripeWebhookEvent = parse_event(br#"{"id":null,"type":null}"#);
    assert_eq!((event.event_id, event.event_type), Default::default());
}

fn webhook_app() -> Router {
    let verification: StripeWebhookVerification = StripeWebhookVerification::new(
        SECRET,
        StripeWebhookVerificationOptions {
            clock: Arc::new(|| 1_737_052_800.0),
            ..StripeWebhookVerificationOptions::default()
        },
    )
    .expect("secret");
    assert!(!format!("{verification:?}").contains(SECRET));
    Router::new()
        .route(
            "/webhooks/stripe",
            post(|event: StripeWebhookEvent| async move {
                Json(json!({"id": event.event_id, "type": event.event_type}))
            }),
        )
        .layer(Extension(verification))
}

#[tokio::test]
async fn deliveries_match_python() {
    for case in list(&fixtures()["deliveries"]) {
        let mut request = Request::post("/webhooks/stripe");
        if let Some(header) = case[1].as_str() {
            request = request.header(STRIPE_SIGNATURE_HEADER, header);
        }
        let request: Request = request
            .body(Body::from(text(&case[0]).to_owned()))
            .expect("request");
        let response: Response = webhook_app().oneshot(request).await.expect("response");
        assert_eq!(json!(response.status().as_u16()), case[2], "{case}");
        let body = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        let answer: Value = serde_json::from_slice(&body).expect("JSON");
        assert_eq!(answer, case[3], "{case}");
    }
}

#[test]
fn a_blank_secret_fails_at_boot_as_in_python() {
    let messages: Vec<String> = ["", " \t"]
        .iter()
        .map(|secret| {
            StripeWebhookVerification::new(secret, StripeWebhookVerificationOptions::default())
                .expect_err("blank")
                .to_string()
        })
        .collect();
    assert_eq!(json!(messages), fixtures()["boot"]);
}

#[tokio::test]
async fn calls_match_python() {
    for case in list(&fixtures()["calls"]) {
        let server: Server = Server::start(list(&case["replies"]).clone()).await;
        let label: String = format!(
            "{} {} {}",
            case["resource"], case["verb"], case["arguments"]
        );
        let answer: Value = run(&server.client(1), case).await;
        assert_eq!(answer, case["outcome"], "{label}");
        assert_sent(server.sent(), &case["sent"], &label);
    }
}

#[tokio::test]
async fn what_python_refuses_to_read_is_read_here() {
    let fixture: Value = fixtures();
    let cases: &Vec<Value> = list(&fixture["bugs"]["calls"]);
    let mut answers: Vec<Value> = Vec::new();
    for case in cases {
        let server: Server = Server::start(list(&case["replies"]).clone()).await;
        answers.push(run(&server.client(1), case).await);
        assert_sent(server.sent(), &case["sent"], "same request");
    }
    for case in &cases[..3] {
        assert_eq!(case["outcome"]["error"], "ValidationError");
    }
    assert_eq!(answers[0]["ok"]["customer"]["id"], "cus_1");
    assert_eq!(answers[1]["ok"]["status"], "");
    assert_eq!(answers[2]["ok"]["status"], "");
    assert_eq!(answers[2]["ok"]["metadata"], json!({}));
    assert_eq!(cases[3]["outcome"]["code"], "None");
    assert_eq!(answers[3]["code"], "");
    assert_eq!(answers[3]["param"], "");
}

#[tokio::test]
async fn a_retried_write_keeps_its_idempotency_key() {
    let customer: Value = json!({"id": "cus_1", "object": "customer"});
    let server: Server = Server::start(vec![reply(503, &json!({})), reply(200, &customer)]).await;
    let created: StripeCustomer = server
        .client(2)
        .customers
        .create(&json!({"name": "Ana"}), None)
        .await
        .expect("created on the second attempt");
    assert_eq!(created.id, "cus_1");
    let sent: Vec<Value> = server.sent();
    assert_eq!(sent.len(), 2);
    assert!(sent[0][2]["idempotency-key"].is_string());
    assert_eq!(sent[0], sent[1]);
}

#[tokio::test]
async fn an_extra_header_replaces_the_default_of_the_same_name() {
    let server: Server = Server::start(vec![reply(200, &json!({}))]).await;
    let options: StripeHttpClientOptions = StripeHttpClientOptions {
        base_url: server.url.clone(),
        extra_headers: vec![("stripe-version".to_owned(), "2020-01-01".to_owned())],
        ..StripeHttpClientOptions::default()
    };
    let client: StripeClient = StripeClient::new(stripe_http_client(KEY, options).expect("client"));
    client
        .request(Method::GET, "/v1/balance", StripeRequestOptions::default())
        .await
        .expect("answered");
    assert_eq!(server.sent()[0][2]["stripe-version"], "2020-01-01");
}

#[tokio::test]
async fn parameters_that_are_not_an_object_are_not_sent() {
    let server: Server = Server::start(Vec::new()).await;
    let refused: StripeClientError = server
        .client(1)
        .customers
        .create(&json!(["name"]), None)
        .await
        .expect_err("a list is not a body");
    assert!(matches!(refused, StripeClientError::Invalid(_)));
    assert!(server.sent().is_empty());
}

#[tokio::test]
async fn a_resource_of_another_kind_is_one_line() {
    let dispute: Value = json!({"id": "dp_1", "object": "dispute", "reason": "fraudulent"});
    let server: Server = Server::start(vec![reply(200, &dispute)]).await;
    let disputes: StripeResource<StripeObject> =
        StripeResource::new(&server.client(1), "disputes", Some("dispute"));
    let found: StripeObject = disputes.retrieve("dp_1", None).await.expect("found");
    assert_eq!(found.extra["reason"], "fraudulent");
}

#[test]
fn an_expanded_object_keeps_its_id_and_its_type() {
    let intent: StripePaymentIntent = serde_json::from_value(json!({
        "id": "pi_1",
        "customer": {"id": "cus_1", "object": "customer", "email": "ana@example.com"},
        "payment_method": " pm_1 ",
    }))
    .expect("intent");
    let customer: &StripeExpandable = intent.customer.as_ref().expect("customer");
    assert_eq!(customer.id(), "cus_1");
    let expanded: StripeCustomer = customer.expanded().expect("object").expect("customer");
    assert_eq!(expanded.email.as_deref(), Some("ana@example.com"));
    let method: &StripeExpandable = intent.payment_method.as_ref().expect("method");
    assert_eq!(method.id(), "pm_1");
    assert!(method.expanded::<StripeObject>().is_none());
}

#[test]
fn defaults_are_the_ones_an_empty_object_has() {
    let empty: StripeProduct = serde_json::from_value(json!({})).expect("empty");
    assert_eq!(empty, StripeProduct::default());
    assert!(empty.active);
    let wrong: Result<StripePaymentIntent, _> = serde_json::from_value(json!({"amount": null}));
    assert!(wrong.is_err(), "a null amount is not zero");
}

#[test]
fn debug_shows_no_secret() {
    let hidden: &str = "pi_1_secret_fixture";
    let object: Value = json!({
        "id": "pi_1",
        "client_secret": hidden,
        "latest_charge": {"id": "ch_1", "client_secret": hidden},
        "next_action": {"client_secret": hidden},
    });
    let intent: StripePaymentIntent = serde_json::from_value(object.clone()).expect("intent");
    let shown: String = format!("{intent:?}");
    assert!(!shown.contains(hidden), "{shown}");
    assert!(shown.contains("next_action") && shown.contains("ch_1"));
    assert_eq!(json!(intent)["client_secret"], hidden);

    let delivery: StripeWebhookEvent = parse_event(
        json!({"id": "evt_1", "data": {"object": object}})
            .to_string()
            .as_bytes(),
    );
    assert!(!format!("{delivery:?}").contains(hidden));

    let options: StripeHttpClientOptions = StripeHttpClientOptions {
        extra_headers: vec![("Authorization".to_owned(), KEY.to_owned())],
        ..StripeHttpClientOptions::default()
    };
    assert!(!format!("{options:?}").contains(KEY));
    let client: StripeClient = StripeClient::new(stripe_http_client(KEY, options).expect("client"));
    assert!(!format!("{client:?}").contains(KEY));
    let invalid = stripe_http_client("sk_test_\n", StripeHttpClientOptions::default())
        .expect_err("not a header value");
    assert!(!format!("{invalid} {invalid:?}").contains("sk_test_"));
}

#[tokio::test]
async fn an_error_hides_the_payload_it_keeps() {
    let hidden: &str = "pi_1_secret_fixture";
    let body: Value = json!({
        "object": "payment_intent",
        "error": {"message": "declined", "payment_intent": {"client_secret": hidden}},
    });
    let server: Server = Server::start(vec![reply(402, &body), reply(200, &body)]).await;
    let client: StripeClient = server.client(1);
    for _ in 0..2 {
        let error: StripeClientError = client
            .customers
            .retrieve("cus_1", None)
            .await
            .expect_err("refused");
        assert!(!format!("{error} {error:?}").contains(hidden));
    }
}
