//! Contract tests: the handwritten Mercado Pago module matches Python
//! v1.0.0.
//!
//! `tests/fixtures/mercado_pago.json` is recorded by
//! `scripts/python_mercado_pago_fixtures.py`.

#![cfg(all(feature = "mercado-pago", feature = "api"))]

use std::sync::Arc;

use axum::body::{Body, Bytes, to_bytes};
use axum::extract::Request;
use axum::http::HeaderValue;
use axum::response::Response;
use axum::routing::post;
use axum::{Extension, Json, Router};
use serde_json::{Value, json};
use tempest_rust_sdk::decimal::Decimal;
use tempest_rust_sdk::integrations::payment::mercado_pago::{
    DEFAULT_BASE_URL, DEFAULT_SIGNATURE_VERSIONS, DEFAULT_TOLERANCE_SECONDS,
    MERCADO_PAGO_DATA_ID_QUERY, MERCADO_PAGO_REQUEST_ID_HEADER, MERCADO_PAGO_SIGNATURE_HEADER,
    MercadoPagoEventEnum, MercadoPagoMoneyError, MercadoPagoWebhookEvent,
    MercadoPagoWebhookVerification, MercadoPagoWebhookVerificationOptions, SignatureHeader,
    SignedIds, VerifySignatureOptions, build_manifest, format_amount, from_cents,
    parse_notification, parse_signature_header, sign_manifest, to_cents, verify_signature,
};
use tower::ServiceExt;

const FIXTURES: &str = include_str!("fixtures/mercado_pago.json");
const SECRET: &str = "mp-webhook-fixture";
const NOW: f64 = 1_742_505_638.0;

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

fn text(value: &Value) -> &str {
    value.as_str().expect("string")
}

fn list(value: &Value) -> &Vec<Value> {
    value.as_array().expect("array")
}

fn texts(value: &Value) -> Vec<String> {
    list(value)
        .iter()
        .map(|item| text(item).to_owned())
        .collect()
}

fn latin1(value: &Value) -> Vec<u8> {
    text(value)
        .chars()
        .map(|character| u8::try_from(u32::from(character)).expect("Latin-1"))
        .collect()
}

#[test]
fn constants_match_python() {
    assert_eq!(
        json!({
            "base_url": DEFAULT_BASE_URL,
            "signature_header": MERCADO_PAGO_SIGNATURE_HEADER,
            "request_id_header": MERCADO_PAGO_REQUEST_ID_HEADER,
            "data_id_query": MERCADO_PAGO_DATA_ID_QUERY,
            "versions": DEFAULT_SIGNATURE_VERSIONS,
            "tolerance_seconds": DEFAULT_TOLERANCE_SECONDS,
        }),
        fixtures()["constants"]
    );
    assert_eq!(json!(MercadoPagoEventEnum::MEMBERS), fixtures()["events"]);
}

fn assert_money<T: Into<Value>>(
    result: Result<T, MercadoPagoMoneyError>,
    expected: &Value,
    case: &Value,
) {
    match result {
        Ok(value) => assert_eq!(value.into(), *expected, "{case}"),
        Err(MercadoPagoMoneyError::Invalid(_)) => {
            assert_eq!(expected["error"], "InvalidOperation", "{case}");
        }
        Err(error) => {
            assert_eq!(expected["error"], "ValueError", "{case}");
            assert_eq!(error.to_string(), text(&expected["message"]), "{case}");
        }
    }
}

#[test]
fn money_matches_python() {
    let fixture: Value = fixtures();
    for case in list(&fixture["money"]["to_cents"]) {
        let amount: &Value = &case[1];
        let cents: Result<i64, MercadoPagoMoneyError> = match text(&case[0]) {
            "float" => to_cents(amount.as_f64().unwrap_or(f64::NAN)),
            "int" => to_cents(amount.as_i64().expect("integer")),
            "str" => to_cents(text(amount)),
            "Decimal" => to_cents(text(amount).parse::<Decimal>().expect("decimal")),
            other => panic!("unknown type {other}"),
        };
        assert_money(cents, &case[2], case);
    }
    for case in list(&fixture["money"]["from_cents"]) {
        let cents: i64 = case[0].as_i64().expect("integer");
        assert_money(
            from_cents(cents).map(|value| value.to_string()),
            &case[1],
            case,
        );
        assert_money(format_amount(cents), &case[2], case);
    }
}

