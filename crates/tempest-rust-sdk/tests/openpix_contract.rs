//! Contract of the `OpenPix` money, events, webhooks and error handling with
//! the Python SDK, recorded by `scripts/python_openpix_fixtures.py`. The
//! operations and the types are in `openpix_client_contract.rs`.
#![cfg(all(feature = "openpix", feature = "api"))]

#[path = "http/fake_http.rs"]
mod fake_http;

use std::error::Error;

use axum::body::{Body, to_bytes};
use axum::http::{HeaderName, HeaderValue, Request, Response};
use axum::routing::post;
use axum::{Extension, Json, Router};
use serde_json::{Map, Value, json};
use tempest_rust_sdk::http_client::{HttpClient, HttpClientError, HttpClientOptions};
use tempest_rust_sdk::integrations::payment::openpix::{
    ChargePayload, ChargeStatus, ChargeType, CreateChargeParams, CreateChargeResponse,
    CreateStablecoinPayoutBody, CustomerPayload, DEFAULT_BASE_URL, GetChargeResponse,
    ListChargesParams, OPENPIX_WEBHOOK_PUBLIC_KEY, OPENPIX_WEBHOOK_SIGNATURE_HEADER, OpenPixClient,
    OpenPixEnvironmentEnum, OpenPixEventEnum, OpenPixMoneyError, OpenPixWebhookEvent,
    OpenPixWebhookVerification, OpenPixWebhookVerifierOptions, StablecoinDepositRequestCurrency,
    cents_to_reais, decode_public_key, parse_event, reais_to_cents, to_cents, webhook_verifier,
};
use tempest_rust_sdk::integrations::payment::{PaymentClientError, PaymentError};
use tempest_rust_sdk::retry::RetryPolicy;
use tempest_rust_sdk::schemas::input::parse_input;
use tempest_rust_sdk::webhooks::{
    RsaWebhookAlgorithm, RsaWebhookSignatureVerifier, RsaWebhookSignatureVerifierOptions,
};
use tower::ServiceExt;

use fake_http::FakeHttp;

const CREDENTIAL: &str = "s3cret-fixture-credential";

fn fixtures() -> Value {
    serde_json::from_str(include_str!("fixtures/openpix.json")).expect("fixture")
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().expect(key)
}

fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value[key].as_array().expect(key)
}

#[test]
fn constants_match_python() {
    let fixture: Value = fixtures();
    assert_eq!(
        json!({
            "DEFAULT_BASE_URL": DEFAULT_BASE_URL,
            "OPENPIX_WEBHOOK_PUBLIC_KEY": OPENPIX_WEBHOOK_PUBLIC_KEY,
            "OPENPIX_WEBHOOK_SIGNATURE_HEADER": OPENPIX_WEBHOOK_SIGNATURE_HEADER,
        }),
        fixture["constants"]
    );
    assert_eq!(json!(OpenPixEventEnum::MEMBERS), fixture["events"]);
    let environments: Map<String, Value> = OpenPixEnvironmentEnum::MEMBERS
        .iter()
        .map(|member| (member.to_string(), json!(member.base_url())))
        .collect();
    assert_eq!(Value::Object(environments), fixture["environments"]);
    assert_eq!(
        OpenPixEnvironmentEnum::from_value("sandbox"),
        Some(OpenPixEnvironmentEnum::Sandbox)
    );
    assert_eq!(OpenPixEnvironmentEnum::from_value("Sandbox"), None);
}

fn check_money(name: &str, convert: impl Fn(&Value) -> Result<Value, OpenPixMoneyError>) {
    for case in list(&fixtures()["money"], name) {
        match convert(&case["value"]) {
            Ok(result) => assert_eq!(result, case["result"], "{name} {case}"),
            Err(OpenPixMoneyError::OutOfRange) => {
                assert!(case["result"].as_f64() > Some(9.2e18), "{name} {case}");
            }
            Err(error) => assert_eq!(error.to_string(), text(case, "error"), "{name}"),
        }
    }
}

