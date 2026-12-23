//! The generated Mercado Pago client where money is at stake: what is sent
//! again, with which idempotency key, and what `Debug` and errors hide.
//!
//! `tests/fixtures/mercado_pago_retry.json` is recorded by
//! `scripts/python_mercado_pago_retry_fixtures.py`.
#![cfg(feature = "mercado-pago")]

#[path = "http/fake_http.rs"]
mod fake_http;

use std::fmt::Debug;
use std::num::NonZeroU32;

use fake_http::FakeHttp;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use tempest_rust_sdk::http_client::{HttpClient, HttpClientOptions};
use tempest_rust_sdk::integrations::payment::PaymentClientError;
use tempest_rust_sdk::integrations::payment::mercado_pago::{
    BankAccount, Card, CardToken, CardTokenRequest, CreateOAuthTokenBody, CreateOAuthTokenResponse,
    CreatePayoutBody, CreatePointRefundIntentBody, CustomerRequest, MercadoPagoClient, Order,
    OrderPayer, OrderPayment, OrderPaymentMethod, OrderPaymentMethodType, OrderRequest,
    OrderRequestType, OrderTransactions, PreferencePayer, SearchCustomersParams, WebhookEvent,
    WebhookSignatureHeader,
};
use tempest_rust_sdk::retry::RetryPolicy;
use tempest_rust_sdk::schemas::EmailStr;
use uuid::Uuid;

const KEY: &str = "0f0e0d0c-0b0a-4908-8706-050403020100";

fn client(port: u16, attempts: u32) -> MercadoPagoClient {
    let http: HttpClient = HttpClient::new(HttpClientOptions {
        base_url: format!("http://127.0.0.1:{port}"),
        timeout: 0.5,
        retry_policy: RetryPolicy {
            max_attempts: NonZeroU32::new(attempts).expect("at least one"),
            backoff_initial_seconds: 0.0,
            ..RetryPolicy::default()
        },
        ..HttpClientOptions::default()
    })
    .expect("a client");
    MercadoPagoClient::new(http)
}

fn order() -> OrderRequest {
    let payment: OrderPayment = OrderPayment::new(
        "19.90",
        OrderPaymentMethod::new("pix", OrderPaymentMethodType::BankTransfer),
    );
    OrderRequest::new(
        OrderRequestType::Online,
        "19.90",
        OrderPayer::new(EmailStr::parse("comprador@example.com").expect("an email")),
        OrderTransactions::default().payments(vec![payment]),
    )
}

async fn call(client: &MercadoPagoClient, operation: &str) -> Result<(), PaymentClientError> {
    let key: Uuid = KEY.parse().expect("a key");
    match operation {
        "create_order" => client.create_order(key, &order()).await.map(|_| ()),
        "refund_order" => client.refund_order("ORD1", key, None).await.map(|_| ()),
        "create_payout" => {
            let body: CreatePayoutBody = CreatePayoutBody::default().external_reference("P1");
            client.create_payout(&body).await
        }
        "create_point_refund_intent" => {
            let body: CreatePointRefundIntentBody = CreatePointRefundIntentBody::new(7);
            client
                .create_point_refund_intent("DEV1", &body)
                .await
                .map(|_| ())
        }
        other => panic!("unknown operation {other}"),
    }
}

/// With an idempotency key, the repetitions are Python's. Without one Python
/// sends again and Rust does not. Python also sends again after a connection
/// cut without an answer; the Rust `HttpClient` does not, for any provider.
#[tokio::test]
async fn only_a_keyed_write_is_sent_again() {
    let fixture: Vec<Value> =
        serde_json::from_str(include_str!("fixtures/mercado_pago_retry.json")).expect("fixture");
    assert_eq!(fixture.len(), 9);
    for case in &fixture {
        let path: &str = case["path"].as_str().expect("path");
        let mut script: Map<String, Value> = Map::new();
        script.insert(path.to_owned(), case["replies"].clone());
        let server: FakeHttp = FakeHttp::start(&Value::Object(script)).await;
        let attempts: u32 = serde_json::from_value(case["attempts"].clone()).expect("attempts");
        let outcome: Result<(), PaymentClientError> = call(
            &client(server.port, attempts),
            case["operation"].as_str().expect("operation"),
        )
        .await;
        if case["name"] == "connection_cut" {
            assert!(matches!(outcome, Err(PaymentClientError::Http(_))));
            assert_eq!(server.requests()[path][0], case["requests"][0]);
            assert_eq!(server.requests()[path].as_array().map(Vec::len), Some(1));
            assert_eq!(case["requests"].as_array().map(Vec::len), Some(2));
            continue;
        }
        let keyed: bool = path.starts_with("/v1/orders");
        let received: Value = server.requests()[path].clone();
        for request in received.as_array().expect("requests") {
            let sent: String = request["headers"].to_string();
            assert_eq!(sent.contains(KEY), keyed, "{}", case["name"]);
        }
        if !keyed {
            assert_eq!(received, json!([case["requests"][0]]), "{}", case["name"]);
            let refused: PaymentClientError = outcome.expect_err("sent once");
            assert_eq!(json!(refused.status()), case["replies"][0]["status"]);
            continue;
        }
        let refused: Option<u16> = outcome.err().map(|error| {
            error
                .status()
                .unwrap_or_else(|| panic!("{}: {error}", case["name"]))
        });
        assert_eq!(json!(refused), case["refused"], "{}", case["name"]);
        assert_eq!(received, case["requests"], "{}", case["name"]);
    }
}

