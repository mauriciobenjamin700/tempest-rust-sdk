//! Contract tests: webhook signatures, the verification extractor and the
//! signed sender behave as the Python SDK.
//!
//! `tests/fixtures/webhooks.json` is recorded by
//! `scripts/python_webhooks_fixtures.py`: the signature of every supported
//! algorithm and encoding, the constructor refusals, `verify`, the answer
//! of a FastAPI app guarded by `verifier.dependency(...)` to every request
//! (with a fixed clock for the timestamp window), and `WebhookSender`
//! scenarios against the fake HTTP server (`tests/http/fake_http.rs`) with
//! the clock, the sleep and the delivery ids fixed.
#![cfg(any(feature = "api", feature = "http"))]

#[cfg(feature = "http")]
#[path = "http/client.rs"]
mod client;
#[cfg(feature = "http")]
#[path = "http/fake_http.rs"]
mod fake_http;

use std::str::FromStr;

use serde_json::Value;
use tempest_rust_sdk::webhooks::{
    SignatureEncoding, WebhookAlgorithm, WebhookConfigError, WebhookSignatureVerifier,
    WebhookSignatureVerifierOptions,
};

const FIXTURES: &str = include_str!("fixtures/webhooks.json");

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("valid JSON")
}

fn secret() -> String {
    fixtures()["secret"].as_str().expect("secret").to_owned()
}

/// The verifier options of a fixture spec, as Python's keyword arguments.
fn verifier_options(spec: &Value) -> Result<WebhookSignatureVerifierOptions, WebhookConfigError> {
    let mut options: WebhookSignatureVerifierOptions = WebhookSignatureVerifierOptions::default();
    if let Some(encoding) = spec["encoding"].as_str() {
        options.encoding = SignatureEncoding::from_str(encoding)?;
    }
    if let Some(algorithm) = spec["algorithm"].as_str() {
        options.algorithm = WebhookAlgorithm::from_str(algorithm)?;
    }
    if let Some(header_name) = spec["header_name"].as_str() {
        header_name.clone_into(&mut options.header_name);
    }
    if let Some(prefix) = spec["prefix"].as_str() {
        prefix.clone_into(&mut options.prefix);
    }
    Ok(options)
}

/// The `hashlib` names Python accepts and the Rust type does not (D11).
const CLOSED_ALGORITHMS: [&str; 6] = [
    "md5",
    "sha3_256",
    "blake2b",
    "shake_128",
    "sha512_256",
    "whirlpool",
];

#[test]
fn every_signature_matches_python() {
    let fixtures: Value = fixtures();
    let cases: &Vec<Value> = fixtures["expected"].as_array().expect("expected");
    let mut compared: usize = 0;
    for case in cases {
        let algorithm: &str = case["algorithm"].as_str().expect("algorithm");
        let body: &[u8] = case["body"].as_str().expect("body").as_bytes();
        if CLOSED_ALGORITHMS.contains(&algorithm) {
            assert_eq!(
                WebhookAlgorithm::from_str(algorithm),
                Err(WebhookConfigError(format!(
                    "unsupported hashlib algorithm: {algorithm}"
                )))
            );
            continue;
        }
        let verifier: WebhookSignatureVerifier =
            WebhookSignatureVerifier::new(secret(), verifier_options(case).expect("options"))
                .expect("verifier");
        assert_eq!(verifier.options().algorithm.as_str(), algorithm);
        assert_eq!(
            verifier.expected(body),
            case["expected"].as_str().expect("expected"),
            "{case}"
        );
        assert!(verifier.verify(body, &verifier.expected(body)));
        compared += 1;
    }
    assert_eq!(cases.len(), 88);
    assert_eq!(compared, 40);
}

#[test]
fn the_constructor_refuses_what_python_refuses() {
    let fixtures: Value = fixtures();
    let cases: &Vec<Value> = fixtures["constructor"].as_array().expect("constructor");
    for case in cases {
        let outcome: Result<WebhookSignatureVerifier, WebhookConfigError> =
            verifier_options(&case["options"]).and_then(|options| {
                WebhookSignatureVerifier::new(case["secret"].as_str().expect("secret"), options)
            });
        let error: Option<String> = outcome.err().map(|error| error.to_string());
        assert_eq!(error.as_deref(), case["error"].as_str(), "{case}");
    }
    assert_eq!(cases.len(), 10);
}

