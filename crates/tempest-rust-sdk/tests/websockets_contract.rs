//! Contract tests: `make_websocket_router`, the hub, the heartbeat and
//! `make_jwt_bearer_resolver` speak the protocol of Python's
//! `tempest_fastapi_sdk.websockets`.
//!
//! `tests/fixtures/websockets.json` is recorded by
//! `scripts/python_websockets_fixtures.py`: scripted sessions against a
//! FastAPI app served by `TestClient`, with the negotiated subprotocol and
//! every frame or close code the client saw. Here the same scripts run
//! against an axum server on a loopback port, with a `tokio-tungstenite`
//! client. The heartbeat scenarios run on the real clock with a one-second
//! beat (Python's script releases each beat with a `tick`): the close is
//! decided at the beat's scheduled instant, so timer jitter does not move
//! it.

#![cfg(all(feature = "websocket", feature = "auth"))]

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::ws::{Message, Utf8Bytes};
use futures_util::{SinkExt, StreamExt};
use indexmap::IndexMap;
use serde_json::{Map, Value, json};
use tempest_rust_sdk::auth::{JwtOptions, JwtUtils};
use tempest_rust_sdk::websockets::{
    HEARTBEAT_TIMEOUT_CODE, JwtBearerResolverOptions, LiveSocket, WebSocketConnection,
    WebSocketHub, WebSocketHubOptions, WebSocketRouterOptions, WsEnvelope,
    make_jwt_bearer_resolver, make_websocket_router,
};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::Message as ClientMessage;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use uuid::Uuid;

const FIXTURES: &str = include_str!("fixtures/websockets.json");

type Client = WebSocketStream<MaybeTlsStream<TcpStream>>;

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

fn envelope(kind: &str, data: &Value) -> WsEnvelope {
    WsEnvelope::with_data(kind, data.as_object().cloned().unwrap_or_default())
}

async fn handler(mut socket: LiveSocket, connection: WebSocketConnection, hub: WebSocketHub) {
    while let Some(message) = socket.recv().await {
        let Message::Text(text) = message else {
            continue;
        };
        let Ok(command) = serde_json::from_str::<Value>(text.as_str()) else {
            let _ = socket
                .send_json(&envelope("error", &json!({"text": text.as_str()})))
                .await;
            continue;
        };
        let reply: WsEnvelope = match command.get("action").and_then(Value::as_str) {
            Some("echo") => envelope("echo", &json!({"text": command.get("text")})),
            Some("whoami") => envelope("whoami", &json!({"user": connection.user_id.to_string()})),
            Some("subscribe") => {
                let topic: &str = command["topic"].as_str().expect("topic");
                hub.subscribe(connection.connection_id, topic);
                envelope("subscribed", &json!({"topic": topic}))
            }
            Some("unsubscribe") => {
                let topic: &str = command["topic"].as_str().expect("topic");
                hub.unsubscribe(connection.connection_id, topic);
                envelope("unsubscribed", &json!({"topic": topic}))
            }
            Some("publish") => {
                let count: usize = hub
                    .broadcast(
                        &envelope("published", &json!({"text": command.get("text")})),
                        command.get("topic").and_then(Value::as_str),
                    )
                    .await;
                envelope("delivered", &json!({"count": count}))
            }
            Some("send_to") => {
                let user: Uuid = command["user"]
                    .as_str()
                    .expect("user")
                    .parse()
                    .expect("uuid");
                let from: Value = json!({"from": connection.user_id.to_string()});
                let count: usize = hub.send_to(user, &envelope("direct", &from)).await;
                envelope("delivered", &json!({"count": count}))
            }
            Some("send_many") => {
                let envelopes: IndexMap<Uuid, WsEnvelope> = command["users"]
                    .as_array()
                    .expect("users")
                    .iter()
                    .map(|user| {
                        let user: &str = user.as_str().expect("user");
                        (
                            user.parse().expect("uuid"),
                            envelope("personal", &json!({"for": user})),
                        )
                    })
                    .collect();
                let count: usize = hub.send_many(&envelopes).await;
                envelope("delivered", &json!({"count": count}))
            }
            Some("stats") => {
                let mut online: Vec<String> =
                    hub.online_users().iter().map(ToString::to_string).collect();
                online.sort();
                let topic: &str = command.get("topic").and_then(Value::as_str).unwrap_or("t");
                envelope(
                    "stats",
                    &json!({
                        "connections": hub.connection_count(),
                        "online": online,
                        "topic": hub.topic_count(topic),
                    }),
                )
            }
            Some("close") => {
                let _ = socket.close(4000, "done").await;
                return;
            }
            Some("bye") => return,
            _ => envelope("unknown", &json!({})),
        };
        let _ = socket.send_json(&reply).await;
    }
}

