//! Contract of `ZapStream` with the Python SDK: both clients play the scripts
//! recorded by `scripts/python_zap_stream_fixtures.py` against the same raw
//! TCP server, and the upgrade, the frames sent, what each call gives and how
//! the connection ends are compared.
#![cfg(all(feature = "http", feature = "websocket"))]

use std::collections::BTreeMap;
use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tempest_rust_sdk::integrations::messaging::zap_ws::{
    DEFAULT_URL, SendFrame, SubscribeFrame, ZapStream, ZapStreamClientFrame, ZapStreamError,
    ZapStreamFrameError, ZapStreamOptions, ZapStreamServerFrame,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;

const PATIENCE: Duration = Duration::from_secs(20);
const SWITCH: &str = "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n";

fn fixtures() -> Value {
    serde_json::from_str(include_str!("fixtures/zap_stream.json")).expect("fixture")
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().expect(key)
}

fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value[key].as_array().expect(key)
}

fn steps(case: &Value) -> Vec<Value> {
    case["steps"].as_array().cloned().unwrap_or_default()
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).expect("hex"))
        .collect()
}

/// An unmasked text frame, in hex.
fn text_frame(text: &str) -> String {
    let size: u8 = u8::try_from(text.len()).expect("a short text");
    let mut wire: Vec<u8> = vec![0x81, size];
    wire.extend(text.as_bytes());
    wire.iter()
        .fold(String::new(), |hex, byte| format!("{hex}{byte:02x}"))
}

#[derive(Default)]
struct Seen {
    request: Value,
    raw: String,
    frames: Vec<Value>,
}

async fn read_frame<S: AsyncRead + Unpin>(socket: &mut S) -> Option<Value> {
    let mut head: [u8; 2] = [0; 2];
    socket.read_exact(&mut head).await.ok()?;
    let mut size: usize = usize::from(head[1] & 0x7F);
    if size == 126 {
        size = usize::from(socket.read_u16().await.ok()?);
    }
    assert_ne!(head[1] & 0x80, 0, "a client frame is masked");
    let mut mask: [u8; 4] = [0; 4];
    socket.read_exact(&mut mask).await.ok()?;
    let mut payload: Vec<u8> = vec![0; size];
    socket.read_exact(&mut payload).await.ok()?;
    for (index, byte) in payload.iter_mut().enumerate() {
        *byte ^= mask[index % 4];
    }
    let opcode: u8 = head[0] & 0x0F;
    Some(if opcode == 8 {
        let code: Option<u16> = payload
            .first_chunk::<2>()
            .map(|code| u16::from_be_bytes(*code));
        json!([opcode, code])
    } else {
        json!([opcode, String::from_utf8(payload).expect("text")])
    })
}

async fn serve<S: AsyncRead + AsyncWrite + Unpin>(
    mut socket: S,
    answer: String,
    steps: Vec<Value>,
) -> Seen {
    let mut head: Vec<u8> = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(socket.read_u8().await.expect("a request"));
    }
    let raw: String = String::from_utf8(head).expect("ascii");
    let mut lines = raw.split("\r\n").filter(|line| !line.is_empty());
    let line: &str = lines.next().expect("a request line");
    let mut headers: BTreeMap<String, String> = lines
        .map(|line| line.split_once(": ").expect("a header"))
        .map(|(name, value)| (name.to_lowercase(), value.to_owned()))
        .collect();
    let key: String = headers
        .insert("sec-websocket-key".to_owned(), "<key>".to_owned())
        .expect("a key");
    assert_eq!(key.len(), 24);
    headers.insert("host".to_owned(), "<host>".to_owned());
    let mut seen: Seen = Seen {
        request: json!({ "line": line, "headers": headers }),
        ..Seen::default()
    };
    seen.raw = raw;
    let answer: String = answer.replace("{accept}", &derive_accept_key(key.as_bytes()));
    socket.write_all(answer.as_bytes()).await.expect("answer");
    for step in steps {
        match step[0].as_str().expect("a step") {
            "send" => {
                let _ = socket
                    .write_all(&unhex(step[1].as_str().expect("hex")))
                    .await;
            }
            "fill" => {
                let byte: Vec<u8> = unhex(step[1].as_str().expect("hex"));
                let count: u64 = step[2].as_u64().expect("count");
                let _ = socket
                    .write_all(&byte.repeat(usize::try_from(count).expect("count")))
                    .await;
            }
            _ => seen.frames.extend(read_frame(&mut socket).await),
        }
    }
    seen
}

