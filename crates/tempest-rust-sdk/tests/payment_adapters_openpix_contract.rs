//! Contract of the `OpenPix` adapters with the Python SDK, recorded by
//! `scripts/python_payment_adapters_openpix_fixtures.py`: the same call sends
//! the same requests and gives the same answer.
#![cfg(feature = "openpix")]

#[path = "http/fake_http.rs"]
mod fake_http;

use std::num::NonZeroU32;

use chrono::TimeDelta;
use fake_http::FakeHttp;
use serde_json::{Value, json};
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::exceptions::AppException;
use tempest_rust_sdk::http_client::{HttpClient, HttpClientOptions};
use tempest_rust_sdk::integrations::payment::adapters::openpix::PROVIDER_NAME;
use tempest_rust_sdk::integrations::payment::adapters::{
    OpenPixPayoutProvider, OpenPixPixProvider,
};
use tempest_rust_sdk::integrations::payment::openpix::{
    OpenPixClient, OpenPixMoneyError, parse_event,
};
use tempest_rust_sdk::integrations::payment::{
    PaymentClientError, PaymentError, PaymentStatusEnum, PayoutError, PayoutProvider,
    PayoutRequest, PixChargeRequest, PixEventTypeEnum, PixPaymentEvent, PixProvider,
    PixRefundProvider, PixWebhookProvider,
};
use tempest_rust_sdk::retry::RetryPolicy;

const CREDENTIAL: &str = "s3cret-fixture-credential";

