//! Contract tests: the TCP game room server answers as the Python one.
//!
//! `tests/fixtures/rooms.json` is recorded by
//! `scripts/python_rooms_fixtures.py`: raw TCP clients drive
//! `serve_game_rooms_tcp` through scripted steps, and after each step every
//! open client's inbox is recorded. The runner below repeats the recorder:
//! same steps, same sleeps, same echo synchronization, and the random
//! codes, player ids and resume tokens named `$code0`, `$player0`,
//! `$token0` in order of first appearance.
#![cfg(feature = "rooms")]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Map, Value, json};
use tempest_rust_sdk::rooms::{
    FRAME_BINARY, FRAME_JSON, IdentityResolver, ReadFrameError, RoomIdentity, RoomPeer,
    RoomPeerFuture, RoomPolicy, RoomRegistry, RoomRegistryOptions, RoomSession,
    ServeGameRoomsError, TcpRoomServer, TcpRoomServerOptions, encode_frame, hello_message,
    read_frame, serve_game_rooms_tcp,
};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};

const FIXTURES: &str = include_str!("fixtures/rooms.json");

const SYNC_TIMEOUT: Duration = Duration::from_secs(5);

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("valid JSON")
}

fn policy(spec: &Value) -> RoomPolicy {
    let defaults: RoomPolicy = RoomPolicy::default();
    let int = |key: &str| spec[key].as_u64();
    RoomPolicy {
        max_players: int("max_players").map_or(defaults.max_players, |value| {
            u32::try_from(value).expect("u32")
        }),
        protocol_version: spec["protocol_version"].as_str().map(str::to_owned),
        reconnect_grace_seconds: spec["reconnect_grace_seconds"]
            .as_f64()
            .unwrap_or(defaults.reconnect_grace_seconds),
        messages_per_second: spec["messages_per_second"]
            .as_f64()
            .unwrap_or(defaults.messages_per_second),
        burst: int("burst").map_or(defaults.burst, |value| u32::try_from(value).expect("u32")),
        max_rooms: int("max_rooms").map_or(defaults.max_rooms, |value| {
            usize::try_from(value).expect("usize")
        }),
        code_length: int("code_length").map_or(defaults.code_length, |value| {
            usize::try_from(value).expect("usize")
        }),
        lock_when_playing: spec["lock_when_playing"]
            .as_bool()
            .unwrap_or(defaults.lock_when_playing),
        allowed_message_types: spec["allowed_message_types"].as_array().map(|types| {
            types
                .iter()
                .map(|kind| kind.as_str().expect("str").to_owned())
                .collect::<BTreeSet<String>>()
        }),
        max_name_length: int("max_name_length").map_or(defaults.max_name_length, |value| {
            usize::try_from(value).expect("usize")
        }),
    }
}

fn identity_resolver() -> Arc<dyn IdentityResolver> {
    let identities: Map<String, Value> = fixtures()["identities"]
        .as_object()
        .expect("identities")
        .clone();
    Arc::new(move |token: String| {
        let found: Option<RoomIdentity> = identities.get(&token).map(|pair| RoomIdentity {
            player_id: pair[0].as_str().expect("id").to_owned(),
            name: pair[1].as_str().expect("name").to_owned(),
        });
        async move { found }
    })
}

struct Client {
    reader: OwnedReadHalf,
    writer: OwnedWriteHalf,
}

#[derive(Default)]
struct Recorder {
    port: u16,
    clients: BTreeMap<u64, Client>,
    closed: BTreeSet<u64>,
    names: HashMap<String, String>,
    values: HashMap<String, String>,
    counters: HashMap<&'static str, u64>,
    sync: u64,
    pinged: BTreeSet<u64>,
}

impl Recorder {
    fn name(&mut self, kind: &'static str, value: &str) {
        if self.names.contains_key(value) || value.starts_with("user-") {
            return;
        }
        let counter: &mut u64 = self.counters.entry(kind).or_default();
        let name: String = format!("${kind}{counter}");
        *counter += 1;
        self.names.insert(value.to_owned(), name.clone());
        self.values.insert(name, value.to_owned());
    }