async fn server(answer: &str, steps: Vec<Value>) -> (String, JoinHandle<Seen>) {
    let listener: TcpListener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let address: String = listener.local_addr().expect("an address").to_string();
    let answer: String = answer.to_owned();
    let task: JoinHandle<Seen> = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.expect("a client");
        serve(socket, answer, steps).await
    });
    (address, task)
}

/// A free address on `host`. A loopback address no other test uses keeps the
/// port free until it is taken again.
fn free_address(host: &str) -> String {
    let listener = std::net::TcpListener::bind((host, 0)).expect("a port");
    listener.local_addr().expect("an address").to_string()
}

async fn seen(task: JoinHandle<Seen>) -> Seen {
    timeout(PATIENCE, task)
        .await
        .expect("the server finished")
        .expect("the server did not panic")
}

fn options(address: &str) -> ZapStreamOptions {
    ZapStreamOptions {
        url: format!("ws://{address}/ws"),
        ..ZapStreamOptions::new(text(&fixtures(), "api_key"))
    }
}

fn case_options(case: &Value, address: &str) -> ZapStreamOptions {
    let credentials: &str = case["credentials"].as_str().unwrap_or_default();
    let path: &str = case["path"].as_str().unwrap_or("/ws");
    ZapStreamOptions {
        url: format!("ws://{credentials}{address}{path}"),
        extra_headers: case["extra_headers"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|pair| {
                let part = |at: usize| pair[at].as_str().expect("a header").to_owned();
                (part(0), part(1))
            })
            .collect(),
        ..options(address)
    }
}

fn client_frame(body: &Value) -> ZapStreamClientFrame {
    let room: String = text(body, "room").to_owned();
    match text(body, "action") {
        "subscribe" => ZapStreamClientFrame::Subscribe(SubscribeFrame { room }),
        _ => ZapStreamClientFrame::Send(SendFrame {
            room,
            text: text(body, "text").to_owned(),
        }),
    }
}

fn received(frame: &ZapStreamServerFrame) -> Value {
    match frame {
        ZapStreamServerFrame::Error(error) if error.message.len() > 200 => {
            json!({ "message_length": error.message.len() })
        }
        frame => json!({ "frame": frame }),
    }
}

fn failed(error: ZapStreamError) -> Value {
    match error {
        ZapStreamError::Closed(closed) => json!({
            "closed": closed.to_string(),
            "ok": closed.is_ok(),
            "received": closed.received.map(|frame| frame.code),
            "sent": closed.sent.map(|frame| frame.code),
        }),
        ZapStreamError::Frame(ZapStreamFrameError::Json(_)) => json!({ "json": true }),
        ZapStreamError::Frame(ZapStreamFrameError::Invalid(_)) => json!({ "invalid": true }),
        ZapStreamError::Frame(error) => json!({ "unknown": error.to_string() }),
        error => panic!("unexpected {error}"),
    }
}

async fn act(stream: &ZapStream, action: &Value) -> Vec<Value> {
    match action[0].as_str().expect("an action") {
        "send" => vec![
            stream
                .send(&client_frame(&action[1]))
                .await
                .map_or_else(failed, |()| json!({ "sent": true })),
        ],
        "receive" => vec![
            stream
                .receive()
                .await
                .map_or_else(failed, |frame| received(&frame)),
        ],
        _ => {
            let mut events: Vec<Value> = Vec::new();
            loop {
                match stream.next().await {
                    Some(Ok(frame)) => events.push(received(&frame)),
                    Some(Err(error)) => {
                        events.push(failed(error));
                        return events;
                    }
                    None => {
                        events.push(json!({ "end": true }));
                        return events;
                    }
                }
            }
        }
    }
}

fn without_own_reason(mut events: Value) -> Value {
    for event in events.as_array_mut().into_iter().flatten() {
        if event["sent"].is_u64() && event["received"].is_null() {
            event["closed"] = Value::Null;
        }
    }
    events
}

#[tokio::test]
async fn handshakes_match_python() {
    for case in list(&fixtures(), "handshakes") {
        let name: &str = text(case, "name");
        let (address, task) = server(text(case, "answer"), steps(case)).await;
        let result = ZapStream::connect(case_options(case, &address)).await;
        match (result, case["error"].as_str()) {
            (Ok(stream), None) => stream.close().await,
            (Err(error), Some(expected)) => {
                let message: String = error.to_string();
                if name == "unknown extension" {
                    assert_eq!(message, "no extensions supported");
                } else {
                    assert!(expected.starts_with(&message), "{name}: {message}");
                }
            }
            (result, expected) => panic!("{name}: {result:?}, expected {expected:?}"),
        }
        let seen: Seen = seen(task).await;
        let mut expected: Value = case["request"].clone();
        let headers = expected["headers"].as_object_mut().expect("headers");
        assert_eq!(
            headers.remove("sec-websocket-extensions"),
            Some(json!("permessage-deflate; client_max_window_bits"))
        );
        headers.insert("accept".to_owned(), json!("*/*"));
        assert_eq!(seen.request, expected, "{name}");
        assert_eq!(json!(seen.frames), case["frames"], "{name}");
    }
}