fn fixtures() -> Value {
    serde_json::from_str(include_str!("fixtures/payment_adapters_openpix.json")).expect("fixture")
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

fn failure(error: PaymentError) -> Value {
    assert!(!format!("{error:?} {error}").contains(CREDENTIAL));
    match error {
        PaymentError::Invalid(message) => json!({"value_error": message}),
        PaymentError::Status { status, .. } => json!({"status": status}),
        PaymentError::RefundExceedsBalance(error) => {
            json!({"exceeds": [error.charge_id, error.requested_cents, error.refundable_cents]})
        }
        PaymentError::RefundReferenceConflict(error) => {
            json!({"conflict": [error.charge_id, error.refund_reference]})
        }
        PaymentError::Failed(error) if error.is::<PaymentClientError>() => json!({"failed": true}),
        PaymentError::Failed(error) => json!({"value_error": error.to_string()}),
        other => panic!("unexpected {other:?}"),
    }
}

fn payout_failure(error: PayoutError) -> Value {
    match error {
        PayoutError::Rejected(error) => json!({"rejected": AppException::message(&error)}),
        PayoutError::Failed(error) => {
            failure(*error.downcast::<PaymentError>().expect("a payment error"))
        }
    }
}

fn order(args: &Value) -> PixChargeRequest {
    let mut body: Value = args.clone();
    let window: Option<f64> = body
        .as_object_mut()
        .expect("object")
        .remove("expires_in")
        .and_then(|seconds| seconds.as_f64());
    let mut order: PixChargeRequest = PixChargeRequest::model_validate(&body).expect("an order");
    order.expires_in = window
        .map(|seconds| TimeDelta::from_std(std::time::Duration::from_secs_f64(seconds)))
        .transpose()
        .expect("a window");
    order
}

async fn run(op: &str, args: &Value, http: HttpClient) -> Result<Value, Value> {
    if op == "payout" {
        let request: PayoutRequest = PayoutRequest::model_validate(args).expect("a payout");
        return OpenPixPayoutProvider::new(http)
            .transfer_to_pix_key(&request)
            .await
            .map(|result| json!(result))
            .map_err(payout_failure);
    }
    let provider: OpenPixPixProvider = OpenPixPixProvider::new(OpenPixClient::new(http));
    let answer: Result<Value, PaymentError> = match op {
        "create" => provider
            .create_pix_charge(&order(args))
            .await
            .map(|charge| json!(charge)),
        "get" => provider
            .get_pix_charge(text(args, "id"))
            .await
            .map(|charge| json!(charge)),
        "cancel" => provider
            .cancel_pix_charge(text(args, "id"))
            .await
            .map(|charge| json!(charge)),
        "refunded" => provider
            .get_refunded_cents(text(args, "id"))
            .await
            .map(Value::from),
        "refund" => provider
            .refund_pix_charge(
                text(args, "id"),
                args["amount"].as_i64(),
                text(args, "reference"),
            )
            .await
            .map(|refund| json!(refund)),
        other => panic!("unexpected {other}"),
    };
    answer.map_err(failure)
}

/// The outcome of a recorded call and the requests it made.
async fn replay(call: &Value, attempts: u32) -> (Value, Value) {
    let server: FakeHttp = FakeHttp::start(&call["script"]).await;
    let http: HttpClient = client(server.port, attempts);
    let outcome: Value = match run(text(call, "op"), &call["args"], http).await {
        Ok(answer) => json!({"ok": answer}),
        Err(error) => json!({"error": error}),
    };
    (outcome, server.requests())
}

fn requests_to(requests: &Value, path: &str) -> usize {
    requests[path].as_array().map_or(0, Vec::len)
}

const REFUNDS: &str = "/api/v1/charge/order-1/refund";

#[tokio::test]
async fn calls_match_python() {
    let fixtures: Value = fixtures();
    assert_eq!(fixtures["provider_name"], PROVIDER_NAME);
    for call in list(&fixtures, "calls") {
        let name: String = format!("{} {}", text(call, "op"), text(call, "name"));
        let (outcome, requests): (Value, Value) = replay(call, 1).await;
        assert_eq!(outcome, call["outcome"], "{name}");
        assert_eq!(requests, call["requests"], "{name}");
    }
}

/// Python asks for a client that never retries; here the call never does.
#[tokio::test]
async fn a_payout_goes_out_once_over_a_client_that_retries() {
    for call in list(&fixtures(), "calls") {
        if text(call, "op") != "payout" {
            continue;
        }
        let (outcome, requests): (Value, Value) = replay(call, 3).await;
        assert_eq!(outcome, call["outcome"]);
        assert_eq!(requests_to(&requests, "/api/v1/payment"), 1);
    }
}

/// The message up to the words of `decimal.Decimal`, which for a list or a
/// dict talk about its own constructor.
fn refused_value(outcome: &Value) -> &str {
    let (refusal, _): (&str, &str) = text(outcome, "value_error")
        .split_once(" — ")
        .expect("a reason");
    refusal
}

#[test]
fn deliveries_match_python() {
    for case in list(&fixtures(), "deliveries") {
        let body: &Value = &case["body"];
        let value: &Value = &body["charge"]["value"];
        let (ours, python): (Value, &Value) = (read_delivery(body), &case["outcome"]);
        if value.is_array() || value.is_object() {
            assert_eq!(refused_value(&ours), refused_value(python), "{body}");
        } else {
            assert_eq!(ours, *python, "{body}");
        }
    }
}

fn provider() -> OpenPixPixProvider {
    OpenPixPixProvider::new(OpenPixClient::new(client(9, 1)))
}

fn read_delivery(body: &Value) -> Value {
    match provider().parse_webhook(&parse_event(body.to_string().as_bytes())) {
        Ok(event) => json!({"ok": event}),
        Err(error) => failure(error),
    }
}

/// Python gives the money back on every `4xx`; here only on one that proves
/// nothing was paid.
#[tokio::test]
async fn a_payout_that_may_have_been_made_is_kept_in_doubt() {
    for call in list(&fixtures()["deviations"], "payouts") {
        let name: &str = text(call, "name");
        assert!(call["outcome"]["error"]["rejected"].is_string(), "{name}");
        let (outcome, requests): (Value, Value) = replay(call, 3).await;
        assert!(outcome["error"]["status"].is_u64(), "{name}: {outcome}");
        assert_eq!(requests, call["requests"], "{name}");
    }
}

/// Python reports these as paid, with the amount of the charge.
#[test]
fn a_pix_worth_less_than_the_charge_is_not_a_payment() {
    for case in list(&fixtures()["deviations"], "short_payments") {
        let python: &Value = &case["outcome"]["ok"];
        assert_eq!(python["type"], "charge_paid");
        assert_eq!(python["charge"]["status"], "paid");
        let body: String = case["body"].to_string();
        let event: PixPaymentEvent = provider()
            .parse_webhook(&parse_event(body.as_bytes()))
            .expect("an event");
        assert_eq!(event.event_type, PixEventTypeEnum::Unknown, "{body}");
        let charge = event.charge.expect("a charge");
        assert_eq!(charge.status, PaymentStatusEnum::Unknown, "{body}");
        assert_eq!(charge.provider_status, "COMPLETED");
        assert_eq!(charge.amount_cents, 1990);
    }
}

/// Python compares the reference as it was given with the one it stored
/// without the blanks, finds nothing, and gives the money back twice.
#[tokio::test]
async fn a_padded_reference_finds_its_refund() {
    let call: &Value = &fixtures()["deviations"]["padded_reference"];
    assert_eq!(call["outcome"]["ok"]["refunded_cents"], 1000);
    assert_eq!(requests_to(&call["requests"], REFUNDS), 2);
    let (outcome, requests): (Value, Value) = replay(call, 1).await;
    assert_eq!(outcome["ok"]["refunded_cents"], 500);
    assert_eq!(outcome["ok"]["refund_reference"], "r-1");
    assert_eq!(requests_to(&requests, REFUNDS), 1);
}

#[tokio::test]
async fn a_blank_reference_is_refused_before_the_provider() {
    let call: &Value = &fixtures()["deviations"]["blank_reference"];
    assert_eq!(call["outcome"]["ok"]["amount_cents"], 500);
    let (outcome, requests): (Value, Value) = replay(call, 1).await;
    assert_eq!(
        outcome["error"]["value_error"],
        "refund_reference must not be blank"
    );
    assert_eq!(requests, json!({}));
}

/// Python answers the error of the second list, a `400` that reads as a
/// refusal, when what matters is that the refund may have been made.
#[tokio::test]
async fn a_refund_in_doubt_stays_in_doubt_when_the_list_fails() {
    let call: &Value = &fixtures()["deviations"]["list_down_after_a_cut"];
    assert_eq!(call["outcome"]["error"], json!({"status": 400}));
    let (outcome, requests): (Value, Value) = replay(call, 1).await;
    assert_eq!(outcome["error"], json!({"failed": true}));
    assert_eq!(requests, call["requests"]);
}

/// Python counts the refund it has just been told was refused.
#[tokio::test]
async fn a_refund_refused_at_once_is_not_counted() {
    let call: &Value = &fixtures()["deviations"]["refused_at_once"];
    assert_eq!(call["outcome"]["ok"]["refunded_cents"], 500);
    let mut expected: Value = call["outcome"].clone();
    expected["ok"]["refunded_cents"] = json!(0);
    assert_eq!(replay(call, 1).await.0, expected);
}

#[tokio::test]
async fn dates_are_utc() {
    for (name, python) in [
        ("naive_date", "2026-08-29T15:17:16"),
        ("offset_date", "2026-08-29T12:17:16-03:00"),
    ] {
        let call: &Value = &fixtures()["deviations"][name];
        assert_eq!(call["outcome"]["ok"]["expires_at"], python);
        let mut expected: Value = call["outcome"].clone();
        expected["ok"]["expires_at"] = json!("2026-08-29T15:17:16Z");
        assert_eq!(replay(call, 1).await.0, expected);
    }
}

/// Python reads `true` as one cent.
#[test]
fn a_boolean_is_not_an_amount() {
    let case: &Value = &fixtures()["deviations"]["boolean_value"];
    assert_eq!(case["outcome"]["ok"]["charge"]["amount_cents"], 1);
    assert_eq!(
        read_delivery(&case["body"])["value_error"],
        "OpenPix delivered a charge whose value cannot be read as cents: True \
         (correlationID='order-1') — not a number: True"
    );
}

/// A comment cut in the middle of an emoji: the payment is still read.
#[tokio::test]
async fn half_an_emoji_does_not_lose_the_payment() {
    let charge: &str = r#"{"value":1990,"identifier":"id-1","correlationID":"order-1","status":"COMPLETED","comment":"thanks \ud83d"}"#;
    let body: String = format!(r#"{{"event":"OPENPIX:CHARGE_COMPLETED","charge":{charge}}}"#);
    let event: PixPaymentEvent = provider()
        .parse_webhook(&parse_event(body.as_bytes()))
        .expect("an event");
    assert_eq!(event.event_type, PixEventTypeEnum::ChargePaid);
    let delivered = event.charge.expect("a charge");
    assert_eq!(delivered.status, PaymentStatusEnum::Paid);
    assert_eq!(delivered.raw["comment"], "thanks \u{fffd}");

    let call: Value = json!({
        "op": "get",
        "args": {"id": "id-1"},
        "script": {"/api/v1/charge/id-1": [
            {"status": 200, "body": format!(r#"{{"charge":{charge}}}"#)}
        ]},
    });
    let (outcome, _): (Value, Value) = replay(&call, 1).await;
    assert_eq!(outcome["ok"]["status"], "paid");
    assert_eq!(outcome["ok"]["raw"]["comment"], "thanks \u{fffd}");
}

/// The amount that cannot be read came in a `2xx`: the charge may exist.
#[tokio::test]
async fn an_unreadable_creation_is_a_doubt() {
    for charge in [json!(null), json!({"value": -1})] {
        let script: Value = json!({"/api/v1/charge": [
            {"status": 200, "body": json!({"charge": charge}).to_string()}
        ]});
        let server: FakeHttp = FakeHttp::start(&script).await;
        let provider = OpenPixPixProvider::new(OpenPixClient::new(client(server.port, 1)));
        let request: PixChargeRequest = PixChargeRequest::new(1, "order-1").expect("valid");
        let error: PaymentError = provider.create_pix_charge(&request).await.expect_err("no");
        let PaymentError::Failed(source) = error else {
            panic!("unexpected {error:?}");
        };
        assert_eq!(source.is::<OpenPixMoneyError>(), !charge.is_null());
    }
}