#[test]
fn money_matches_python() {
    check_money("to_cents", |value| to_cents(value).map(Value::from));
    check_money("reais_to_cents", |value| {
        reais_to_cents(value).map(Value::from)
    });
    check_money("cents_to_reais", |value| {
        cents_to_reais(value.as_i64().expect("cents")).map(|amount| json!(amount.to_string()))
    });
    assert_eq!(to_cents(1990_i64), Ok(1990));
    assert_eq!(to_cents(&"1990".to_owned()), Ok(1990));
    assert_eq!(to_cents(cents_to_reais(199_000).expect("reais")), Ok(1990));
    assert_eq!(
        to_cents(f64::INFINITY),
        Err(OpenPixMoneyError::NotFinite("inf".to_owned()))
    );
}

#[test]
fn a_boolean_is_not_money() {
    assert_eq!(
        to_cents(&json!(true)),
        Err(OpenPixMoneyError::NotANumber("True".to_owned()))
    );
}

#[test]
fn published_keys_decode_as_python() {
    for case in list(&fixtures(), "public_keys") {
        let decoded = decode_public_key(text(case, "value"));
        if let Some(result) = case.get("result") {
            assert_eq!(decoded.map(Value::from), Ok(result.clone()));
        } else {
            let message: String = decoded.expect_err("refused").to_string();
            assert!(text(case, "error").starts_with(&message), "{case}");
        }
    }
}

#[test]
fn signatures_match_python() {
    let mut accepted: usize = 0;
    for case in list(&fixtures(), "signatures") {
        let algorithm: RsaWebhookAlgorithm = match text(case, "algorithm") {
            "sha384" => RsaWebhookAlgorithm::Sha384,
            "sha512" => RsaWebhookAlgorithm::Sha512,
            _ => RsaWebhookAlgorithm::Sha256,
        };
        let verified: bool = RsaWebhookSignatureVerifier::new(
            text(case, "key"),
            RsaWebhookSignatureVerifierOptions {
                algorithm,
                ..RsaWebhookSignatureVerifierOptions::default()
            },
        )
        .is_ok_and(|verifier| {
            verifier.verify(text(case, "body").as_bytes(), text(case, "signature"))
        });
        assert_eq!(json!(verified), case["verified"], "{}", case["name"]);
        accepted += usize::from(verified);
    }
    assert_eq!(accepted, 15);
}

#[test]
fn a_key_that_verifies_nothing_is_refused_at_boot() {
    for case in list(&fixtures(), "signatures") {
        let name: &str = text(case, "name");
        let built = webhook_verifier(OpenPixWebhookVerifierOptions {
            public_key_pem: text(case, "key").to_owned(),
            ..OpenPixWebhookVerifierOptions::default()
        });
        let bad: bool = [
            "empty key",
            "blank key",
            "truncated key",
            "key without the end",
            "key without the armor",
            "the private key",
            "an elliptic curve key",
            "an Ed25519 key",
        ]
        .contains(&name);
        assert_eq!(built.is_err(), bad, "{name}");
    }
}

async fn answer(event: OpenPixWebhookEvent) -> Json<Value> {
    assert!(!format!("{event:?}").contains("1990"));
    let body: String = event.body.iter().map(|byte| char::from(*byte)).collect();
    Json(json!({
        "event_name": event.event_name,
        "event": event.event,
        "payload": event.payload,
        "body": body,
    }))
}

fn webhook_app(key: &str) -> Router {
    let verification = |header_name: &str| {
        let options: OpenPixWebhookVerifierOptions = OpenPixWebhookVerifierOptions {
            public_key_pem: key.to_owned(),
            header_name: header_name.to_owned(),
        };
        OpenPixWebhookVerification::new(webhook_verifier(options).expect("a key"))
    };
    let published: OpenPixWebhookVerification = OpenPixWebhookVerification::new(
        webhook_verifier(OpenPixWebhookVerifierOptions::default()).expect("the published key"),
    );
    Router::new()
        .route(
            "/usual",
            post(answer).layer(Extension(verification(OPENPIX_WEBHOOK_SIGNATURE_HEADER))),
        )
        .route(
            "/renamed",
            post(answer).layer(Extension(
                verification("X-Woovi-Signature").error_message("assinatura inválida"),
            )),
        )
        .route("/published", post(answer).layer(Extension(published)))
        .route("/unlayered", post(answer))
}