#[test]
fn money_never_rounds_where_python_does() {
    let amounts: &Value = &fixtures()["differs"]["amounts"];
    assert_eq!(amounts[0], json!(["1_000", 100_000]));
    assert!(matches!(
        to_cents("1_000"),
        Err(MercadoPagoMoneyError::Invalid(_))
    ));
    assert!(matches!(
        to_cents(text(&amounts[1][0])),
        Err(MercadoPagoMoneyError::FractionOfCent(_))
    ));
    assert_eq!(amounts[2][1], 1990);
    assert!(matches!(
        to_cents(text(&amounts[2][0])),
        Err(MercadoPagoMoneyError::FractionOfCent(_))
    ));
    for huge in [text(&amounts[3][0]), "92233720368547758.08"] {
        assert_eq!(to_cents(huge), Err(MercadoPagoMoneyError::OutOfRange));
    }
    for (never, message) in [("Infinity", "finite"), ("x", "valid decimal")] {
        let error: String = to_cents(never).expect_err("refused").to_string();
        assert!(error.contains(message), "{error}");
    }
}

#[test]
fn signature_headers_match_python() {
    for case in list(&fixtures()["headers"]) {
        let parsed: SignatureHeader = parse_signature_header(text(&case[0]));
        assert_eq!(parsed.timestamp, text(&case[1]), "{case}");
        assert_eq!(json!(parsed.hashes), case[2], "{case}");
        let digest: &str = parsed
            .digest(&DEFAULT_SIGNATURE_VERSIONS)
            .unwrap_or_default();
        assert_eq!(digest, text(&case[3]), "{case}");
        let preferred: &str = parsed.digest(&["V2", "v1"]).unwrap_or_default();
        assert_eq!(preferred, text(&case[4]), "{case}");
    }
}

#[test]
fn manifests_match_python() {
    for case in list(&fixtures()["manifests"]) {
        let ids: SignedIds<'_> = SignedIds {
            data_id: text(&case[0]),
            request_id: text(&case[1]),
        };
        assert_eq!(build_manifest(ids, "1742505638"), text(&case[2]));
        let digest: String = sign_manifest(SECRET, ids, "1742505638").expect("secret");
        assert_eq!(digest, text(&case[3]), "{case}");
    }
    assert!(sign_manifest(" ", SignedIds::default(), "1").is_err());
}

#[test]
fn verdicts_match_python() {
    for case in list(&fixtures()["verified"]) {
        let ids: SignedIds<'_> = SignedIds {
            data_id: text(&case[2]),
            request_id: text(&case[3]),
        };
        let options: VerifySignatureOptions = VerifySignatureOptions {
            versions: texts(&case[4]),
            tolerance_seconds: case[5].as_f64(),
            now: case[6].as_f64(),
        };
        let verdict: bool = verify_signature(text(&case[0]), text(&case[1]), ids, &options);
        assert_eq!(json!(verdict), case[7], "{case}");
    }
}

#[test]
fn a_window_that_is_not_a_number_refuses() {
    let ids: SignedIds<'_> = SignedIds::default();
    let digest: String = sign_manifest(SECRET, ids, "1742505638").expect("secret");
    let header: String = format!("ts=1742505638,v1={digest}");
    let options = |tolerance: f64, now: f64| VerifySignatureOptions {
        tolerance_seconds: Some(tolerance),
        now: Some(now),
        ..VerifySignatureOptions::default()
    };
    assert!(verify_signature(SECRET, &header, ids, &options(1.0, NOW)));
    for (tolerance, now) in [(f64::NAN, NOW), (300.0, f64::NAN), (300.0, f64::INFINITY)] {
        assert!(!verify_signature(
            SECRET,
            &header,
            ids,
            &options(tolerance, now)
        ));
    }
    let real_clock: VerifySignatureOptions = VerifySignatureOptions::default();
    assert!(!verify_signature(SECRET, &header, ids, &real_clock));
}