async fn serve(scenario: &Value, settings: &Value, secret: &str) -> String {
    let max_per_user: usize = scenario
        .pointer("/hub/max_per_user")
        .and_then(Value::as_u64)
        .map_or(5, |value| usize::try_from(value).expect("usize"));
    let tokens: Arc<JwtUtils> = Arc::new(JwtUtils::new(secret, JwtOptions::default()));
    let setting = |name: &str| -> u64 { settings[name].as_u64().expect("setting") };
    let router: Router = make_websocket_router(
        handler,
        WebSocketHub::new(WebSocketHubOptions { max_per_user }),
        make_jwt_bearer_resolver(tokens, JwtBearerResolverOptions::default()),
        WebSocketRouterOptions {
            heartbeat_seconds: setting("WS_HEARTBEAT_SECONDS"),
            heartbeat_timeout_seconds: setting("WS_HEARTBEAT_TIMEOUT_SECONDS"),
            max_message_bytes: usize::try_from(setting("WS_MAX_MESSAGE_BYTES")).expect("usize"),
            ..WebSocketRouterOptions::default()
        },
    );
    let listener: TcpListener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address: String = listener.local_addr().expect("address").to_string();
    tokio::spawn(async move { axum::serve(listener, router).await });
    address
}

async fn receive(client: &mut Client) -> Value {
    loop {
        let message: ClientMessage = tokio::time::timeout(Duration::from_secs(120), client.next())
            .await
            .expect("a frame in time")
            .expect("open stream")
            .expect("valid frame");
        return match message {
            ClientMessage::Text(text) => json!({"text": text.as_str()}),
            ClientMessage::Binary(bytes) => {
                json!({"bytes": bytes.iter().map(|byte| char::from(*byte)).collect::<String>()})
            }
            ClientMessage::Close(frame) => {
                let (code, reason): (u16, String) = frame.map_or((1005, String::new()), |frame| {
                    (u16::from(frame.code), frame.reason.as_str().to_owned())
                });
                json!({"close": code, "reason": reason})
            }
            ClientMessage::Ping(_) | ClientMessage::Pong(_) | ClientMessage::Frame(_) => continue,
        };
    }
}

async fn run(scenario: &Value, fixtures: &Value) -> Vec<Value> {
    let beat: bool = scenario.get("beat") == Some(&Value::Bool(true));
    let settings: &Value = &fixtures[if beat { "beat_settings" } else { "settings" }];
    let address: String = serve(
        scenario,
        settings,
        fixtures["secret"].as_str().expect("secret"),
    )
    .await;
    let mut sessions: HashMap<String, Client> = HashMap::new();
    let mut results: Vec<Value> = Vec::new();
    for step in scenario["steps"].as_array().expect("steps") {
        if let Some(name) = step.get("open").and_then(Value::as_str) {
            let url: String = format!(
                "ws://{address}/ws{}",
                step["query"].as_str().expect("query")
            );
            let mut request = url.into_client_request().expect("request");
            if let Some(protocols) = step.get("subprotocols").and_then(Value::as_array) {
                let joined: Vec<&str> = protocols
                    .iter()
                    .map(|item| item.as_str().expect("protocol"))
                    .collect();
                request.headers_mut().insert(
                    "sec-websocket-protocol",
                    joined.join(", ").parse().expect("header"),
                );
            }
            let (client, response) = tokio_tungstenite::connect_async(request)
                .await
                .expect("handshake");
            let protocol: Option<&str> = response
                .headers()
                .get("sec-websocket-protocol")
                .map(|value| value.to_str().expect("ascii"));
            results.push(json!({"subprotocol": protocol}));
            sessions.insert(name.to_owned(), client);
        } else if let Some(name) = step.get("send").and_then(Value::as_str) {
            let client: &mut Client = sessions.get_mut(name).expect("session");
            let message: ClientMessage =
                if let Some(bytes) = step.get("bytes").and_then(Value::as_str) {
                    let raw: Vec<u8> = bytes
                        .chars()
                        .map(|character| u8::try_from(u32::from(character)).expect("latin-1"))
                        .collect();
                    ClientMessage::Binary(raw.into())
                } else {
                    ClientMessage::Text(step["text"].as_str().expect("text").into())
                };
            client.send(message).await.expect("send");
            results.push(json!({}));
        } else if step.get("tick").is_some() {
            results.push(json!({}));
        } else {
            let name: &str = step["receive"].as_str().expect("receive");
            let client: &mut Client = sessions.get_mut(name).expect("session");
            results.push(receive(client).await);
        }
    }
    results
}