    fn learn(&mut self, message: &Value) {
        if message["type"] == "welcome" {
            self.name("code", message["room"]["code"].as_str().expect("code"));
            self.name("player", message["player_id"].as_str().expect("player_id"));
            self.name("token", message["resume_token"].as_str().expect("token"));
            for player in message["room"]["players"].as_array().expect("players") {
                self.name("player", player["player_id"].as_str().expect("player_id"));
            }
        }
        if message["type"] == "player_joined" {
            self.name(
                "player",
                message["player"]["player_id"].as_str().expect("player_id"),
            );
        }
    }

    fn normalize(&self, text: &str) -> String {
        let mut values: Vec<&String> = self.names.keys().collect();
        values.sort_by_key(|value| std::cmp::Reverse(value.len()));
        let mut normalized: String = text.to_owned();
        for value in values {
            normalized = normalized.replace(value.as_str(), &self.names[value]);
        }
        normalized
    }

    fn substitute(&self, value: &Value) -> Value {
        match value {
            Value::String(text) if text.starts_with('$') => match text.strip_suffix("_lower") {
                Some(name) => Value::from(self.values[name].to_lowercase()),
                None => Value::from(self.values[text].clone()),
            },
            Value::Object(entries) => Value::Object(
                entries
                    .iter()
                    .map(|(key, item)| (key.clone(), self.substitute(item)))
                    .collect(),
            ),
            Value::Array(items) => {
                Value::Array(items.iter().map(|item| self.substitute(item)).collect())
            }
            other => other.clone(),
        }
    }

    async fn write(&mut self, index: u64, frame: &[u8]) {
        let client: &mut Client = self.clients.get_mut(&index).expect("client");
        let _ = client.writer.write_all(frame).await;
    }

    async fn drain(&mut self, index: u64, until: &str) -> Vec<Value> {
        let mut frames: Vec<Value> = Vec::new();
        loop {
            let client: &mut Client = self.clients.get_mut(&index).expect("client");
            let read: Result<(u8, Vec<u8>), ReadFrameError> =
                tokio::time::timeout(SYNC_TIMEOUT, read_frame(&mut client.reader, u32::MAX))
                    .await
                    .expect("the server answers in time");
            let Ok((kind, payload)) = read else {
                self.closed.insert(index);
                frames.push(json!({"eof": true}));
                return frames;
            };
            if kind == FRAME_BINARY {
                frames.push(json!({"binary": payload}));
                continue;
            }
            let text: String = String::from_utf8(payload).expect("utf-8");
            let message: Value = serde_json::from_str(&text).expect("JSON");
            if message == json!({"type": "ping"}) {
                self.pinged.insert(index);
                continue;
            }
            if message == json!({"type": "echo", "t": until}) {
                return frames;
            }
            self.learn(&message);
            frames.push(json!({"json": self.normalize(&text)}));
        }
    }

    async fn settle(&mut self, first: Option<u64>) -> Value {
        let mut order: Vec<u64> = self.clients.keys().copied().collect();
        order.sort_by_key(|index| (Some(*index) != first, *index));
        let mut inbox: Map<String, Value> = Map::new();
        for index in order {
            if self.closed.contains(&index) {
                continue;
            }
            self.sync += 1;
            let token: String = format!("sync-{}", self.sync);
            let echo: Vec<u8> =
                serde_json::to_vec(&json!({"type": "echo", "t": token})).expect("json");
            self.write(index, &encode_frame(FRAME_JSON, &echo)).await;
            let frames: Vec<Value> = self.drain(index, &token).await;
            if !frames.is_empty() {
                inbox.insert(index.to_string(), Value::from(frames));
            }
        }
        let mut sorted: Vec<(String, Value)> = inbox.into_iter().collect();
        sorted.sort_by(|left, right| left.0.cmp(&right.0));
        Value::Object(sorted.into_iter().collect())
    }