#[test]
fn verify_matches_every_signature_shape() {
    let fixtures: Value = fixtures();
    let cases: &Vec<Value> = fixtures["verify"].as_array().expect("verify");
    for case in cases {
        let verifier: WebhookSignatureVerifier =
            WebhookSignatureVerifier::new(secret(), verifier_options(case).expect("options"))
                .expect("verifier");
        let verdict: bool = verifier.verify(
            case["body"].as_str().expect("body").as_bytes(),
            case["signature"].as_str().expect("signature"),
        );
        assert_eq!(
            verdict,
            case["expected"].as_bool().expect("expected"),
            "{case}"
        );
    }
    assert_eq!(cases.len(), 13);
}

#[test]
fn a_whitespace_only_secret_in_bytes_is_refused_too() {
    for secret in [&b"\x0b\x0c"[..], b" \r\n"] {
        assert!(
            WebhookSignatureVerifier::new(secret, WebhookSignatureVerifierOptions::default())
                .is_err()
        );
    }
    let debug: String = format!(
        "{:?}",
        WebhookSignatureVerifier::new("whsec_x", WebhookSignatureVerifierOptions::default())
            .expect("verifier")
    );
    assert!(!debug.contains("whsec_x"));
}

#[cfg(feature = "api")]
mod extractor {
    use std::sync::Arc;

    use axum::body::Body;
    use axum::http::{HeaderValue, Request, StatusCode};
    use axum::response::Response;
    use axum::routing::post;
    use axum::{Extension, Json, Router};
    use serde_json::{Value, json};
    use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
    use tempest_rust_sdk::webhooks::{
        SignatureEncoding, VerifiedWebhook, WebhookAlgorithm, WebhookSignatureVerifier,
        WebhookSignatureVerifierOptions, WebhookVerification, WebhookVerificationOptions,
    };
    use tower::ServiceExt;

    use super::{fixtures, secret};

    /// The Python case that answers `500`: `hmac.compare_digest` raises
    /// on a non-ASCII signature (D11).
    const NON_ASCII_SIGNATURE: &str = "assinatura-\u{e9}";

    async fn received(VerifiedWebhook(body): VerifiedWebhook) -> Json<Value> {
        Json(json!({"received": String::from_utf8_lossy(&body)}))
    }

    fn verifier(options: WebhookSignatureVerifierOptions) -> WebhookSignatureVerifier {
        WebhookSignatureVerifier::new(secret(), options).expect("verifier")
    }

    /// `build_app` of the Python script, with the clock at `now`.
    fn app(now: f64) -> Router {
        let clock = Arc::new(move || now);
        let plain: WebhookSignatureVerifier = verifier(WebhookSignatureVerifierOptions::default());
        let prefixed: WebhookSignatureVerifier = verifier(WebhookSignatureVerifierOptions {
            header_name: "X-Hub-Signature-256".to_owned(),
            prefix: "sha256=".to_owned(),
            ..WebhookSignatureVerifierOptions::default()
        });
        let b64: WebhookSignatureVerifier = verifier(WebhookSignatureVerifierOptions {
            algorithm: WebhookAlgorithm::Sha512,
            encoding: SignatureEncoding::Base64,
            header_name: "Webhook-Signature".to_owned(),
            ..WebhookSignatureVerifierOptions::default()
        });
        let base: WebhookVerificationOptions = WebhookVerificationOptions {
            clock,
            ..WebhookVerificationOptions::default()
        };
        let guarded: [(&str, WebhookVerification); 5] = [
            (
                "/plain",
                WebhookVerification::new(plain.clone(), base.clone()),
            ),
            (
                "/prefixed",
                WebhookVerification::new(prefixed, base.clone()),
            ),
            (
                "/fresh",
                WebhookVerification::new(
                    plain.clone(),
                    WebhookVerificationOptions {
                        timestamp_header: Some("X-Webhook-Timestamp".to_owned()),
                        ..base.clone()
                    },
                ),
            ),
            (
                "/tight",
                WebhookVerification::new(
                    plain,
                    WebhookVerificationOptions {
                        error_message: "Assinatura inválida".to_owned(),
                        timestamp_header: Some("X-Ts".to_owned()),
                        max_age_seconds: 0,
                        ..base.clone()
                    },
                ),
            ),
            ("/b64", WebhookVerification::new(b64, base)),
        ];
        let mut router: Router = Router::new();
        for (path, verification) in guarded {
            router = router.route(path, post(received).layer(Extension(verification)));
        }
        register_exception_handlers(router, ExceptionHandlerOptions::default())
    }