#[tokio::test]
async fn conversations_match_python() {
    for case in list(&fixtures(), "conversations") {
        let name: &str = text(case, "name");
        let (address, task) = server(SWITCH, steps(case)).await;
        let stream: ZapStream = ZapStream::connect(options(&address)).await.expect(name);
        let mut events: Vec<Value> = Vec::new();
        for action in list(case, "actions") {
            events.extend(timeout(PATIENCE, act(&stream, action)).await.expect(name));
        }
        stream.close().await;
        let events: Value = json!(events);
        let frames: Value = json!(seen(task).await.frames);
        match name {
            "close inside a fragmented message" => {
                assert_eq!(events[0], json!({ "end": true }));
                assert_eq!(events[1]["received"], case["events"][1]["received"]);
                assert_eq!(frames, json!([[8, 1000]]));
            }
            "close code out of range" => {
                assert_eq!(events[0]["ok"], case["events"][0]["ok"]);
                assert_eq!(events[0]["sent"], case["events"][0]["sent"]);
                assert_eq!(frames, case["frames"], "{name}");
            }
            _ => {
                assert_eq!(
                    without_own_reason(events),
                    without_own_reason(case["events"].clone()),
                    "{name}"
                );
                assert_eq!(frames, case["frames"], "{name}");
            }
        }
    }
}

#[tokio::test]
async fn refused_urls_match_python() {
    let data: Value = fixtures();
    for case in list(&data, "uris") {
        let error: ZapStreamError = ZapStream::connect(ZapStreamOptions {
            url: text(case, "url").to_owned(),
            ..ZapStreamOptions::new("k")
        })
        .await
        .expect_err("refused");
        assert!(matches!(error, ZapStreamError::Config(_)), "{error}");
        let message: String = error.to_string();
        let reason: &str = message.rsplit(": ").next().expect("a reason");
        if !message.contains("relative URL") {
            assert!(text(case, "message").ends_with(reason), "{message}");
        }
    }
    assert_eq!(ZapStreamOptions::new("k").url, DEFAULT_URL);
}

#[tokio::test]
async fn a_redirect_never_takes_the_key_along() {
    let case: Value = fixtures()["redirect"].clone();
    assert_eq!(
        case["second_request"]["headers"]["x-api-key"],
        fixtures()["api_key"],
        "Python hands the key to the other origin"
    );
    let other: TcpListener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let target: String = other.local_addr().expect("an address").to_string();
    let answer: String = text(&case, "answer").replace("{other}", &target);
    let (address, task) = server(&answer, Vec::new()).await;
    let error: ZapStreamError = ZapStream::connect(case_options(&case, &address))
        .await
        .expect_err("a redirect is refused");
    assert!(matches!(error, ZapStreamError::Status(302)), "{error}");
    seen(task).await;
    let contacted = timeout(Duration::from_millis(200), other.accept()).await;
    assert!(contacted.is_err(), "the other origin was contacted");
}

#[tokio::test]
async fn dropping_the_stream_closes_the_socket() {
    let (address, task) = server(SWITCH, vec![json!(["read"]), json!(["send", "880203e8"])]).await;
    drop(
        ZapStream::connect(options(&address))
            .await
            .expect("connected"),
    );
    assert_eq!(json!(seen(task).await.frames), json!([[8, 1000]]));
}

#[tokio::test]
async fn an_invalid_frame_is_not_sent() {
    let (address, task) = server(SWITCH, vec![json!(["read"]), json!(["send", "880203e8"])]).await;
    let stream: ZapStream = ZapStream::connect(options(&address))
        .await
        .expect("connected");
    let error: ZapStreamError = stream
        .send(&ZapStreamClientFrame::Subscribe(SubscribeFrame {
            room: "a private room".to_owned(),
        }))
        .await
        .expect_err("refused");
    assert!(matches!(error, ZapStreamError::Invalid(_)));
    assert!(error.to_string().starts_with("room: String should match"));
    assert!(!error.to_string().contains("a private room"));
    stream.close().await;
    assert_eq!(json!(seen(task).await.frames), json!([[8, 1000]]));
}

