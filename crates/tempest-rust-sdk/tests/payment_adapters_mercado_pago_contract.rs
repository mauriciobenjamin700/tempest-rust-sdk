//! Contract of the Mercado Pago adapters with the Python SDK, recorded by
//! `scripts/python_payment_adapters_mercado_pago_fixtures.py`: the same call
//! sends the same requests, under the same key, and gives the same answer.
#![cfg(feature = "mercado-pago")]

#[path = "http/fake_http.rs"]
mod fake_http;

use std::collections::BTreeMap;
use std::num::NonZeroU32;
use std::time::Duration;

use chrono::{DateTime, FixedOffset, TimeDelta};
use fake_http::FakeHttp;
use serde_json::{Map, Value, json};
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::http_client::{HttpClient, HttpClientOptions};
use tempest_rust_sdk::integrations::payment::adapters::mercado_pago::reference_idempotency_key;
use tempest_rust_sdk::integrations::payment::adapters::{
    MercadoPagoAdapter, MercadoPagoCardProvider, MercadoPagoOrderDelivery, MercadoPagoPixProvider,
    MercadoPagoProviderOptions,
};
use tempest_rust_sdk::integrations::payment::mercado_pago::MercadoPagoWebhookEvent;
use tempest_rust_sdk::integrations::payment::{
    CardChargeRequest, CardProvider, PaymentClientError, PaymentError, PaymentStatusEnum,
    PixChargeRequest, PixProvider, PixRefundProvider, PixWebhookProvider,
};
use tempest_rust_sdk::retry::RetryPolicy;

const CREDENTIAL: &str = "Bearer TEST-s3cret-fixture-token";

fn fixtures() -> Value {
    serde_json::from_str(include_str!("fixtures/payment_adapters_mercado_pago.json"))
        .expect("fixture")
}

fn text<'a>(value: &'a Value, name: &str) -> &'a str {
    value[name].as_str().expect("string")
}

fn list<'a>(value: &'a Value, name: &str) -> &'a [Value] {
    value[name].as_array().expect("array")
}

fn client(port: u16, attempts: u32) -> HttpClient {
    HttpClient::new(HttpClientOptions {
        base_url: format!("http://127.0.0.1:{port}"),
        default_headers: vec![("Authorization".to_owned(), CREDENTIAL.to_owned())],
        retry_policy: RetryPolicy {
            max_attempts: NonZeroU32::new(attempts).expect("above zero"),
            backoff_initial_seconds: 0.001,
            ..RetryPolicy::default()
        },
        ..HttpClientOptions::default()
    })
    .expect("a client")
}

fn options() -> MercadoPagoProviderOptions {
    MercadoPagoProviderOptions {
        action_retry_delays: vec![0.0, 0.0, 0.0],
        ..MercadoPagoProviderOptions::default()
    }
}

fn failure(error: &PaymentError) -> Value {
    let shown: String = format!("{error:?} {error}");
    assert!(
        !shown.contains("s3cret") && !shown.contains("@example.com"),
        "{shown}"
    );
    match error {
        PaymentError::Invalid(message) => json!({"value_error": message}),
        PaymentError::Status { status, .. } => json!({"status": status}),
        PaymentError::RefundExceedsBalance(error) => {
            json!({"exceeds": [error.charge_id, error.requested_cents, error.refundable_cents]})
        }
        PaymentError::RefundReferenceConflict(error) => {
            json!({"conflict": [error.charge_id, error.refund_reference]})
        }
        PaymentError::Failed(error)
            if error.is::<PaymentClientError>() || error.is::<PaymentError>() =>
        {
            json!({"failed": true})
        }
        PaymentError::Failed(error) => json!({"value_error": error.to_string()}),
        other => panic!("unexpected {other:?}"),
    }
}

