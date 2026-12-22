//! Contract of the zap-api client, schemas, webhook deliveries and `WebSocket`
//! frames with the Python SDK, recorded by `scripts/python_zap_fixtures.py`.
#![cfg(all(feature = "http", feature = "api"))]

#[path = "http/fake_http.rs"]
mod fake_http;

use std::sync::{Arc, Mutex};

use axum::body::{Body, Bytes, to_bytes};
use axum::http::Request;
use axum::routing::post;
use axum::{Extension, Router};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use tempest_rust_sdk::Validate;
use tempest_rust_sdk::ValidateError;
use tempest_rust_sdk::integrations::messaging::{zap, zap_ws};
use tempest_rust_sdk::retry::RetryPolicy;
use tower::ServiceExt;
use zap::*;

use fake_http::FakeHttp;

fn fixtures() -> Value {
    serde_json::from_str(include_str!("fixtures/zap.json")).expect("fixture")
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().expect(key)
}

fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value[key].as_array().expect(key)
}

fn optional(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn no_retry() -> RetryPolicy {
    RetryPolicy {
        max_attempts: std::num::NonZeroU32::MIN,
        ..RetryPolicy::default()
    }
}

#[test]
fn constants_and_vocabularies_match_python() {
    macro_rules! values {
        ($($name:ty => $key:literal),+ $(,)?) => {
            json!({ $($key: <$name>::MEMBERS.iter().map(|member| member.as_str()).collect::<Vec<&str>>()),+ })
        };
    }
    let data: Value = fixtures();
    assert_eq!(
        values! {
            AcceptedResponseStatus => "AcceptedResponseStatus",
            HistoryMessageDirection => "HistoryMessageDirection",
            SessionStatusResponseStatus => "SessionStatusResponseStatus",
            TypingRequestState => "TypingRequestState",
            ZapWebhookEventEnum => "ZapWebhookEventEnum",
            ZapInboundMediaTypeEnum => "ZapInboundMediaTypeEnum",
            ZapOutboundKindEnum => "ZapOutboundKindEnum",
            ZapJidServerEnum => "ZapJidServerEnum",
            ZapInboundOutcomeEnum => "ZapInboundOutcomeEnum",
            ZapStatusOutcomeEnum => "ZapStatusOutcomeEnum",
            zap_ws::AckFrameEvent => "AckFrameEvent",
            zap_ws::ServerMessageFramePayloadDirection => "ServerMessageFramePayloadDirection",
        },
        data["enums"]
    );
    let mut servers: Vec<&str> = DEFAULT_ACCEPTED_SERVERS
        .iter()
        .map(|s| s.as_str())
        .collect();
    servers.sort_unstable();
    let mut outcomes: Vec<&str> = REPLYABLE_OUTCOMES.iter().map(|o| o.as_str()).collect();
    outcomes.sort_unstable();
    assert_eq!(
        json!({
            "DEFAULT_BASE_URL": DEFAULT_BASE_URL,
            "ZAP_API_KEY_HEADER": ZAP_API_KEY_HEADER,
            "ZAP_WEBHOOK_SIGNATURE_HEADER": ZAP_WEBHOOK_SIGNATURE_HEADER,
            "ZAP_WEBHOOK_SIGNATURE_PREFIX": ZAP_WEBHOOK_SIGNATURE_PREFIX,
            "ZAP_INBOUND_EVENT": ZAP_INBOUND_EVENT,
            "WS_DEFAULT_URL": zap_ws::DEFAULT_URL,
            "DEFAULT_ACCEPTED_SERVERS": servers,
            "REPLYABLE_OUTCOMES": outcomes,
        }),
        data["constants"]
    );
    assert_eq!(ZapInboundMediaTypeEnum::Image, "image");
    assert_eq!(ZapWebhookEventEnum::MessageRead.to_string(), "message.read");
}

#[test]
fn http_client_refuses_what_python_refuses() {
    for case in list(&fixtures(), "http_client_errors") {
        let error = zap_http_client(
            text(case, "base_url"),
            text(case, "api_key"),
            ZapHttpClientOptions {
                timeout: text(case, "timeout").parse().expect("timeout"),
                ..ZapHttpClientOptions::default()
            },
        )
        .expect_err("refused");
        assert_eq!(error.to_string(), text(case, "error"));
    }
}

fn body<T: DeserializeOwned>(call: &Value) -> T {
    serde_json::from_value(call["body"].clone()).expect("body")
}

fn dump<T: Serialize>(result: Result<T, ZapClientError>) -> Value {
    outcome(result.map(|value| serde_json::to_value(value).expect("dumps")))
}

fn raw(result: Result<Bytes, ZapClientError>) -> Value {
    outcome(result.map(
        |bytes| json!({ "bytes": bytes.iter().map(|byte| char::from(*byte)).collect::<String>() }),
    ))
}

fn outcome(result: Result<Value, ZapClientError>) -> Value {
    match result {
        Ok(value) => json!({ "ok": value }),
        Err(ZapClientError::Status(response)) => json!({ "status": response.status }),
        Err(ZapClientError::Decode(_)) => json!({ "decode": true }),
        Err(ZapClientError::InvalidPathSegment(message)) => json!({ "value_error": message }),
        Err(ZapClientError::InvalidBody(ValidateError::Fields(errors))) => {
            json!({ "invalid": errors })
        }
        Err(other) => panic!("unexpected {other:?}"),
    }
}

async fn run_call(client: &ZapClient, call: &Value) -> Value {
    let key: Option<&str> = call.get("key").and_then(Value::as_str);
    let arg: &str = call.get("arg").and_then(Value::as_str).unwrap_or_default();
    let form: &Value = &call["form"];
    let to: String = optional(form, "to").unwrap_or_default();
    let file: Bytes = Bytes::from(optional(form, "file").unwrap_or_default());
    let reply_to: Option<String> = optional(form, "reply_to");
    let caption: Option<String> = optional(form, "caption");
    match text(call, "method") {
        "health" => dump(client.health().await),
        "ready" => dump(client.ready().await),
        "metrics" => raw(client.metrics().await),
        "check_number" => dump(client.check_number(arg).await),
        "get_history" => {
            let limit: Option<u32> = call["limit"]
                .as_u64()
                .map(|limit| u32::try_from(limit).expect("limit"));
            dump(client.get_history(arg, limit).await)
        }
        "get_message_media" => raw(client.get_message_media(arg).await),
        "get_session_qr" => dump(client.get_session_qr().await),
        "get_session_qr_image" => raw(client.get_session_qr_image().await),
        "start_session" => dump(client.start_session().await),
        "get_session_status" => dump(client.get_session_status().await),
        "disconnect_session" => dump(client.disconnect_session().await),
        "react" => dump(client.react(&body(call), key).await),
        "mark_read" => dump(client.mark_read(&body(call)).await),
        "set_typing" => dump(client.set_typing(&body(call)).await),
        "send_text" => dump(client.send_text(&body(call), key).await),
        "send_audio" => dump(client.send_audio(&body(call), key).await),
        "send_audio_base64" => dump(client.send_audio_base64(&body(call), key).await),
        "send_document" => dump(client.send_document(&body(call), key).await),
        "send_document_base64" => dump(client.send_document_base64(&body(call), key).await),
        "send_image" => dump(client.send_image(&body(call), key).await),
        "send_image_base64" => dump(client.send_image_base64(&body(call), key).await),
        "send_video" => dump(client.send_video(&body(call), key).await),
        "send_video_base64" => dump(client.send_video_base64(&body(call), key).await),
        "upload_audio" => {
            let form = UploadAudioForm { to, file, reply_to };
            dump(client.upload_audio(&form, key).await)
        }
        "upload_document" => {
            let form = UploadDocumentForm {
                to,
                file,
                file_name: optional(form, "file_name"),
                reply_to,
            };
            dump(client.upload_document(&form, key).await)
        }
        "upload_image" => {
            let form = UploadImageForm {
                to,
                file,
                caption,
                reply_to,
            };
            dump(client.upload_image(&form, key).await)
        }
        "upload_video" => {
            let form = UploadVideoForm {
                to,
                file,
                caption,
                reply_to,
            };
            dump(client.upload_video(&form, key).await)
        }
        other => panic!("unknown method {other}"),
    }
}

#[tokio::test]
async fn every_client_method_matches_python() {
    let data: Value = fixtures();
    for call in list(&data, "calls") {
        let script: Value = json!({ text(call, "path"): [call["reply"]] });
        let server: FakeHttp = FakeHttp::start(&script).await;
        let http = zap_http_client(
            &format!(" http://127.0.0.1:{} ", server.port),
            &format!(" {} ", text(&data, "api_key")),
            ZapHttpClientOptions {
                retry_policy: Some(no_retry()),
                extra_headers: vec![("x-tenant".to_owned(), "t1".to_owned())],
                ..ZapHttpClientOptions::default()
            },
        )
        .expect("client");
        let client: ZapClient = ZapClient::new(http);
        let found: Value = run_call(&client, call).await;
        assert_eq!(found, call["outcome"], "{call}");
        assert_eq!(server.requests(), call["requests"], "{call}");
    }
}

/// Write out a `{"repeat": [text, times]}`.
fn expand(value: &Value, listed: bool) -> Value {
    let Some(repeat) = value.get("repeat") else {
        return value.clone();
    };
    let piece: &str = repeat[0].as_str().expect("text");
    let times: usize = usize::try_from(repeat[1].as_u64().expect("times")).expect("size");
    if listed && piece == "A" {
        json!(vec![piece; times])
    } else {
        json!(piece.repeat(times))
    }
}

fn validate(schema: &str, input: Value) -> Result<(), ValidateError> {
    macro_rules! json_bodies {
        ($($name:ident),+ $(,)?) => {
            match schema {
                $(stringify!($name) => {
                    return serde_json::from_value::<$name>(input).expect("body").validate();
                })+
                _ => {}
            }
        };
    }
    let to: String = optional(&input, "to").unwrap_or_default();
    let file: Bytes = Bytes::from(optional(&input, "file").unwrap_or_default());
    let reply_to: Option<String> = optional(&input, "replyTo");
    let caption: Option<String> = optional(&input, "caption");
    match schema {
        "UploadAudioForm" => return UploadAudioForm { to, file, reply_to }.validate(),
        "UploadDocumentForm" => {
            return UploadDocumentForm {
                to,
                file,
                file_name: optional(&input, "fileName"),
                reply_to,
            }
            .validate();
        }
        "UploadImageForm" => {
            return UploadImageForm {
                to,
                file,
                caption,
                reply_to,
            }
            .validate();
        }
        "UploadVideoForm" => {
            return UploadVideoForm {
                to,
                file,
                caption,
                reply_to,
            }
            .validate();
        }
        _ => {}
    }
    json_bodies!(
        ReactionRequest,
        ReadRequest,
        TypingRequest,
        SendTextRequest,
        SendAudioRequest,
        SendAudioBase64Request,
        SendDocumentRequest,
        SendDocumentBase64Request,
        SendImageRequest,
        SendImageBase64Request,
        SendVideoRequest,
        SendVideoBase64Request,
    );
    panic!("unknown schema {schema}")
}

fn error_items(result: Result<(), ValidateError>, keys: &[&str]) -> Vec<Value> {
    match result {
        Ok(()) => Vec::new(),
        Err(ValidateError::App(error)) => panic!("unexpected {error}"),
        Err(ValidateError::Fields(errors)) => errors
            .iter()
            .map(|error| {
                let item: Value = serde_json::to_value(error).expect("dumps");
                keys.iter()
                    .map(|key| ((*key).to_owned(), item[*key].clone()))
                    .collect::<Map<String, Value>>()
                    .into()
            })
            .collect(),
    }
}

#[test]
fn request_constraints_match_python() {
    for case in list(&fixtures(), "validations") {
        let schema: &str = text(case, "schema");
        let input: Value = case["input"]
            .as_object()
            .expect("input")
            .iter()
            .map(|(key, value)| (key.clone(), expand(value, schema == "ReadRequest")))
            .collect::<Map<String, Value>>()
            .into();
        assert_eq!(
            json!(error_items(
                validate(schema, input),
                &["type", "loc", "msg", "ctx"]
            )),
            case["errors"],
            "{schema}"
        );
    }
}

#[test]
fn deliveries_are_read_as_python_reads_them() {
    for case in list(&fixtures(), "deliveries") {
        let body: Bytes = Bytes::from(text(case, "body").to_owned());
        let delivery: ZapWebhookDelivery = ZapWebhookDelivery::from_body(body.clone());
        assert_eq!(
            json!({
                "body": case["body"],
                "event_name": delivery.event_name,
                "event": delivery.event(),
                "inbound": delivery.inbound(),
                "from_server": delivery.inbound().and_then(ZapInboundMessage::from_server),
                "status": delivery.status(),
                "payload": delivery.payload,
            }),
            *case
        );
        assert_eq!(delivery.body, body);
        assert_eq!(
            delivery.event().is_none(),
            delivery.content == ZapWebhookContent::Unmodeled
        );
    }
}

fn signed_app(verification: ZapWebhookVerification, seen: &Arc<Mutex<Vec<String>>>) -> Router {
    let seen: Arc<Mutex<Vec<String>>> = Arc::clone(seen);
    Router::new()
        .route(
            "/",
            post(async move |delivery: ZapWebhookDelivery| {
                seen.lock().expect("lock").push(delivery.event_name);
            }),
        )
        .layer(Extension(verification))
}

async fn send(app: &Router, body: &str, signature: Option<&[u8]>) -> (u16, Value) {
    let mut request = Request::post("/");
    if let Some(signature) = signature {
        request = request.header(ZAP_WEBHOOK_SIGNATURE_HEADER, signature);
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::from(body.to_owned())).expect("request"))
        .await
        .expect("response");
    let status: u16 = response.status().as_u16();
    let bytes: Bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn signatures_match_python() {
    let data: Value = fixtures();
    let cases: &Value = &data["signatures"];
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let default: Router = signed_app(
        ZapWebhookVerification::new(text(&data, "secret")).expect("secret"),
        &seen,
    );
    let custom: Router = signed_app(
        ZapWebhookVerification::with_verifier(webhook_verifier("other").expect("verifier"))
            .with_error_message("nope"),
        &seen,
    );
    let mut accepted: usize = 0;
    for request in list(cases, "requests") {
        let app: &Router = if text(request, "path") == "/custom" {
            &custom
        } else {
            &default
        };
        let signature: Option<String> = optional(request, "signature");
        let (status, response) = send(
            app,
            text(cases, "body"),
            signature.as_deref().map(str::as_bytes),
        )
        .await;
        assert_eq!(json!(status), request["status"], "{request}");
        assert_eq!(response, request["response"], "{request}");
        accepted += usize::from(status == 200);
    }
    assert_eq!(
        *seen.lock().expect("lock"),
        vec!["message.sent".to_owned(); accepted]
    );
    for case in list(cases, "config_errors") {
        let error = ZapWebhookVerification::new(text(case, "secret")).expect_err("refused");
        assert_eq!(error.to_string(), text(case, "error"));
    }
}

#[tokio::test]
async fn both_secrets_of_a_rotation_are_accepted() {
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let app: Router = signed_app(
        ZapWebhookVerification::new("new")
            .expect("secret")
            .or_verifier(webhook_verifier("old").expect("verifier")),
        &seen,
    );
    for (secret, expected) in [("new", 200), ("old", 200), ("older", 401)] {
        let digest: String = webhook_verifier(secret).expect("verifier").expected(b"{}");
        let signature: String = format!("{ZAP_WEBHOOK_SIGNATURE_PREFIX}{digest}");
        let (status, _) = send(&app, "{}", Some(signature.as_bytes())).await;
        assert_eq!(status, expected, "{secret}");
    }
}

#[tokio::test]
async fn a_signature_that_is_not_ascii_is_a_401() {
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let app: Router = signed_app(ZapWebhookVerification::new("s").expect("secret"), &seen);
    let (status, _) = send(&app, "{}", Some(b"sha256=\xe9")).await;
    assert_eq!(status, 401);
}

#[tokio::test]
async fn a_route_without_the_verification_is_a_500() {
    let app: Router = Router::new().route("/", post(async |_: ZapWebhookDelivery| ()));
    let (status, _) = send(&app, "{}", None).await;
    assert_eq!(status, 500);
}

#[test]
fn transitions_and_replyability_match_python() {
    let data: Value = fixtures();
    let status = |value: &Value| value.as_str().and_then(AcceptedResponseStatus::from_value);
    for case in list(&data, "transitions") {
        let new: AcceptedResponseStatus = status(&case[1]).expect("status");
        assert_eq!(
            json!(is_forward_transition(status(&case[0]), new)),
            case[2],
            "{case}"
        );
    }
    for case in list(&data, "replyable") {
        let outcome: ZapInboundOutcomeEnum =
            ZapInboundOutcomeEnum::from_value(case[0].as_str().expect("outcome")).expect("outcome");
        let message: ZapInboundMessage = serde_json::from_value(case[1].clone()).expect("message");
        let require_text: bool = case[2].as_bool().expect("flag");
        assert_eq!(
            json!(is_replyable(outcome, &message, require_text)),
            case[3],
            "{case}"
        );
    }
}

#[test]
fn stream_frames_match_python() {
    let data: Value = fixtures();
    for case in list(&data["frames"], "client") {
        let room: String = text(&case["frame"], "room").to_owned();
        let frame: zap_ws::ZapStreamClientFrame = match text(&case["frame"], "action") {
            "subscribe" => zap_ws::ZapStreamClientFrame::Subscribe(zap_ws::SubscribeFrame { room }),
            "unsubscribe" => {
                zap_ws::ZapStreamClientFrame::Unsubscribe(zap_ws::UnsubscribeFrame { room })
            }
            _ => zap_ws::ZapStreamClientFrame::Send(zap_ws::SendFrame {
                room,
                text: text(&case["frame"], "text").to_owned(),
            }),
        };
        assert_eq!(json!(frame.to_json().ok()), case["sent"], "{case}");
        assert_eq!(
            json!(error_items(frame.validate(), &["type", "loc", "msg"])),
            case["errors"],
            "{case}"
        );
    }
    for case in list(&data["frames"], "server") {
        let mut found: Value = json!({ "text": case["text"] });
        match zap_ws::ZapStreamServerFrame::parse(text(case, "text")) {
            Ok(frame) => found["frame"] = json!(frame),
            Err(error @ zap_ws::ZapStreamFrameError::Unknown { .. }) => {
                found["unknown"] = json!(error.to_string());
            }
            Err(zap_ws::ZapStreamFrameError::Invalid(_)) => found["invalid"] = json!(true),
            Err(zap_ws::ZapStreamFrameError::Json(_)) => found["json"] = json!(true),
            Err(other) => panic!("unexpected {other}"),
        }
        assert_eq!(found, *case);
    }
}

#[test]
fn no_debug_shows_a_secret() {
    let options: ZapHttpClientOptions = ZapHttpClientOptions {
        extra_headers: vec![("X-API-Key".to_owned(), "hunter2".to_owned())],
        ..ZapHttpClientOptions::default()
    };
    let headers: zap_ws::SocketHeaders = zap_ws::SocketHeaders {
        x_api_key: "hunter2".to_owned(),
    };
    let http = zap_http_client("http://gateway", "hunter2", options.clone()).expect("client");
    let shown: String = format!(
        "{options:?} {headers:?} {:?} {:?}",
        ZapClient::new(http),
        ZapWebhookVerification::new("hunter2").expect("secret")
    );
    assert!(shown.contains("X-API-Key"));
    assert!(!shown.contains("hunter2"), "{shown}");
}

#[cfg(feature = "settings")]
#[test]
fn settings_kwargs_hide_the_key() {
    use tempest_rust_sdk::settings::ZapHttpKwargs;

    let kwargs: ZapHttpKwargs = ZapHttpKwargs {
        base_url: "http://gateway".to_owned(),
        api_key: "hunter2".to_owned(),
        timeout: 10.0,
    };
    assert!(!format!("{kwargs:?}").contains("hunter2"));
}

#[tokio::test]
async fn an_extra_header_replaces_the_key() {
    let server: FakeHttp = FakeHttp::start(&json!({"/health": []})).await;
    let http = zap_http_client(
        &format!("http://127.0.0.1:{}", server.port),
        "default",
        ZapHttpClientOptions {
            extra_headers: vec![("X-Api-Key".to_owned(), "other".to_owned())],
            ..ZapHttpClientOptions::default()
        },
    )
    .expect("client");
    ZapClient::new(http).health().await.expect("healthy");
    assert_eq!(
        server.requests()["/health"][0]["headers"],
        json!([["x-api-key", "other"]])
    );
}