    async fn run_step(&mut self, step: &Value) {
        let client: Option<u64> = step["client"].as_u64();
        if let Some(index) = step["connect"].as_u64() {
            let stream: TcpStream = TcpStream::connect(("127.0.0.1", self.port))
                .await
                .expect("connects");
            let (reader, writer) = stream.into_split();
            self.clients.insert(index, Client { reader, writer });
        } else if let Some(index) = step["drop"].as_u64() {
            let mut client: Client = self.clients.remove(&index).expect("client");
            let _ = client.writer.shutdown().await;
            drop(client);
            self.closed.insert(index);
        } else if step.get("send").is_some() {
            let message: Value = self.substitute(&step["send"]);
            let payload: Vec<u8> = serde_json::to_vec(&message).expect("json");
            self.write(client.expect("client"), &encode_frame(FRAME_JSON, &payload))
                .await;
        } else if let Some(bytes) = step["binary"].as_array() {
            let payload: Vec<u8> = bytes
                .iter()
                .map(|byte| u8::try_from(byte.as_u64().expect("byte")).expect("u8"))
                .collect();
            self.write(
                client.expect("client"),
                &encode_frame(FRAME_BINARY, &payload),
            )
            .await;
        } else if let Some(raw) = step["raw_json"].as_str() {
            self.write(
                client.expect("client"),
                &encode_frame(FRAME_JSON, raw.as_bytes()),
            )
            .await;
        } else if let Some(hex) = step["raw_bytes_hex"].as_str() {
            let payload: Vec<u8> = (0..hex.len())
                .step_by(2)
                .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).expect("hex"))
                .collect();
            let kind: u8 = u8::try_from(step["kind"].as_u64().expect("kind")).expect("u8");
            self.write(client.expect("client"), &encode_frame(kind, &payload))
                .await;
        } else if let Some(header) = step["raw_header"].as_array() {
            let length: u32 = u32::try_from(header[0].as_u64().expect("length")).expect("u32");
            let kind: u8 = u8::try_from(header[1].as_u64().expect("kind")).expect("u8");
            let mut frame: Vec<u8> = length.to_be_bytes().to_vec();
            frame.push(kind);
            self.write(client.expect("client"), &frame).await;
        }
        if let Some(seconds) = step["sleep"].as_f64() {
            tokio::time::sleep(Duration::from_secs_f64(seconds)).await;
        }
    }
}

/// The step Python answers with `NaN` on the wire, a token no JSON parser
/// reads (D11): Rust refuses the frame instead.
fn is_nan_echo(step: &Value) -> bool {
    step["raw_json"]
        .as_str()
        .is_some_and(|raw| raw.contains("NaN"))
}

async fn start(scenario: &Value) -> (RoomRegistry, TcpRoomServer) {
    let registry: RoomRegistry = RoomRegistry::new(
        policy(&scenario["policy"]),
        RoomRegistryOptions {
            identity_resolver: scenario["identities"]
                .as_bool()
                .unwrap_or(false)
                .then(identity_resolver),
            clock: None,
        },
    )
    .expect("a valid policy");
    let server_spec: &Value = &scenario["server"];
    let defaults: TcpRoomServerOptions = TcpRoomServerOptions::default();
    let server: TcpRoomServer = serve_game_rooms_tcp(
        registry.clone(),
        TcpRoomServerOptions {
            port: 0,
            heartbeat_seconds: server_spec["heartbeat_seconds"]
                .as_f64()
                .unwrap_or(defaults.heartbeat_seconds),
            heartbeat_timeout_seconds: server_spec["heartbeat_timeout_seconds"]
                .as_f64()
                .unwrap_or(defaults.heartbeat_timeout_seconds),
            max_frame_bytes: server_spec["max_frame_bytes"]
                .as_u64()
                .map_or(defaults.max_frame_bytes, |bytes| {
                    u32::try_from(bytes).expect("u32")
                }),
            ..defaults
        },
    )
    .await
    .expect("the server starts");
    (registry, server)
}