/// `outcome` without the interpreter's own words for an amount that is not a
/// decimal, which come after the dash, without the text about a body that is
/// not an object, and with the expiry as an instant: the
/// crate keeps UTC, Python the offset it was given.
fn neutral(outcome: &Value) -> Value {
    let mut outcome: Value = outcome.clone();
    let message: Option<&str> = outcome["error"]["value_error"].as_str();
    if let Some((ours, _)) = message.and_then(|message| message.split_once(" — ")) {
        outcome = json!({"error": {"value_error": ours}});
    } else if message.is_some_and(|message| message.contains("not a JSON object")) {
        outcome = json!({"error": {"failed": true}});
    }
    let expiry: Option<&str> = outcome["ok"]["expires_at"].as_str();
    if let Some(expiry) = expiry {
        let expiry: DateTime<FixedOffset> = expiry.parse().expect("a moment");
        outcome["ok"]["expires_at"] = json!(expiry.timestamp_millis());
    }
    outcome
}

fn pix_request(args: &Value) -> PixChargeRequest {
    let mut body: Value = args.clone();
    let window: Option<f64> = body
        .as_object_mut()
        .expect("object")
        .remove("expires_in")
        .and_then(|seconds| seconds.as_f64());
    let mut request: PixChargeRequest = PixChargeRequest::model_validate(&body).expect("valid");
    request.expires_in = window
        .map(|seconds| TimeDelta::from_std(Duration::from_secs_f64(seconds)))
        .transpose()
        .expect("a window");
    request
}

async fn run(op: &str, args: &Value, http: HttpClient) -> Result<Value, PaymentError> {
    let pix: MercadoPagoPixProvider = MercadoPagoPixProvider::new(http.clone(), options());
    let card: MercadoPagoCardProvider = MercadoPagoCardProvider::new(http, options());
    let id: &str = args["id"].as_str().unwrap_or_default();
    let amount: Option<i64> = args["amount"].as_i64();
    match op {
        "pix_create" => {
            let request: PixChargeRequest = pix_request(args);
            pix.create_pix_charge(&request)
                .await
                .map(|charge| json!(charge))
        }
        "pix_get" => pix.get_pix_charge(id).await.map(|charge| json!(charge)),
        "pix_cancel" => pix.cancel_pix_charge(id).await.map(|charge| json!(charge)),
        "refunded" => pix.get_refunded_cents(id).await.map(Value::from),
        "refund" => pix
            .refund_pix_charge(id, amount, text(args, "reference"))
            .await
            .map(|refund| json!(refund)),
        "card_create" => {
            let request: CardChargeRequest =
                CardChargeRequest::model_validate(args).expect("valid");
            card.create_card_charge(&request)
                .await
                .map(|charge| json!(charge))
        }
        "card_get" => card.get_card_charge(id).await.map(|charge| json!(charge)),
        "card_cancel" => card
            .cancel_card_charge(id)
            .await
            .map(|charge| json!(charge)),
        "capture" => card
            .capture_card_charge(id)
            .await
            .map(|charge| json!(charge)),
        "card_refund" => card
            .refund_card_charge(id, amount)
            .await
            .map(|charge| json!(charge)),
        other => panic!("unexpected {other}"),
    }
}

/// The received requests with their bodies decoded and each random key named
/// after its order, as the recorder names them.
fn comparable(requests: &Value) -> Value {
    let mut requests: Value = requests.clone();
    let mut seen: Vec<String> = Vec::new();
    for received in requests.as_object_mut().expect("paths").values_mut() {
        for request in received.as_array_mut().expect("requests") {
            let sent: String = text(request, "body").to_owned();
            if !sent.is_empty() {
                request["body"] = serde_json::from_str(&sent).expect("JSON");
            }
            for header in request["headers"].as_array_mut().expect("headers") {
                let value: String = header[1].as_str().expect("text").to_owned();
                let random: bool =
                    uuid::Uuid::parse_str(&value).is_ok_and(|uuid| uuid.get_version_num() == 4);
                if header[0] == "x-idempotency-key" && random {
                    if !seen.contains(&value) {
                        seen.push(value.clone());
                    }
                    let place: Option<usize> = seen.iter().position(|key| *key == value);
                    header[1] = json!(format!("random {}", place.expect("seen")));
                }
                if header[0] == "content-length" {
                    header[1] = json!("");
                }
            }
        }
    }
    requests
}