async fn deliver(app: &Router, path: &str, body: &str, headers: &[Value]) -> (u16, Value) {
    let mut request: Request<Body> = Request::post(path)
        .body(Body::from(body.to_owned()))
        .expect("request");
    for header in headers {
        let name: HeaderName = header[0]
            .as_str()
            .and_then(|name| name.parse().ok())
            .expect("name");
        let value: Vec<u8> = header[1]
            .as_str()
            .expect("value")
            .chars()
            .map(|character| u8::try_from(character).expect("Latin-1"))
            .collect();
        request
            .headers_mut()
            .append(name, HeaderValue::from_bytes(&value).expect("value"));
    }
    let response: Response<Body> = app.clone().oneshot(request).await.expect("infallible");
    let status: u16 = response.status().as_u16();
    let body = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (status, serde_json::from_slice(&body).expect("json"))
}

#[tokio::test]
async fn deliveries_match_python() {
    let fixture: Value = fixtures();
    let deliveries: &Value = &fixture["deliveries"];
    let app: Router = webhook_app(text(deliveries, "key"));
    for case in list(deliveries, "requests") {
        let (status, body): (u16, Value) = deliver(
            &app,
            text(case, "path"),
            text(case, "body"),
            list(case, "headers"),
        )
        .await;
        assert_eq!(json!(status), case["status"], "{case}");
        assert_eq!(body, case["answer"], "{case}");
    }
    assert_eq!(deliver(&app, "/unlayered", "{}", &[]).await.0, 500);
}

#[test]
fn decoding_differs_from_python_where_it_was_decided() {
    let fixture: Value = fixtures();
    let deviations: &Value = &fixture["deliveries"]["deviations"];
    let null: &Value = &deviations["null_event"];
    assert_eq!(null["event_name"], "None");
    assert_eq!(parse_event(text(null, "body").as_bytes()).event_name, "");
    let surrogate: &Value = &deviations["lone_surrogate"];
    assert_eq!(surrogate["event_name"], "OPENPIX:CHARGE_COMPLETED");
    let event: OpenPixWebhookEvent = parse_event(text(surrogate, "body").as_bytes());
    assert_eq!(event.event, Some(OpenPixEventEnum::ChargeCompleted));
    assert_eq!(event.payload["comment"], "\u{fffd}");
    assert_eq!(event.body, text(surrogate, "body"));
}

#[test]
fn mapping_keys_are_stripped_as_pydantic_strips_them() {
    for case in list(&fixtures(), "keys") {
        let parsed: Map<String, Value> =
            parse_input::<Map<String, Value>>(&case[0], &[]).expect("a mapping");
        let pairs: Vec<Value> = parsed
            .iter()
            .map(|(key, value)| json!([key, value]))
            .collect();
        assert_eq!(json!(pairs), case[1]);
    }
}

fn client(port: u16, timeout: f64) -> OpenPixClient {
    let http: HttpClient = HttpClient::new(HttpClientOptions {
        base_url: format!("http://127.0.0.1:{port}"),
        timeout,
        retry_policy: RetryPolicy {
            backoff_initial_seconds: 0.001,
            retry_on_read_timeout: false,
            ..RetryPolicy::default()
        },
        default_headers: vec![("Authorization".to_owned(), CREDENTIAL.to_owned())],
        ..HttpClientOptions::default()
    })
    .expect("a client");
    OpenPixClient::new(http)
}

async fn create(client: &OpenPixClient) -> Result<CreateChargeResponse, PaymentClientError> {
    let mut params: CreateChargeParams = CreateChargeParams::default();
    params.return_existing = Some(true);
    client
        .create_charge(&params, &ChargePayload::new("order-1", 1990))
        .await
}

async fn create_once(client: &OpenPixClient) -> Result<CreateChargeResponse, PaymentClientError> {
    client
        .create_charge(
            &CreateChargeParams::default(),
            &ChargePayload::new("order-1", 1990),
        )
        .await
}