    #[tokio::test]
    async fn every_request_gets_the_python_answer() {
        let fixtures: Value = fixtures();
        let now: f64 = fixtures["now"].as_f64().expect("now");
        let cases: &Vec<Value> = fixtures["requests"].as_array().expect("requests");
        let mut deviations: usize = 0;
        for case in cases {
            let mut request = Request::post(case["path"].as_str().expect("path"));
            for pair in case["headers"].as_array().expect("headers") {
                let value: &str = pair[1].as_str().expect("value");
                request = request.header(
                    pair[0].as_str().expect("name"),
                    HeaderValue::from_bytes(value.as_bytes()).expect("header value"),
                );
            }
            let request: Request<Body> = request
                .body(Body::from(case["body"].as_str().expect("body").to_owned()))
                .expect("request");
            let response: Response = app(now).oneshot(request).await.expect("infallible");
            let status: StatusCode = response.status();
            let content_type: Option<String> = response
                .headers()
                .get("content-type")
                .map(|value| value.to_str().expect("ascii").to_owned());
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("body");
            let text: String = String::from_utf8(bytes.to_vec()).expect("utf-8");
            if case["headers"][0][1] == NON_ASCII_SIGNATURE {
                assert_eq!(case["status"], 500);
                assert_eq!(status, StatusCode::UNAUTHORIZED);
                assert_eq!(
                    text,
                    r#"{"detail":"Invalid webhook signature","code":"UNAUTHORIZED","details":{}}"#
                );
                deviations += 1;
                continue;
            }
            assert_eq!(status.as_u16(), case["status"], "{case}");
            assert_eq!(
                content_type.as_deref(),
                case["content_type"].as_str(),
                "{case}"
            );
            assert_eq!(text, case["response"].as_str().expect("response"), "{case}");
        }
        assert_eq!(cases.len(), 60);
        assert_eq!(deviations, 1);
    }

    #[tokio::test]
    async fn without_the_extension_the_request_fails_with_500() {
        let app: Router = register_exception_handlers(
            Router::new().route("/hook", post(received)),
            ExceptionHandlerOptions::default(),
        );
        let response: Response = app
            .oneshot(Request::post("/hook").body(Body::empty()).expect("request"))
            .await
            .expect("infallible");
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[tokio::test]
    async fn the_body_limit_of_the_router_applies() {
        let verification: WebhookVerification = WebhookVerification::new(
            verifier(WebhookSignatureVerifierOptions::default()),
            WebhookVerificationOptions::default(),
        );
        let app: Router = Router::new()
            .route("/hook", post(received))
            .layer(Extension(verification))
            .layer(axum::extract::DefaultBodyLimit::max(4));
        let response: Response = app
            .oneshot(
                Request::post("/hook")
                    .header("X-Signature", "x")
                    .body(Body::from("12345"))
                    .expect("request"),
            )
            .await
            .expect("infallible");
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    }
}

#[cfg(feature = "http")]
mod sender {
    use std::net::IpAddr;
    use std::sync::Arc;

    use serde_json::{Value, json};
    use tempest_rust_sdk::http_client::Resolver;
    use tempest_rust_sdk::webhooks::{
        WebhookDelivery, WebhookSendOptions, WebhookSender, WebhookSenderOptions,
        WebhookSignatureVerifier,
    };

    use super::{fixtures, secret, verifier_options};
    use crate::client::{FakeTime, fill};
    use crate::fake_http::{FakeHttp, closed_port};

    /// The scenario where the Rust sender differs on purpose (D11).
    const DEVIATION: &str = "extra_headers_in_another_case_are_sent_too";