#[tokio::test]
async fn one_task_sends_while_another_receives() {
    let frame: String = text_frame(r#"{"type":"error","message":"m"}"#);
    let (address, task) = server(
        SWITCH,
        vec![
            json!(["read"]),
            json!(["send", frame]),
            json!(["read"]),
            json!(["send", "880203e8"]),
        ],
    )
    .await;
    let stream: Arc<ZapStream> = Arc::new(
        ZapStream::connect(options(&address))
            .await
            .expect("connected"),
    );
    let reader: Arc<ZapStream> = Arc::clone(&stream);
    let waiting = tokio::spawn(async move { reader.receive().await });
    tokio::task::yield_now().await;
    let frame = ZapStreamClientFrame::Subscribe(SubscribeFrame {
        room: "*".to_owned(),
    });
    stream.send(&frame).await.expect("sent");
    let received = timeout(PATIENCE, waiting).await.expect("received");
    assert!(received.expect("joined").is_ok());
    drop(stream);
    assert_eq!(seen(task).await.frames.len(), 2);
}

#[tokio::test]
async fn the_key_never_shows() {
    let secret: &str = "do-not-print-me";
    let shown = |url: &str| ZapStreamOptions {
        url: url.to_owned(),
        x_api_key: secret.to_owned(),
        extra_headers: vec![("x-other".to_owned(), secret.to_owned())],
    };
    let refused: ZapStreamOptions = shown(&format!(
        "ws://u:{secret}@{}/ws?t={secret}",
        free_address("127.0.0.4")
    ));
    assert!(!format!("{refused:?}").contains(secret));
    let error: ZapStreamError = ZapStream::connect(refused)
        .await
        .expect_err("nobody listens");
    assert!(matches!(error, ZapStreamError::Connect(_)), "{error}");
    assert!(!chain(&error).contains(secret), "{}", chain(&error));

    let bad_key: ZapStreamOptions = ZapStreamOptions::new(&format!("{secret}\r\nx-injected: 1"));
    let error: ZapStreamError = ZapStream::connect(bad_key).await.expect_err("refused");
    assert_eq!(error.to_string(), "invalid value for the x-api-key header");

    let (address, task) = server(SWITCH, vec![json!(["read"]), json!(["send", "880203e8"])]).await;
    let stream: ZapStream = ZapStream::connect(shown(&format!("ws://{address}/ws?t={secret}")))
        .await
        .expect("connected");
    assert!(!format!("{stream:?}").contains(secret));
    stream.close().await;
    assert!(seen(task).await.raw.contains(secret));
}

#[tokio::test]
async fn a_header_of_the_handshake_is_refused() {
    let error: ZapStreamError = ZapStream::connect(ZapStreamOptions {
        extra_headers: vec![("Host".to_owned(), "elsewhere".to_owned())],
        ..ZapStreamOptions::new("k")
    })
    .await
    .expect_err("refused");
    assert_eq!(
        error.to_string(),
        "the host header belongs to the handshake"
    );
}

#[tokio::test]
async fn wss_starts_tls_with_every_crypto_provider_compiled_in() {
    let listener: TcpListener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let address: String = listener.local_addr().expect("an address").to_string();
    let hello = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("a client");
        socket.read_u8().await.expect("a byte")
    });
    let error: ZapStreamError = ZapStream::connect(ZapStreamOptions {
        url: format!("wss://{address}/ws"),
        ..ZapStreamOptions::new("k")
    })
    .await
    .expect_err("the server is not TLS");
    assert!(matches!(error, ZapStreamError::Connect(_)), "{error}");
    assert_eq!(hello.await.expect("joined"), 0x16, "a TLS handshake record");
}

/// Create a certificate for the IP address `127.0.0.2`, and its key.
async fn certificate(root: &Path) -> (PathBuf, PathBuf) {
    std::fs::create_dir_all(root).expect("a directory");
    let (config, key, cert) = (
        root.join("openssl.cnf"),
        root.join("key.pem"),
        root.join("cert.pem"),
    );
    std::fs::write(
        &config,
        "[req]\ndistinguished_name = name\nx509_extensions = leaf\nprompt = no\n\
         [name]\nCN = zap-api test\n\
         [leaf]\nbasicConstraints = critical, CA:FALSE\nsubjectAltName = IP:127.0.0.2\n",
    )
    .expect("a config");
    let made = Command::new("openssl")
        .args(["req", "-x509", "-nodes", "-days", "2", "-newkey", "ec"])
        .args(["-pkeyopt", "ec_paramgen_curve:P-256"])
        .arg("-config")
        .arg(&config)
        .arg("-keyout")
        .arg(&key)
        .arg("-out")
        .arg(&cert)
        .output()
        .await
        .expect("the openssl command");
    assert!(made.status.success(), "{made:?}");
    (key, cert)
}