async fn call(case: &Value) -> (Result<Value, PaymentError>, Value) {
    let server: FakeHttp = FakeHttp::start(&case["script"]).await;
    let outcome: Result<Value, PaymentError> =
        run(text(case, "op"), &case["args"], client(server.port, 1)).await;
    (outcome, comparable(&server.requests()))
}

#[test]
fn a_pix_reference_gives_the_key_python_derives() {
    let fixtures: Value = fixtures();
    for (reference, key) in fixtures["keys"].as_object().expect("keys") {
        assert_eq!(
            reference_idempotency_key(reference),
            key.as_str().expect("a key")
        );
    }
}

#[tokio::test]
async fn the_same_call_sends_and_answers_the_same() {
    let fixtures: Value = fixtures();
    for case in list(&fixtures, "calls") {
        let (outcome, requests) = call(case).await;
        let outcome: Value = match outcome {
            Ok(answer) => json!({"ok": answer}),
            Err(error) => json!({"error": failure(&error)}),
        };
        assert_eq!(
            neutral(&outcome),
            neutral(&case["outcome"]),
            "{}",
            case["name"]
        );
        assert_eq!(requests, comparable(&case["requests"]), "{}", case["name"]);
    }
}

/// Where Python answers with the error of a refusal, or not at all, and the
/// money may have moved.
#[tokio::test]
async fn a_doubt_is_never_a_refusal() {
    let fixtures: Value = fixtures();
    let mut doubts: usize = 0;
    for case in list(&fixtures, "deviations") {
        let name: &str = text(case, "name");
        let (outcome, requests) = call(case).await;
        match name {
            "refund padded reference" => {
                let refund: Value = outcome.expect("a refund");
                assert_eq!(refund["refund_reference"], "ticket-1");
                let sent = |requests: &Value| {
                    let sent: &Value = &requests["/v1/orders/ORDTST1/refund"][0]["headers"];
                    let header = sent.as_array().expect("headers").iter();
                    header
                        .clone()
                        .find(|pair| pair[0] == "x-idempotency-key")
                        .cloned()
                };
                let plain: &Value = list(&fixtures, "calls")
                    .iter()
                    .find(|case| case["name"] == "refund all")
                    .expect("recorded");
                assert_eq!(sent(&requests), sent(&plain["requests"]));
                assert_ne!(sent(&requests), sent(&case["requests"]));
            }
            "refund blank reference" | "card refund zero" => {
                assert!(
                    matches!(outcome, Err(PaymentError::Invalid(_))),
                    "{outcome:?}"
                );
                assert_eq!(requests, json!({}));
            }
            "paid short" | "paid nothing" | "paid unreadable" => {
                assert_eq!(case["outcome"]["ok"]["status"], "paid", "{name}");
                let charge: Value = outcome.expect("a charge");
                assert_eq!(charge["status"], "unknown", "{name}");
                assert_eq!(charge["provider_status"], "processed");
            }
            "card create 402 not json" => {
                assert!(matches!(
                    outcome,
                    Err(PaymentError::Status { status: 402, .. })
                ));
            }
            "odd id" => {
                assert!(matches!(
                    outcome,
                    Err(PaymentError::Status { status: 404, .. })
                ));
                assert!(requests["/v1/orders/a/b"].is_null());
            }
            _ => {
                assert!(
                    matches!(outcome, Err(PaymentError::Failed(_))),
                    "{name}: {outcome:?}"
                );
                assert_eq!(requests, comparable(&case["requests"]), "{name}");
                doubts += 1;
            }
        }
    }
    assert_eq!(doubts, 60);
}