    fn options(spec: &Value, now: f64, time: &FakeTime) -> WebhookSenderOptions {
        let mut options: WebhookSenderOptions = WebhookSenderOptions {
            allow_private_networks: true,
            clock: Arc::new(move || now),
            sleep: time.sleep(),
            ..WebhookSenderOptions::default()
        };
        if spec.get("signer").is_some() {
            options.signer = Some(
                WebhookSignatureVerifier::new(
                    secret(),
                    verifier_options(&spec["signer"]).expect("signer"),
                )
                .expect("verifier"),
            );
        }
        if let Some(attempts) = spec["max_attempts"].as_u64() {
            options.max_attempts = u32::try_from(attempts).expect("u32");
        }
        if let Some(base) = spec["backoff_base"].as_f64() {
            options.backoff_base = base;
        }
        if let Some(timeout) = spec["timeout"].as_f64() {
            options.timeout = timeout;
        }
        for (key, field) in [
            ("event_header", &mut options.event_header),
            ("id_header", &mut options.id_header),
            ("timestamp_header", &mut options.timestamp_header),
        ] {
            if let Some(value) = spec[key].as_str() {
                value.clone_into(field);
            }
        }
        options
    }

    /// The class of an error string, as the contract compares it: the
    /// transport messages are each library's own.
    fn error_class(error: &Value) -> Value {
        let Some(text) = error.as_str() else {
            return Value::Null;
        };
        match text.split_once(": ") {
            Some(("RemoteProtocolError", _)) => json!("TransportError"),
            Some((class, _)) if !text.starts_with("HTTP ") => json!(class),
            _ => json!(text),
        }
    }

    struct Run {
        results: Vec<Value>,
        sleeps: Vec<f64>,
        requests: Value,
    }