async fn check_scenario(scenario: &Value) {
    let name: &str = scenario["name"].as_str().expect("name");
    let (registry, server) = start(scenario).await;
    let mut recorder: Recorder = Recorder {
        port: server.local_addr().port(),
        ..Recorder::default()
    };
    for (index, step) in scenario["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .enumerate()
    {
        recorder.run_step(step).await;
        let inbox: Value = recorder.settle(step["client"].as_u64()).await;
        let expected: Value = if is_nan_echo(step) {
            json!({"0": [{"json": r#"{"type":"error","code":"bad_request","message":"frame is not UTF-8 JSON","request":null}"#}]})
        } else {
            step["inbox"].clone()
        };
        assert_eq!(inbox, expected, "{name}, step {index}: {step}");
    }
    assert_eq!(
        Value::from(registry.room_count()),
        scenario["room_count"],
        "{name}: room count"
    );
    if let Some(pinged) = scenario["pinged"].as_bool() {
        assert_eq!(recorder.pinged.contains(&0), pinged, "{name}: pinged");
    }
    server.close();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_scenario_matches_python() {
    let fixtures: Value = fixtures();
    let scenarios: Vec<Value> = fixtures["scenarios"].as_array().expect("scenarios").clone();
    let mut tasks = Vec::new();
    for scenario in scenarios {
        tasks.push(tokio::spawn(async move { check_scenario(&scenario).await }));
    }
    for task in tasks {
        task.await.expect("the scenario passes");
    }
}

#[test]
fn frames_are_encoded_as_python() {
    for frame in fixtures()["frames"].as_array().expect("frames") {
        let hex = |text: &str| -> Vec<u8> {
            (0..text.len())
                .step_by(2)
                .map(|index| u8::from_str_radix(&text[index..index + 2], 16).expect("hex"))
                .collect()
        };
        let kind: u8 = u8::try_from(frame["kind"].as_u64().expect("kind")).expect("u8");
        assert_eq!(
            encode_frame(kind, &hex(frame["payload_hex"].as_str().expect("payload"))),
            hex(frame["frame_hex"].as_str().expect("frame"))
        );
    }
}

#[test]
fn policies_out_of_range_are_refused_with_python_messages() {
    for case in fixtures()["policy_errors"]
        .as_array()
        .expect("policy_errors")
    {
        let policy: RoomPolicy = policy(&case["fields"]);
        let error: Option<String> = policy.check().err().map(|error| error.to_string());
        assert_eq!(
            error.as_deref(),
            case["error"].as_str(),
            "{}",
            case["fields"]
        );
    }
}

#[tokio::test]
async fn a_heartbeat_timeout_not_above_the_interval_is_refused() {
    for case in fixtures()["server_errors"]
        .as_array()
        .expect("server_errors")
    {
        let registry: RoomRegistry =
            RoomRegistry::new(RoomPolicy::default(), RoomRegistryOptions::default())
                .expect("valid");
        let error: ServeGameRoomsError = match serve_game_rooms_tcp(
            registry,
            TcpRoomServerOptions {
                port: 0,
                heartbeat_seconds: case["heartbeat_seconds"].as_f64().expect("seconds"),
                heartbeat_timeout_seconds: case["heartbeat_timeout_seconds"]
                    .as_f64()
                    .expect("seconds"),
                ..TcpRoomServerOptions::default()
            },
        )
        .await
        {
            Ok(_) => panic!("refused"),
            Err(error) => error,
        };
        assert_eq!(Some(error.to_string().as_str()), case["error"].as_str());
    }
}

/// A peer that keeps what it was sent, for the deviations no TCP fixture
/// can record.
#[derive(Default)]
struct MemoryPeer {
    sent: Mutex<Vec<Value>>,
}

impl MemoryPeer {
    fn take(&self) -> Vec<Value> {
        std::mem::take(&mut *self.sent.lock().expect("lock"))
    }
}

impl RoomPeer for MemoryPeer {
    fn send_json(&self, message: Value) -> RoomPeerFuture<'_> {
        self.sent.lock().expect("lock").push(message);
        Box::pin(async { Ok(()) })
    }

    fn send_bytes(&self, data: Vec<u8>) -> RoomPeerFuture<'_> {
        self.sent
            .lock()
            .expect("lock")
            .push(json!({"binary": data}));
        Box::pin(async { Ok(()) })
    }

    fn close(&self, code: u16, reason: String) -> RoomPeerFuture<'_> {
        self.sent
            .lock()
            .expect("lock")
            .push(json!({"closed": code, "reason": reason}));
        Box::pin(async { Ok(()) })
    }
}

async fn seated_pair(policy: RoomPolicy) -> (RoomSession, Arc<MemoryPeer>, Arc<MemoryPeer>) {
    let registry: RoomRegistry =
        RoomRegistry::new(policy, RoomRegistryOptions::default()).expect("valid");
    let (host, guest): (Arc<MemoryPeer>, Arc<MemoryPeer>) = (Arc::default(), Arc::default());
    let mut sender: RoomSession = RoomSession::new(registry.clone(), host.clone(), None);
    sender.handle_json(json!({"type": "create"})).await;
    let code: String = sender.room().expect("seated").code.clone();
    let mut other: RoomSession = RoomSession::new(registry, guest.clone(), None);
    other
        .handle_json(json!({"type": "join", "code": code}))
        .await;
    host.take();
    guest.take();
    (sender, host, guest)
}

#[tokio::test]
async fn a_non_string_type_is_not_allowed_where_python_drops_the_connection() {
    let (mut sender, host, guest) = seated_pair(RoomPolicy {
        allowed_message_types: Some(BTreeSet::from(["move".to_owned()])),
        ..RoomPolicy::default()
    })
    .await;
    for kind in [json!(["move"]), json!({"a": 1})] {
        sender
            .handle_json(json!({"type": "send", "data": {"type": kind}}))
            .await;
        assert_eq!(
            host.take(),
            vec![json!({
                "type": "error",
                "code": "message_not_allowed",
                "message": "message type not allowed",
                "request": "send",
            })]
        );
    }
    assert!(guest.take().is_empty());
}

#[tokio::test]
async fn an_integer_beyond_64_bits_is_relayed_as_a_float() {
    let (mut sender, _host, guest) = seated_pair(RoomPolicy::default()).await;
    sender
        .handle_text(r#"{"type": "send", "data": 123456789012345678901234567890}"#)
        .await;
    let relayed: Vec<Value> = guest.take();
    assert_eq!(relayed.len(), 1);
    assert!(relayed[0]["data"].is_f64());
}

#[tokio::test]
async fn nan_in_a_frame_is_refused_where_python_echoes_it() {
    let (mut sender, host, _guest) = seated_pair(RoomPolicy::default()).await;
    sender.handle_text(r#"{"type": "echo", "t": NaN}"#).await;
    assert_eq!(
        host.take(),
        vec![
            json!({"type": "error", "code": "bad_request", "message": "frame is not JSON", "request": null})
        ]
    );
}

#[test]
fn the_grace_window_is_always_a_float_on_the_wire() {
    let registry: RoomRegistry = RoomRegistry::new(
        RoomPolicy {
            reconnect_grace_seconds: 0.0,
            ..RoomPolicy::default()
        },
        RoomRegistryOptions::default(),
    )
    .expect("valid");
    let hello: Value = hello_message(&registry, 15.0);
    assert!(hello["reconnect_grace_seconds"].is_f64());
    assert_eq!(hello["reconnect_grace_seconds"], json!(0.0));
}