/// The client of [`wss_checks_the_certificate_against_the_system_roots`], in a
/// process of its own because the roots come from its environment.
#[tokio::test]
async fn wss_child() {
    let Ok(url) = std::env::var("TEMPEST_ZAP_WSS_URL") else {
        return;
    };
    let deadline = tokio::time::Instant::now() + PATIENCE;
    let result = loop {
        let result = ZapStream::connect(ZapStreamOptions {
            url: url.clone(),
            ..ZapStreamOptions::new("fixture-api-key")
        })
        .await;
        let refused: bool = matches!(&result, Err(error) if chain(error).contains("refused"));
        if !refused || tokio::time::Instant::now() > deadline {
            break result;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    if std::env::var("TEMPEST_ZAP_WSS_EXPECT").expect("set") == "connected" {
        let stream: ZapStream = result.expect("connected");
        let frame: ZapStreamServerFrame = stream.receive().await.expect("a frame");
        assert!(matches!(frame, ZapStreamServerFrame::Error(error) if error.message == "m"));
        stream.close().await;
    } else {
        let error: ZapStreamError = result.expect_err("refused");
        assert!(matches!(error, ZapStreamError::Connect(_)), "{error}");
        assert!(chain(&error).contains("certificate"), "{}", chain(&error));
    }
}

fn chain(error: &ZapStreamError) -> String {
    let mut chain: String = format!("{error:?} {error}");
    let mut source: Option<&dyn Error> = error.source();
    while let Some(cause) = source {
        chain = format!("{chain} {cause:?} {cause}");
        source = cause.source();
    }
    chain
}

#[tokio::test]
async fn wss_checks_the_certificate_against_the_system_roots() {
    let root: PathBuf = Path::new(env!("CARGO_TARGET_TMPDIR")).join("zap-wss");
    let (key, cert) = certificate(&root).await;
    for (host, trusted) in [
        ("127.0.0.2", true),
        ("127.0.0.2", false),
        ("127.0.0.3", true),
    ] {
        let address: String = free_address(host);
        let mut gateway: Child = Command::new("openssl")
            .args(["s_server", "-quiet", "-accept", &address, "-key"])
            .arg(&key)
            .arg("-cert")
            .arg(&cert)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .expect("the openssl command");
        let socket = tokio::io::join(
            gateway.stdout.take().expect("stdout"),
            gateway.stdin.take().expect("stdin"),
        );
        let connected: bool = trusted && host == "127.0.0.2";
        let mut child: Command = Command::new(std::env::current_exe().expect("the test binary"));
        child
            .args(["--exact", "wss_child", "--test-threads=1"])
            .env("TEMPEST_ZAP_WSS_URL", format!("wss://{address}/ws"))
            .env(
                "TEMPEST_ZAP_WSS_EXPECT",
                if connected { "connected" } else { "refused" },
            )
            .env_remove("SSL_CERT_DIR")
            .env_remove("SSL_CERT_FILE")
            .env("NO_PROXY", "*")
            .kill_on_drop(true);
        if trusted {
            child.env("SSL_CERT_FILE", &cert);
        }
        let client = async {
            let output = timeout(PATIENCE * 2, child.output())
                .await
                .expect("the client finished")
                .expect("the client ran");
            assert!(
                output.status.success(),
                "{host} {trusted}: {}",
                String::from_utf8_lossy(&output.stdout)
            );
        };
        if connected {
            let frame: String = text_frame(r#"{"type":"error","message":"m"}"#);
            let steps: Vec<Value> =
                vec![json!(["send", format!("{frame}880203e8")]), json!(["read"])];
            let served = async {
                let seen: Seen = serve(socket, SWITCH.to_owned(), steps).await;
                gateway.kill().await.expect("stopped");
                seen
            };
            let (seen, ()) = tokio::join!(served, client);
            assert_eq!(seen.request["headers"]["x-api-key"], "fixture-api-key");
            assert_eq!(json!(seen.frames), json!([[8, 1000]]));
        } else {
            client.await;
            gateway.kill().await.expect("stopped");
        }
    }
}