fn verification(secret: &str, options: &Value) -> MercadoPagoWebhookVerification {
    let mut settings: MercadoPagoWebhookVerificationOptions =
        MercadoPagoWebhookVerificationOptions {
            clock: Arc::new(|| NOW),
            ..MercadoPagoWebhookVerificationOptions::default()
        };
    for (name, value) in options.as_object().expect("options") {
        match name.as_str() {
            "tolerance_seconds" => settings.tolerance_seconds = value.as_f64(),
            "versions" => settings.versions = texts(value),
            "error_message" => text(value).clone_into(&mut settings.error_message),
            other => panic!("unknown option {other}"),
        }
    }
    MercadoPagoWebhookVerification::new(secret, settings)
}

fn webhook_route() -> Router {
    Router::new().route(
        "/webhooks/mercado-pago",
        post(|event: MercadoPagoWebhookEvent| async move {
            let body: String = event.body.iter().copied().map(char::from).collect();
            Json(json!({
                "topic": event.topic,
                "event": event.event,
                "data_id": event.data_id,
                "payload": event.payload,
                "body": body,
            }))
        }),
    )
}

async fn answer(app: Router, request: Request) -> (u16, Value) {
    let response: Response = app.oneshot(request).await.expect("response");
    let status: u16 = response.status().as_u16();
    let body: Bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (status, serde_json::from_slice(&body).expect("JSON"))
}

async fn deliver(case: &Value) -> (u16, Value) {
    let uri: String = format!("/webhooks/mercado-pago?{}", text(&case[2]));
    let mut request = Request::post(uri);
    for header in list(&case[3]) {
        let value: HeaderValue = HeaderValue::from_bytes(&latin1(&header[1])).expect("header");
        request = request.header(text(&header[0]), value);
    }
    let request: Request = request.body(Body::from(latin1(&case[4]))).expect("request");
    let app: Router = webhook_route().layer(Extension(verification(text(&case[0]), &case[1])));
    answer(app, request).await
}

#[tokio::test]
async fn deliveries_match_python() {
    for case in list(&fixtures()["deliveries"]) {
        let (status, body) = deliver(case).await;
        assert_eq!(json!(status), case[5], "{case}");
        assert_eq!(body, case[6], "{case}");
    }
}

#[tokio::test]
async fn a_captured_signature_cannot_name_an_id_nobody_signed() {
    let fixture: Value = fixtures();
    for case in list(&fixture["differs"]["captured"]) {
        assert_eq!(case[5], 200, "Python lets it in");
        let (status, body) = deliver(case).await;
        assert_eq!(status, 401, "{case}");
        assert_eq!(body["detail"], "Invalid Mercado Pago webhook signature");
    }
    let kelvin: SignedIds<'_> = SignedIds {
        data_id: "ORD01\u{212a}",
        request_id: "",
    };
    assert_eq!(
        build_manifest(kelvin, "1"),
        text(&fixture["differs"]["kelvin_manifest"])
    );
}

#[test]
fn what_python_accepts_or_raises_is_refused_here() {
    let fixture: Value = fixtures();
    let cases: &Vec<Value> = list(&fixture["differs"]["verified"]);
    let outcomes: Vec<&Value> = cases.iter().map(|case| &case[2]).collect();
    assert_eq!(
        json!(outcomes),
        json!([true, "ValueError", false, "OverflowError", "ValueError"])
    );
    let ids: SignedIds<'_> = SignedIds {
        data_id: "ORD01M7B5HWREYRJCAPJ61QTF1SRW",
        request_id: "bb56a2f1-6aae-46ac-982e-9dcd3581d08e",
    };
    let options: VerifySignatureOptions = VerifySignatureOptions {
        now: Some(NOW),
        ..VerifySignatureOptions::default()
    };
    for case in cases {
        assert!(
            !verify_signature(text(&case[0]), text(&case[1]), ids, &options),
            "{case}"
        );
    }
}