fn outcome(result: Result<Value, PaymentClientError>) -> Value {
    let error: PaymentClientError = match result {
        Ok(value) => return json!({ "ok": value }),
        Err(error) => error,
    };
    let shown: String = format!("{error} {error:?} {error:#?}");
    for hidden in ["LEAK-VALUE", CREDENTIAL, "127.0.0.1", "a%2Fb", "a/b"] {
        assert!(!shown.contains(hidden), "{shown}");
    }
    let described: Value = match &error {
        PaymentClientError::Status { response, .. } => {
            assert_eq!(error.status(), Some(response.status));
            json!({ "status": response.status })
        }
        PaymentClientError::UnexpectedBody { .. } => {
            assert!(error.response().is_some());
            json!({ "unexpected": true })
        }
        PaymentClientError::Http(_) => json!({ "transport": true }),
        other => panic!("unexpected {other:?}"),
    };
    let applied: bool = error.status().is_none_or(|status| status < 300);
    let error: PaymentError = error.into();
    assert_eq!(matches!(error, PaymentError::Failed(_)), applied);
    assert!(!matches!(error, PaymentError::Invalid(_)));
    assert!(!format!("{error}{error:?}").contains("LEAK-VALUE"));
    described
}

#[tokio::test]
async fn answers_match_python() {
    for case in list(&fixtures(), "answers") {
        let path: &str = text(case, "path");
        let server: FakeHttp = FakeHttp::start(&json!({ path: case["replies"] })).await;
        let client: OpenPixClient = client(server.port, 10.0);
        let result: Result<Value, PaymentClientError> = match text(case, "call") {
            "create" => create(&client).await.map(|answer| json!(answer)),
            "once" => create_once(&client).await.map(|answer| json!(answer)),
            _ => {
                let answer: Result<GetChargeResponse, PaymentClientError> =
                    client.get_charge("a/b").await;
                answer.map(|answer| json!(answer))
            }
        };
        let sent: usize = server.requests()[path].as_array().expect("requests").len();
        if case["replies"][0]["close"] == json!(true) {
            assert_eq!(outcome(result), json!({ "transport": true }));
            assert_eq!((sent, case["requests"].as_u64()), (1, Some(2)));
        } else if case["call"] == "once" {
            assert_eq!(outcome(result), case["outcome"], "{case}");
            assert_eq!((sent, case["requests"].as_u64()), (1, Some(3)));
        } else {
            assert_eq!(outcome(result), case["outcome"], "{case}");
            assert_eq!(json!(sent), case["requests"], "{case}");
        }
    }
}

fn insisting(port: u16, failure_threshold: u32) -> OpenPixClient {
    let http: HttpClient = HttpClient::new(HttpClientOptions {
        base_url: format!("http://127.0.0.1:{port}"),
        timeout: 0.2,
        failure_threshold,
        retry_policy: RetryPolicy {
            backoff_initial_seconds: 0.001,
            retry_on_read_timeout: true,
            ..RetryPolicy::default()
        },
        ..HttpClientOptions::default()
    })
    .expect("a client");
    OpenPixClient::new(http)
}

/// The policy asks for three attempts after a read timeout.
#[tokio::test]
async fn a_timeout_repeats_only_what_the_provider_recognizes() {
    let path: &str = "/api/v1/charge";
    let slow: Value = json!({"status": 200, "body": "{}", "delay": 5.0});
    let server: FakeHttp = FakeHttp::start(&json!({ path: vec![slow; 4] })).await;
    let client: OpenPixClient = insisting(server.port, 50);
    create_once(&client).await.expect_err("a timeout");
    assert_eq!(server.requests()[path].as_array().map(Vec::len), Some(1));
    create(&client).await.expect_err("a timeout");
    assert_eq!(server.requests()[path].as_array().map(Vec::len), Some(4));
}