    async fn run(scenario: &Value) -> Run {
        let fixtures: Value = fixtures();
        let server: FakeHttp = FakeHttp::start(&scenario["script"]).await;
        let base: String = format!("http://127.0.0.1:{}", server.port);
        let closed: String = format!("http://127.0.0.1:{}", closed_port().await);
        let urls =
            std::collections::BTreeMap::from([("base", base.clone()), ("closed", closed.clone())]);
        let time: FakeTime = FakeTime::default();
        let sender: WebhookSender = WebhookSender::new(options(
            &scenario["options"],
            fixtures["now"].as_f64().expect("now"),
            &time,
        ))
        .expect("sender");
        let deliveries: Vec<WebhookDelivery> = if let Some(send) = scenario.get("send") {
            let headers: Vec<(String, String)> = send["headers"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|pair| {
                    (
                        pair[0].as_str().expect("name").to_owned(),
                        pair[1].as_str().expect("value").to_owned(),
                    )
                })
                .collect();
            vec![
                sender
                    .send(
                        &fill(send["url"].as_str().expect("url"), &urls),
                        send["event"].as_str().expect("event"),
                        &send["payload"],
                        WebhookSendOptions { headers },
                    )
                    .await,
            ]
        } else {
            let many: &Value = &scenario["send_many"];
            let deliveries: Vec<(String, Value)> = many["deliveries"]
                .as_array()
                .expect("deliveries")
                .iter()
                .map(|pair| (fill(pair[0].as_str().expect("url"), &urls), pair[1].clone()))
                .collect();
            sender
                .send_many(deliveries, many["event"].as_str().expect("event"))
                .await
        };
        let mut requests: String = server.requests().to_string();
        let mut results: Vec<Value> = Vec::new();
        for (index, delivery) in deliveries.into_iter().enumerate() {
            assert_eq!(delivery.delivery_id.len(), 32);
            assert!(
                delivery
                    .delivery_id
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
            );
            let counter: String = format!("{:032x}", index + 1);
            requests = requests.replace(&delivery.delivery_id, &counter);
            results.push(json!({
                "url": delivery.url.replace(&base, "{base}").replace(&closed, "{closed}"),
                "event": delivery.event,
                "delivered": delivery.delivered,
                "status_code": delivery.status_code,
                "attempts": delivery.attempts,
                "delivery_id": counter,
                "error": error_class(&json!(delivery.error)),
            }));
        }
        Run {
            results,
            sleeps: time.take_sleeps(),
            requests: serde_json::from_str(&requests).expect("json"),
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn every_sender_scenario_matches_python() {
        let fixtures: Value = fixtures();
        let scenarios: &Vec<Value> = fixtures["sender"].as_array().expect("sender");
        for scenario in scenarios {
            let name: &str = scenario["name"].as_str().expect("name");
            if name == DEVIATION {
                continue;
            }
            let run: Run = run(scenario).await;
            let expected: Vec<Value> = scenario["results"]
                .as_array()
                .expect("results")
                .iter()
                .map(|result| {
                    let mut result: Value = result.clone();
                    result["error"] = error_class(&result["error"]);
                    result
                })
                .collect();
            assert_eq!(run.results, expected, "{name}: results");
            assert_eq!(json!(run.sleeps), scenario["sleeps"], "{name}: sleeps");
            assert_eq!(run.requests, scenario["requests"], "{name}: requests");
        }
        assert_eq!(scenarios.len(), 14);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_extra_header_cannot_spoof_the_senders_own() {
        let fixtures: Value = fixtures();
        let scenario: &Value = fixtures["sender"]
            .as_array()
            .expect("sender")
            .iter()
            .find(|scenario| scenario["name"] == DEVIATION)
            .expect("scenario");
        let python: &Value = &scenario["requests"]["/hook"][0]["headers"];
        assert!(
            python
                .as_array()
                .expect("headers")
                .contains(&json!(["x-webhook-event", "spoofed"]))
        );
        let run: Run = run(scenario).await;
        let signature: String =
            WebhookSignatureVerifier::new(secret(), verifier_options(&json!({})).expect("options"))
                .expect("verifier")
                .expected(b"{}");
        assert_eq!(
            run.requests["/hook"][0]["headers"],
            json!([
                ["content-length", "2"],
                ["content-type", "application/json"],
                ["x-signature", signature],
                ["x-webhook-event", "real"],
                ["x-webhook-id", "00000000000000000000000000000001"],
                ["x-webhook-timestamp", "1700000000"],
            ])
        );
    }

    fn private_resolver() -> Resolver {
        Arc::new(|_host: String| {
            Box::pin(async move { Ok(vec!["127.0.0.1".parse::<IpAddr>().expect("address")]) })
        })
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_egress_guard_refuses_a_private_subscriber() {
        let server: FakeHttp = FakeHttp::start(&json!({})).await;
        let sender: WebhookSender = WebhookSender::new(WebhookSenderOptions {
            resolver: private_resolver(),
            sleep: FakeTime::default().sleep(),
            ..WebhookSenderOptions::default()
        })
        .expect("sender");
        let literal: WebhookDelivery = sender
            .send(
                &format!("http://127.0.0.1:{}/hook", server.port),
                "e",
                &json!({}),
                WebhookSendOptions::default(),
            )
            .await;
        assert!(!literal.delivered);
        assert_eq!(literal.attempts, 0);
        assert_eq!(
            literal.error.as_deref(),
            Some(
                format!(
                    "destination not allowed: http://127.0.0.1:{}/hook",
                    server.port
                )
                .as_str()
            )
        );
        let named: WebhookDelivery = sender
            .send(
                &format!("http://internal.test:{}/hook", server.port),
                "e",
                &json!({}),
                WebhookSendOptions::default(),
            )
            .await;
        assert!(!named.delivered);
        assert_eq!(named.attempts, 1);
        assert_eq!(
            named.error.as_deref(),
            Some("destination not allowed: internal.test")
        );
        let scheme: WebhookDelivery = sender
            .send(
                "file:///etc/passwd",
                "e",
                &json!({}),
                WebhookSendOptions::default(),
            )
            .await;
        assert_eq!(scheme.attempts, 0);
        assert_eq!(server.requests(), json!({}));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_invalid_extra_header_fails_before_any_attempt() {
        let server: FakeHttp = FakeHttp::start(&json!({})).await;
        let sender: WebhookSender = WebhookSender::new(WebhookSenderOptions {
            allow_private_networks: true,
            ..WebhookSenderOptions::default()
        })
        .expect("sender");
        let delivery: WebhookDelivery = sender
            .send(
                &format!("http://127.0.0.1:{}/hook", server.port),
                "e",
                &json!({}),
                WebhookSendOptions {
                    headers: vec![("X-Note".to_owned(), "a\nb".to_owned())],
                },
            )
            .await;
        assert_eq!(delivery.attempts, 0);
        assert_eq!(
            delivery.error.as_deref(),
            Some("InvalidHeader: invalid value for header \"X-Note\"")
        );
        assert_eq!(server.requests(), json!({}));
    }
}