async fn read(case: &Value) -> Result<Value, PaymentError> {
    let path: String = format!("/v1/orders/{}", text(case, "data_id"));
    let server: FakeHttp = FakeHttp::start(&json!({path.clone(): case["replies"]})).await;
    let provider: MercadoPagoPixProvider =
        MercadoPagoPixProvider::new(client(server.port, 1), options());
    let payload: Map<String, Value> = case["payload"].as_object().expect("object").clone();
    let notification: MercadoPagoWebhookEvent = MercadoPagoWebhookEvent {
        topic: text(case, "topic").to_owned(),
        event: None,
        data_id: text(case, "data_id").to_owned(),
        body: json!(payload).to_string().into(),
        payload,
    };
    let delivery: Result<MercadoPagoOrderDelivery, PaymentError> =
        provider.read_delivery(notification).await;
    let reads: usize = server.requests()[&path].as_array().map_or(0, Vec::len);
    assert_eq!(json!(reads), case["reads"], "{}", case["name"]);
    let delivery: MercadoPagoOrderDelivery = delivery?;
    let card = MercadoPagoCardProvider::charge_from_delivery(&delivery)?;
    let event = provider.parse_webhook(&delivery)?;
    Ok(json!({"read": delivery.order.is_some(), "event": event, "card": card}))
}

#[tokio::test]
async fn a_notification_is_read_and_mapped_alike() {
    let fixtures: Value = fixtures();
    for case in list(&fixtures, "deliveries") {
        let outcome: Value = match read(case).await {
            Ok(outcome) => outcome,
            Err(error) => json!({"error": failure(&error)}),
        };
        assert_eq!(
            neutral(&outcome),
            neutral(&case["outcome"]),
            "{}",
            case["name"]
        );
    }
}

/// Every state but the documented one, through both adapters.
#[tokio::test]
async fn only_processed_reads_as_paid() {
    let fixtures: Value = fixtures();
    let mut paid: BTreeMap<String, usize> = BTreeMap::new();
    for case in list(&fixtures, "calls") {
        if case["outcome"]["ok"]["status"] != PaymentStatusEnum::Paid.value() {
            continue;
        }
        let provider: &str = text(&case["outcome"]["ok"], "provider_status");
        *paid.entry(provider.to_owned()).or_default() += 1;
    }
    assert_eq!(paid.keys().collect::<Vec<_>>(), ["processed"]);
}

/// The transport repeats a refund under the key it already used.
#[tokio::test]
async fn a_transport_retry_keeps_the_key() {
    let fixtures: Value = fixtures();
    let case: &Value = list(&fixtures, "calls")
        .iter()
        .find(|case| case["name"] == "refund part")
        .expect("recorded");
    let path: &str = "/v1/orders/ORDTST1/refund";
    let mut script: Value = case["script"].clone();
    script[path]
        .as_array_mut()
        .expect("steps")
        .insert(0, json!({"status": 503, "body": "{}"}));
    let server: FakeHttp = FakeHttp::start(&script).await;
    let refund: Value = run("refund", &case["args"], client(server.port, 3))
        .await
        .expect("a refund");
    assert_eq!(refund, case["outcome"]["ok"]);
    let requests: Value = server.requests();
    let sent: &[Value] = list(&requests, path);
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0], sent[1]);
}

/// A key the service gave that comes out blank protects nothing, so the
/// create is not repeated.
#[tokio::test]
async fn a_blank_key_is_sent_once() {
    let script: Value =
        json!({"/v1/orders": [{"status": 503, "body": "{}"}, {"status": 503, "body": "{}"}]});
    for (key, times) in [("", 1), ("mine", 2)] {
        let server: FakeHttp = FakeHttp::start(&script).await;
        let provider: MercadoPagoPixProvider = MercadoPagoPixProvider::new(
            client(server.port, 2),
            MercadoPagoProviderOptions {
                idempotency_key: Some(std::sync::Arc::new(move |_| key.to_owned())),
                ..options()
            },
        );
        let request: PixChargeRequest = PixChargeRequest::new(1500, "order-1").expect("valid");
        assert!(provider.create_pix_charge(&request).await.is_err());
        assert_eq!(list(&server.requests(), "/v1/orders").len(), times);
    }
}