#[tokio::test]
async fn a_blank_key_is_no_key() {
    let path: &str = "/api/v1/stablecoin/payout";
    let failure: Value = json!({"status": 503, "body": ""});
    let server: FakeHttp = FakeHttp::start(&json!({ path: vec![failure; 6] })).await;
    let client: OpenPixClient = insisting(server.port, 50);
    let payout: CreateStablecoinPayoutBody =
        CreateStablecoinPayoutBody::new(1990, StablecoinDepositRequestCurrency::Usdt, "chave");
    for (key, sent) in [(None, 1), (Some("  "), 2), (Some("payout-1"), 5)] {
        let body: CreateStablecoinPayoutBody = match key {
            Some(key) => payout.clone().correlation_id(key),
            None => payout.clone(),
        };
        client
            .create_stablecoin_payout(&body)
            .await
            .expect_err("a 503");
        assert_eq!(server.requests()[path].as_array().map(Vec::len), Some(sent));
    }
}

/// A call sent once counts for the breaker as any other.
#[tokio::test]
async fn failures_of_calls_sent_once_open_the_breaker() {
    let path: &str = "/api/v1/charge";
    let failure: Value = json!({"status": 503, "body": ""});
    let server: FakeHttp = FakeHttp::start(&json!({ path: vec![failure; 3] })).await;
    let client: OpenPixClient = insisting(server.port, 2);
    for _ in 0..2 {
        let error: PaymentClientError = create_once(&client).await.expect_err("a 503");
        assert_eq!(error.status(), Some(503));
    }
    let error: PaymentClientError = create_once(&client).await.expect_err("open");
    assert!(matches!(
        error,
        PaymentClientError::Http(HttpClientError::CircuitOpen(_))
    ));
    assert_eq!(server.requests()[path].as_array().map(Vec::len), Some(2));
}

#[test]
fn personal_data_stays_out_of_debug() {
    let mut params: ListChargesParams = ListChargesParams::default();
    params.customer = Some("maria@example.com.br".to_owned());
    assert_eq!(format!("{params:?}"), r#"ListChargesParams(["customer"])"#);
    let customer: CustomerPayload = CustomerPayload::new("Maria")
        .email("maria@example.com.br")
        .tax_id("11144477735");
    let shown: String = format!("{customer:?}");
    for hidden in ["Maria", "maria@", "11144477735"] {
        assert!(!shown.contains(hidden), "{shown}");
    }
}

#[tokio::test]
async fn a_timeout_may_have_been_applied() {
    let path: &str = "/api/v1/charge";
    let reply: Value = json!({"status": 200, "body": "{}", "delay": 5.0});
    let server: FakeHttp = FakeHttp::start(&json!({ path: [reply] })).await;
    let error: PaymentError = create(&client(server.port, 0.2))
        .await
        .expect_err("a timeout")
        .into();
    assert!(matches!(error, PaymentError::Failed(_)));
    let source: Option<&PaymentClientError> = error.source().and_then(<dyn Error>::downcast_ref);
    assert!(matches!(source, Some(PaymentClientError::Http(_))));
    assert_eq!(server.requests()[path].as_array().map(Vec::len), Some(1));
}

#[tokio::test]
async fn a_refused_argument_sends_nothing() {
    let server: FakeHttp = FakeHttp::start(&json!({})).await;
    let client: OpenPixClient = client(server.port, 10.0);
    for segment in ["", ".", ".."] {
        let error: PaymentClientError = client.get_charge(segment).await.expect_err("refused");
        assert_eq!(
            error.to_string(),
            format!("invalid path segment: '{segment}'")
        );
        assert!(matches!(
            PaymentError::from(error),
            PaymentError::Invalid(_)
        ));
    }
}

#[test]
fn a_body_built_in_rust_is_the_documented_one() {
    let payload: ChargePayload = ChargePayload::new("order-1", 1990)
        .comment("Pedido 1")
        .r#type(ChargeType::Dynamic);
    let dumped: Value = serde_json::to_value(&payload).expect("dumps");
    assert_eq!(dumped["correlationID"], "order-1");
    assert_eq!(dumped["value"], 1990);
    assert_eq!(dumped["comment"], "Pedido 1");
    assert_eq!(dumped["type"], "DYNAMIC");
    assert_eq!(
        ChargeStatus::from_value("COMPLETED"),
        Some(ChargeStatus::Completed)
    );
}