#[tokio::test]
async fn a_body_only_python_decodes_keeps_the_query_topic() {
    for case in list(&fixtures()["differs"]["bodies"]) {
        let (status, body) = deliver(case).await;
        assert_eq!((status, &case[5]), (200, &json!(200)));
        assert_eq!(case[6]["topic"], "payment");
        assert_eq!(body["topic"], "order");
        assert_eq!(body["payload"], json!({}));
        assert_eq!(body["body"], case[6]["body"]);
    }
}

#[tokio::test]
async fn the_signature_is_checked_before_the_body_is_read() {
    let body: Body = Body::from(vec![b'x'; 3 * 1024 * 1024]);
    let request: Request = Request::post("/webhooks/mercado-pago")
        .body(body)
        .expect("request");
    let app: Router = webhook_route().layer(Extension(verification(SECRET, &json!({}))));
    assert_eq!(answer(app, request).await.0, 401);
}

#[tokio::test]
async fn a_route_without_the_verification_never_opens() {
    let request: Request = Request::post("/webhooks/mercado-pago")
        .body(Body::empty())
        .expect("request");
    assert_eq!(answer(webhook_route(), request).await.0, 500);
}

#[test]
fn debug_shows_no_secret_digest_or_payload() {
    let guard: MercadoPagoWebhookVerification = verification("s3cr3t-value", &json!({}));
    assert!(!format!("{guard:?}").contains("s3cr3t-value"));
    let header: SignatureHeader = parse_signature_header("ts=1,v1=d1g3st");
    let shown: String = format!("{header:?}");
    assert!(shown.contains("v1") && !shown.contains("d1g3st"), "{shown}");
    let event: MercadoPagoWebhookEvent = parse_notification(
        " 42 ",
        "payment",
        Bytes::from_static(br#"{"payer":"ana@example.com"}"#),
    );
    assert_eq!(event.data_id, "42");
    assert!(!format!("{event:?}").contains("ana@"));
}

#[cfg(feature = "settings")]
#[test]
fn the_settings_feed_the_client_and_the_verification() {
    use tempest_rust_sdk::http_client::HttpClient;
    use tempest_rust_sdk::settings::{
        BaseAppSettings, MERCADO_PAGO_DEFAULT_BASE_URL, MercadoPagoSettings, SettingsSources,
    };

    assert_eq!(MERCADO_PAGO_DEFAULT_BASE_URL, DEFAULT_BASE_URL);
    let settings: MercadoPagoSettings = MercadoPagoSettings::load_from(
        SettingsSources::new()
            .with_env("MERCADOPAGO_ACCESS_TOKEN", "tok")
            .with_env("MERCADOPAGO_WEBHOOK_SECRET", SECRET),
    )
    .expect("settings");
    let kwargs = settings.mercado_pago_kwargs();
    assert_eq!(kwargs.base_url, DEFAULT_BASE_URL);
    assert_eq!(kwargs.default_headers["Authorization"], "Bearer tok");
    assert!(HttpClient::new(kwargs.into()).is_ok());
    let guard: MercadoPagoWebhookVerification = verification(
        settings.mercadopago_webhook_secret.get_secret_value(),
        &json!({}),
    );
    let ids: SignedIds<'_> = SignedIds::default();
    let digest: String = sign_manifest(SECRET, ids, "1742505638").expect("secret");
    assert!(
        guard
            .verify(&format!("ts=1742505638,v1={digest}"), ids)
            .is_ok()
    );
    assert!(guard.verify("", ids).is_err());
}