fn compare(scenario: &Value, results: &[Value]) -> Option<String> {
    let expected: &Vec<Value> = scenario["results"].as_array().expect("results");
    (results != expected.as_slice()).then(|| {
        let mut lines: Vec<String> = vec![format!("scenario {}", scenario["name"])];
        for (index, (rust, python)) in results.iter().zip(expected).enumerate() {
            if rust != python {
                lines.push(format!("  step {index}: rust {rust} / python {python}"));
            }
        }
        lines.join("\n")
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_session_matches_python() {
    let fixtures: Value = fixtures();
    let mut failures: Vec<String> = Vec::new();
    for scenario in fixtures["scenarios"].as_array().expect("scenarios") {
        if scenario.get("beat") == Some(&Value::Bool(true)) {
            continue;
        }
        let results: Vec<Value> = run(scenario, &fixtures).await;
        failures.extend(compare(scenario, &results));
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_heartbeat_session_matches_python() {
    let fixtures: Arc<Value> = Arc::new(fixtures());
    assert_eq!(
        fixtures["heartbeat_timeout_code"],
        json!(HEARTBEAT_TIMEOUT_CODE)
    );
    let mut sessions = Vec::new();
    for index in 0..fixtures["scenarios"].as_array().expect("scenarios").len() {
        if fixtures["scenarios"][index].get("beat") != Some(&Value::Bool(true)) {
            continue;
        }
        let fixtures: Arc<Value> = Arc::clone(&fixtures);
        sessions.push(tokio::spawn(async move {
            let scenario: &Value = &fixtures["scenarios"][index];
            let results: Vec<Value> = run(scenario, &fixtures).await;
            compare(scenario, &results)
        }));
    }
    assert_eq!(sessions.len(), 3);
    let mut failures: Vec<String> = Vec::new();
    for session in sessions {
        failures.extend(session.await.expect("joined"));
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[tokio::test]
async fn the_resolver_answers_as_python() {
    let fixtures: Value = fixtures();
    let tokens: Arc<JwtUtils> = Arc::new(JwtUtils::new(
        fixtures["secret"].as_str().expect("secret"),
        JwtOptions::default(),
    ));
    let mut failures: Vec<String> = Vec::new();
    for case in fixtures["resolver"].as_array().expect("resolver") {
        let options: &Map<String, Value> = case["options"].as_object().expect("options");
        let defaults: JwtBearerResolverOptions = JwtBearerResolverOptions::default();
        let resolve = make_jwt_bearer_resolver(
            Arc::clone(&tokens),
            JwtBearerResolverOptions {
                accepted: options
                    .get("accepted")
                    .map_or(defaults.accepted, |accepted| {
                        accepted
                            .as_array()
                            .expect("accepted")
                            .iter()
                            .map(|item| item.as_str().expect("type").to_owned())
                            .collect()
                    }),
                strict: options
                    .get("strict")
                    .and_then(Value::as_bool)
                    .unwrap_or(defaults.strict),
            },
        );
        let token: String = case["token"].as_str().expect("token").to_owned();
        let user: Value = resolve(token.clone())
            .await
            .map_or(Value::Null, |user| json!(user.to_string()));
        if user != case["user_id"] {
            failures.push(format!(
                "{options:?} {token}: rust {user} / python {}",
                case["user_id"]
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn the_envelope_serializes_as_pydantic() {
    let envelope: WsEnvelope =
        WsEnvelope::with_data("hello", Map::from_iter([("n".to_owned(), json!(1))]));
    assert_eq!(
        envelope.to_json(),
        r#"{"type":"hello","data":{"n":1},"request_id":null}"#
    );
    let parsed: WsEnvelope = serde_json::from_str(r#"{"type":"x"}"#).expect("defaults");
    assert_eq!(parsed, WsEnvelope::new("x"));
    let _: Utf8Bytes = Utf8Bytes::from_static("");
}