#[tokio::test]
async fn a_refusal_does_not_print_the_payer() {
    let script: Value = json!({"/v1/orders": [
        {"status": 400, "body": "{\"message\":\"s3cret\"}"},
        {"status": 200, "body": "[\"s3cret\"]"},
    ]});
    let server: FakeHttp = FakeHttp::start(&script).await;
    let client: MercadoPagoClient = client(server.port, 1);
    for status in [400, 200] {
        let error: PaymentClientError = call(&client, "create_order").await.expect_err("refused");
        assert_eq!(error.status(), Some(status));
        assert!(!format!("{error}{error:?}").contains("s3cret"));
        assert!(
            error
                .response()
                .expect("the answer")
                .text()
                .contains("s3cret")
        );
    }
}

/// Parse `value` as `T`: none of the texts in it may reach `Debug`, and the
/// type still carries them.
fn hides<T: DeserializeOwned + Debug>(value: &Value) {
    let parsed: T = serde_json::from_value(value.clone()).expect("the documented shape");
    let shown: String = format!("{parsed:?}{parsed:#?}");
    assert!(!shown.contains("s3cret"), "{shown}");
    assert!(!shown.contains("987654"), "{shown}");
    assert!(shown.contains("\"***\""), "{shown}");
}

#[test]
fn debug_hides_card_and_personal_data() {
    let identification: Value = json!({"type": "CPF", "number": "987654"});
    let holder: Value = json!({"name": "s3cret", "identification": identification});
    let address: Value = json!({"street_name": "s3cret", "zip_code": "s3cret"});
    hides::<CardTokenRequest>(&json!({
        "card_number": "s3cret",
        "expiration_month": 12,
        "expiration_year": 987_654,
        "security_code": "s3cret",
        "cardholder": holder,
    }));
    hides::<CardToken>(&json!({
        "id": "s3cret",
        "first_six_digits": "987654",
        "last_four_digits": "s3cret",
        "cardholder": holder,
    }));
    hides::<Card>(&json!({
        "first_six_digits": "987654",
        "last_four_digits": "s3cret",
        "cardholder": holder,
    }));
    hides::<BankAccount>(&json!({
        "account_number": "s3cret",
        "routing_number": "s3cret",
        "account_type": "checking",
    }));
    hides::<CustomerRequest>(&json!({
        "email": "s3cret@example.com",
        "first_name": "s3cret",
        "phone": {"area_code": "11", "number": "987654"},
        "identification": identification,
        "address": address,
    }));
    hides::<PreferencePayer>(&json!({
        "name": "s3cret",
        "surname": "s3cret",
        "email": "s3cret@example.com",
        "address": address,
    }));
    hides::<OrderPayer>(&json!({
        "email": "s3cret@example.com",
        "first_name": "s3cret",
        "phone": {"number": "987654"},
        "address": address,
    }));
}

#[test]
fn debug_hides_credentials_and_free_data() {
    hides::<CreateOAuthTokenBody>(&json!({
        "client_id": "1",
        "client_secret": "s3cret",
        "grant_type": "authorization_code",
        "code": "s3cret",
        "code_verifier": "s3cret",
        "refresh_token": "s3cret",
    }));
    hides::<CreateOAuthTokenResponse>(&json!({
        "access_token": "s3cret",
        "refresh_token": "s3cret",
        "token_type": "bearer",
    }));
    hides::<WebhookSignatureHeader>(&json!({"ts": "1", "v1": "s3cret"}));
    hides::<WebhookEvent>(&json!({
        "id": KEY,
        "event_id": KEY,
        "event_type": "payment.completed",
        "resource_id": KEY,
        "created_at": "2026-11-13T00:00:00Z",
        "data": {"card": "s3cret"},
    }));
    let order: Order =
        serde_json::from_value(json!({"id": "ORD1", "new_field": "s3cret"})).expect("an order");
    let shown: String = format!("{order:?}");
    assert!(shown.contains("ORD1") && shown.contains("new_field"));
    assert!(!shown.contains("s3cret"));
}

#[test]
fn debug_names_the_search_arguments_without_their_values() {
    let params: SearchCustomersParams =
        SearchCustomersParams::default().email("s3cret@example.com");
    assert_eq!(format!("{params:?}"), "SearchCustomersParams([\"email\"])");
}
