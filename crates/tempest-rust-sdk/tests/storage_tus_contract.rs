//! Contract tests: the tus server answers and stores as Python's
//! `tempest_fastapi_sdk.storage.tus`.
//!
//! `tests/fixtures/storage_tus.json` is recorded by
//! `scripts/python_storage_tus_fixtures.py`: the header codecs, the tus
//! exceptions, and a script of requests to `make_tus_router` over two
//! `LocalTusStore` directories (an owned router at `/api/uploads`, capped at
//! 100 bytes per upload and 32 per chunk, with quotas and an
//! `on_complete`; an anonymous one at `/anon` without expiry), with every
//! answer, the `on_complete` calls and both directories byte for byte after
//! each step, on a scripted clock.

#![cfg(feature = "storage")]

mod storage_support;
mod tus_support;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::Request;
use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use serde_json::{Map, Value, json};
use storage_support::Scratch;
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::storage::{
    LocalTusStore, StorageError, TusRouterOptions, TusStore, TusUpload, encode_upload_metadata,
    http_date, make_tus_router, parse_upload_metadata, sanitize_upload_filename, valid_upload_id,
};
use tempest_rust_sdk::{
    AppError, TusBodyTimeoutException, TusChunkTooSmallException, TusContentTypeException,
    TusIdempotencyKeyReusedException, TusInvalidHeaderException, TusOffsetMismatchException,
    TusQuotaExceededException, TusUploadCompletedException, TusUploadExpiredException,
    TusUploadLockedException, TusUploadNotFoundException, TusUploadTooLargeException,
    TusVersionException,
};
use tower::ServiceExt;
use tus_support::{
    Calls, Script, ScriptClock, current_user_id, fixtures, latin1_text, on_complete, replay,
};

fn models() -> Value {
    fixtures()["models"].clone()
}

#[test]
fn upload_metadata_parses_as_python() {
    for case in models()["metadata"].as_array().expect("metadata") {
        let actual: Value = match parse_upload_metadata(case["header"].as_str()) {
            Ok(pairs) => json!({"ok": pairs}),
            Err(error) => {
                let error: AppError = error.into();
                json!({"error": "TusInvalidHeaderException", "message": format!("400: {}", error.message), "details": error.details})
            }
        };
        assert_eq!(actual, case["result"], "{}", case["header"]);
    }
}

#[test]
fn upload_metadata_encodes_as_python() {
    for case in models()["encode"].as_array().expect("encode") {
        let metadata: IndexMap<String, String> =
            serde_json::from_value(case["metadata"].clone()).expect("pairs");
        assert_eq!(json!(encode_upload_metadata(&metadata)), case["header"]);
    }
}

/// Python's `str.isalnum` drops the vowel signs of Indic scripts (marks
/// with `Other_Alphabetic`), so `किताब` loses two letters; Rust's
/// `char::is_alphanumeric` keeps them (D11).
#[test]
fn file_names_are_sanitized_as_python_but_vowel_signs() {
    for case in models()["filenames"].as_array().expect("filenames") {
        if case["name"] == "\u{915}\u{93f}\u{924}\u{93e}\u{92c}.pdf" {
            assert_eq!(
                case["result"], "\u{915}\u{924}\u{92c}.pdf",
                "Python drops the signs"
            );
            assert_eq!(
                sanitize_upload_filename(case["name"].as_str()).as_deref(),
                Some("\u{915}\u{93f}\u{924}\u{93e}\u{92c}.pdf")
            );
            continue;
        }
        assert_eq!(
            json!(sanitize_upload_filename(case["name"].as_str())),
            case["result"],
            "{}",
            case["name"]
        );
    }
}

/// Python's `$` matches before a final `\n`, so `TUS_UPLOAD_ID_PATTERN`
/// accepts an id ending in a newline; Rust does not (D11).
#[test]
fn upload_ids_are_validated_as_python_but_a_final_newline() {
    for case in models()["ids"].as_array().expect("ids") {
        let upload_id: &str = case["id"].as_str().expect("id");
        if upload_id.ends_with('\n') {
            assert_eq!(case["valid"], true, "Python accepts the final newline");
            assert!(!valid_upload_id(upload_id));
            continue;
        }
        assert_eq!(
            json!(valid_upload_id(upload_id)),
            case["valid"],
            "{upload_id}"
        );
    }
}

#[test]
fn http_dates_match_python() {
    for case in models()["http_date"].as_array().expect("http_date") {
        let moment: DateTime<Utc> =
            DateTime::parse_from_rfc3339(case["moment"].as_str().expect("moment"))
                .expect("moment")
                .with_timezone(&Utc);
        assert_eq!(json!(http_date(moment)), case["header"]);
    }
}

#[test]
fn records_round_trip_as_python() {
    for case in models()["records"].as_array().expect("records") {
        let source: &str = case["foreign"]
            .as_str()
            .or_else(|| case["json"].as_str())
            .expect("json");
        let upload: TusUpload = TusUpload::from_json(source).expect("record");
        assert_eq!(json!(upload.to_json()), case["json"]);
        assert_eq!(json!(upload.completed()), case["completed"]);
        if case.get("filename").is_some() {
            assert_eq!(json!(upload.filename()), case["filename"]);
        }
    }
    assert!(TusUpload::from_json("{\"id\": \"x\"}").is_err());
    assert!(TusUpload::from_json("not json").is_err());
}

#[test]
fn expiry_is_inclusive_as_python() {
    for case in models()["expiry"].as_array().expect("expiry") {
        let at = |name: &str| {
            DateTime::parse_from_rfc3339(case[name].as_str().expect("instant"))
                .expect("instant")
                .with_timezone(&Utc)
        };
        let upload: TusUpload = TusUpload {
            expires_at: Some(at("expires_at")),
            ..TusUpload::new("x".repeat(16), 5, at("expires_at"))
        };
        assert_eq!(json!(upload.is_expired(at("now"))), case["expired"]);
    }
}

fn envelope(name: &str) -> AppError {
    match name {
        "TusBodyTimeoutException" => TusBodyTimeoutException {
            timeout_seconds: 30.0,
        }
        .into(),
        "TusChunkTooSmallException" => TusChunkTooSmallException { min_bytes: 65536 }.into(),
        "TusContentTypeException" => TusContentTypeException.into(),
        "TusIdempotencyKeyReusedException" => TusIdempotencyKeyReusedException.into(),
        "TusInvalidHeaderException" => TusInvalidHeaderException {
            header: "Upload-Length".to_owned(),
        }
        .into(),
        "TusOffsetMismatchException" => TusOffsetMismatchException { offset: 5_242_880 }.into(),
        "TusQuotaExceededException" => TusQuotaExceededException {
            limit: "uploads".to_owned(),
            max: 20,
        }
        .into(),
        "TusUploadCompletedException" => TusUploadCompletedException { offset: 5_242_880 }.into(),
        "TusUploadExpiredException" => TusUploadExpiredException.into(),
        "TusUploadLockedException" => TusUploadLockedException.into(),
        "TusUploadNotFoundException" => TusUploadNotFoundException.into(),
        "TusUploadTooLargeException" => TusUploadTooLargeException {
            max_bytes: 104_857_600,
        }
        .into(),
        "TusVersionException" => TusVersionException {
            supported: vec!["1.0.0".to_owned()],
        }
        .into(),
        other => panic!("unknown exception {other}"),
    }
}

#[test]
fn every_tus_exception_answers_python_envelope() {
    let recorded: Value = fixtures()["exceptions"].clone();
    let cases: &Vec<Value> = recorded.as_array().expect("exceptions");
    assert_eq!(cases.len(), 13);
    for case in cases {
        let error: AppError = envelope(case["name"].as_str().expect("name"));
        assert_eq!(json!(error.status_code), case["status"], "{}", case["name"]);
        assert_eq!(json!(error.envelope()), case["body"], "{}", case["name"]);
    }
}

/// Every file under `root`, by relative path, as Latin-1 text.
fn tree(root: &Path) -> Value {
    fn walk(root: &Path, directory: &Path, found: &mut BTreeMap<String, String>) {
        let Ok(entries) = std::fs::read_dir(directory) else {
            return;
        };
        for entry in entries {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                walk(root, &path, found);
            } else {
                let relative: String = path
                    .strip_prefix(root)
                    .expect("inside")
                    .to_string_lossy()
                    .replace('\\', "/");
                found.insert(relative, latin1_text(&std::fs::read(&path).expect("read")));
            }
        }
    }
    let mut found: BTreeMap<String, String> = BTreeMap::new();
    walk(root, root, &mut found);
    json!(found)
}

struct Local {
    script_app: Router,
    clock: ScriptClock,
    calls: Calls,
    owned: Arc<dyn TusStore>,
    anonymous: Arc<dyn TusStore>,
}

fn local_app(root: &Path) -> Local {
    let clock: ScriptClock = ScriptClock::new();
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let owned: Arc<dyn TusStore> = Arc::new(LocalTusStore::new(root.join("owned")));
    let anonymous: Arc<dyn TusStore> = Arc::new(LocalTusStore::new(root.join("anon")));
    let app: Router = Router::new()
        .merge(make_tus_router(
            Arc::clone(&owned),
            TusRouterOptions {
                max_size: 100,
                max_chunk_size: 32,
                current_user_id: Some(current_user_id()),
                on_complete: Some(on_complete(Arc::clone(&calls))),
                max_uploads_per_owner: Some(3),
                max_bytes_per_owner: Some(150),
                clock: clock.wall(),
                ..TusRouterOptions::default()
            },
        ))
        .merge(make_tus_router(
            Arc::clone(&anonymous),
            TusRouterOptions {
                prefix: "/anon".to_owned(),
                expiration: None,
                clock: clock.wall(),
                ..TusRouterOptions::default()
            },
        ));
    Local {
        script_app: register_exception_handlers(app, ExceptionHandlerOptions::default()),
        clock,
        calls,
        owned,
        anonymous,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn every_request_and_stored_file_matches_fastapi() {
    let scratch: Scratch = Scratch::new("tus");
    let local: Local = local_app(scratch.path());
    let script: Script<'_> = Script {
        app: local.script_app,
        clock: local.clock,
        calls: local.calls,
        stores: BTreeMap::from([("owner", local.owned), ("anon", local.anonymous)]),
    };
    let steps: Vec<Value> = fixtures()["local"]["steps"]
        .as_array()
        .expect("steps")
        .clone();
    let root: &Path = scratch.path();
    let failures: Vec<String> = replay(&script, &steps, || async move {
        json!({"owned": tree(&root.join("owned")), "anon": tree(&root.join("anon"))})
    })
    .await;
    assert!(
        failures.is_empty(),
        "{} of {} steps differ:\n{}",
        failures.len(),
        steps.len(),
        failures.join("\n")
    );
}

fn store_outcome<T: serde::Serialize>(result: Result<T, StorageError>) -> Value {
    match result {
        Ok(value) => json!({"ok": value}),
        Err(StorageError::Invalid(message)) => {
            json!({"error": "ValueError", "message": message})
        }
        Err(StorageError::Io(error)) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            json!({"error": "FileExistsError", "message": null})
        }
        Err(other) => json!({"error": other.to_string()}),
    }
}

/// `LocalTusStore` called directly, as the recorder calls Python's: a
/// rewrite cuts what an earlier write left past the offset, a short stream
/// fails after writing what it had, and malformed ids and digests are
/// refused or treated as absent.
#[tokio::test]
async fn store_calls_match_python() {
    let scratch: Scratch = Scratch::new("tus-calls");
    let root: &Path = scratch.path();
    let store: LocalTusStore = LocalTusStore::new(root);
    let mut upload: TusUpload =
        TusUpload::new("tusupload00000000000000000000001", 10, tus_support::start());
    let digest: String = "a".repeat(64);
    let mut actual: Vec<Value> = Vec::new();
    let mut record = |op: &str, outcome: Value| {
        actual.push(json!({"op": op, "outcome": outcome, "state": tree(root)}));
    };
    record("create", store_outcome(store.create(&upload).await));
    for (op, offset, data, size) in [
        ("write 10 at 0", 0, &b"abcdefghij"[..], 10),
        ("rewrite 3 at 0", 0, &b"xyz"[..], 3),
        ("write 3 at 2", 2, &b"QRSTUV"[..], 3),
        ("short stream", 5, &b"ab"[..], 5),
    ] {
        upload.offset = offset;
        let mut reader: &[u8] = data;
        record(
            op,
            store_outcome(store.write(&upload, &mut reader, size).await),
        );
    }
    record("create again", store_outcome(store.create(&upload).await));
    record(
        "data_path invalid",
        store_outcome(
            store
                .data_path("../x")
                .map(|path| path.display().to_string()),
        ),
    );
    record(
        "save invalid",
        store_outcome(
            store
                .save(&TusUpload::new("bad/id", 1, tus_support::start()))
                .await,
        ),
    );
    record(
        "remember invalid digest",
        store_outcome(store.remember_idempotent("abc", &upload.id).await),
    );
    record(
        "remember",
        store_outcome(store.remember_idempotent(&digest, &upload.id).await),
    );
    record(
        "find invalid digest",
        store_outcome(store.find_idempotent(&"A".repeat(64)).await),
    );
    record("find", store_outcome(store.find_idempotent(&digest).await));
    let mut stream = store.stream(&upload.id, 4).await.expect("stream");
    let mut chunks: Vec<String> = Vec::new();
    while let Some(chunk) = stream.next_chunk().await {
        chunks.push(latin1_text(&chunk.expect("chunk")));
    }
    record("stream by 4", json!({"ok": chunks}));
    record("list_ids", store_outcome(store.list_ids().await));
    record(
        "load malformed",
        store_outcome(
            store
                .load("../x")
                .await
                .map(|upload| upload.map(|upload| upload.id)),
        ),
    );
    record("delete", store_outcome(store.delete(&upload.id).await));
    record(
        "delete again",
        store_outcome(store.delete(&upload.id).await),
    );
    assert_eq!(json!(actual), fixtures()["store"]);
}

fn patch_request(upload_id: &str, body: Body) -> Request<Body> {
    Request::builder()
        .method("PATCH")
        .uri(format!("/api/uploads/{upload_id}"))
        .header("tus-resumable", "1.0.0")
        .header("content-type", "application/offset+octet-stream")
        .header("upload-offset", "0")
        .body(body)
        .expect("request")
}

async fn created(app: &Router) -> String {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/uploads")
                .header("tus-resumable", "1.0.0")
                .header("upload-length", "10")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("infallible");
    assert_eq!(response.status(), 201);
    response.headers()["location"]
        .to_str()
        .expect("location")
        .rsplit('/')
        .next()
        .expect("id")
        .to_owned()
}

fn plain_app(store: &Arc<dyn TusStore>, options: TusRouterOptions) -> Router {
    register_exception_handlers(
        make_tus_router(Arc::clone(store), options),
        ExceptionHandlerOptions::default(),
    )
}

async fn json_body(response: axum::response::Response) -> (u16, Map<String, Value>, Value) {
    let status: u16 = response.status().as_u16();
    let headers: Map<String, Value> = response
        .headers()
        .iter()
        .map(|(name, value)| {
            (
                name.as_str().to_owned(),
                json!(value.to_str().expect("ascii")),
            )
        })
        .collect();
    let body: Bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    (status, headers, body)
}

/// A `PATCH` while another request holds the upload answers `409
/// TUS_UPLOAD_LOCKED` without reading the body (the recorder cannot hold
/// the lock across `TestClient`; the envelope is pinned above).
#[tokio::test]
async fn a_held_upload_answers_locked() {
    let scratch: Scratch = Scratch::new("tus-lock");
    let store: Arc<dyn TusStore> = Arc::new(LocalTusStore::new(scratch.path()));
    let app: Router = plain_app(&store, TusRouterOptions::default());
    let upload_id: String = created(&app).await;
    let guard = store.locks().try_hold(&upload_id).expect("free");
    let (status, headers, body) = json_body(
        app.clone()
            .oneshot(patch_request(&upload_id, Body::from("abc")))
            .await
            .expect("infallible"),
    )
    .await;
    assert_eq!(status, 409);
    assert_eq!(headers["tus-resumable"], "1.0.0");
    assert_eq!(body["code"], "TUS_UPLOAD_LOCKED");
    assert!(
        store
            .purge_expired(Some(DateTime::<Utc>::MAX_UTC))
            .await
            .expect("purge")
            .is_empty()
    );
    drop(guard);
    let response = app
        .oneshot(patch_request(&upload_id, Body::from("abc")))
        .await
        .expect("infallible");
    assert_eq!(response.status(), 204);
    assert_eq!(response.headers()["upload-offset"], "3");
}

/// A body that stops arriving answers `408` and stores nothing.
#[tokio::test]
async fn a_stalled_body_times_out() {
    let scratch: Scratch = Scratch::new("tus-timeout");
    let store: Arc<dyn TusStore> = Arc::new(LocalTusStore::new(scratch.path()));
    let app: Router = plain_app(
        &store,
        TusRouterOptions {
            body_read_timeout: Duration::from_millis(50),
            ..TusRouterOptions::default()
        },
    );
    let upload_id: String = created(&app).await;
    let (sender, receiver) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(1);
    sender
        .send(Ok(Bytes::from_static(b"ab")))
        .await
        .expect("send");
    let (status, headers, body) = json_body(
        app.clone()
            .oneshot(patch_request(&upload_id, Body::new(Fed(receiver))))
            .await
            .expect("infallible"),
    )
    .await;
    drop(sender);
    assert_eq!(status, 408);
    assert_eq!(headers["tus-resumable"], "1.0.0");
    assert_eq!(
        body,
        json!({"detail": "The chunk body stopped arriving", "code": "TUS_BODY_READ_TIMEOUT", "details": {"timeout_seconds": 0.05}})
    );
    assert_eq!(
        store
            .load(&upload_id)
            .await
            .expect("load")
            .expect("upload")
            .offset,
        0
    );
}

/// A body that fails mid-chunk (the client went away) answers a bare
/// `400` with `Tus-Resumable`, as Python's `ClientDisconnect` branch, and
/// stores nothing.
#[tokio::test]
async fn a_broken_body_answers_a_bare_400() {
    let scratch: Scratch = Scratch::new("tus-disconnect");
    let store: Arc<dyn TusStore> = Arc::new(LocalTusStore::new(scratch.path()));
    let app: Router = plain_app(&store, TusRouterOptions::default());
    let upload_id: String = created(&app).await;
    let (sender, receiver) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(2);
    sender
        .send(Ok(Bytes::from_static(b"ab")))
        .await
        .expect("send");
    sender
        .send(Err(std::io::Error::other("connection reset")))
        .await
        .expect("send");
    let response = app
        .oneshot(patch_request(&upload_id, Body::new(Fed(receiver))))
        .await
        .expect("infallible");
    assert_eq!(response.status(), 400);
    assert_eq!(response.headers()["tus-resumable"], "1.0.0");
    let body: Bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    assert!(body.is_empty());
    assert_eq!(
        store
            .load(&upload_id)
            .await
            .expect("load")
            .expect("upload")
            .offset,
        0
    );
}

/// A chunk past the 1 MiB memory spool lands in a temporary file and is
/// stored whole.
#[tokio::test]
async fn a_large_chunk_is_spooled_and_stored() {
    let scratch: Scratch = Scratch::new("tus-spool");
    let store: Arc<dyn TusStore> = Arc::new(LocalTusStore::new(scratch.path()));
    let app: Router = plain_app(&store, TusRouterOptions::default());
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/uploads")
                .header("tus-resumable", "1.0.0")
                .header("upload-length", (3 * 1024 * 1024).to_string())
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("infallible");
    let upload_id: String = response.headers()["location"]
        .to_str()
        .expect("location")
        .rsplit('/')
        .next()
        .expect("id")
        .to_owned();
    let data: Vec<u8> = (0..3 * 1024 * 1024)
        .map(|index: usize| u8::try_from(index % 251).expect("below 251"))
        .collect();
    let response = app
        .oneshot(patch_request(&upload_id, Body::from(data.clone())))
        .await
        .expect("infallible");
    assert_eq!(response.status(), 204);
    let stored: Vec<u8> = store
        .stream(&upload_id, 1 << 20)
        .await
        .expect("stream")
        .read_all()
        .await
        .expect("read");
    assert_eq!(stored, data);
}

/// The store refuses what Python's raises `ValueError` for.
#[tokio::test]
async fn the_local_store_refuses_malformed_ids_and_digests() {
    let scratch: Scratch = Scratch::new("tus-store");
    let store: LocalTusStore = LocalTusStore::new(scratch.path());
    assert!(store.data_path("../x").is_err());
    assert!(store.load("../x").await.expect("load").is_none());
    assert!(
        store
            .find_idempotent("not-a-digest")
            .await
            .expect("find")
            .is_none()
    );
    assert!(
        store
            .remember_idempotent("not-a-digest", &"a".repeat(16))
            .await
            .is_err()
    );
    let upload: TusUpload = TusUpload::new("bad/id", 1, tus_support::start());
    assert!(store.save(&upload).await.is_err());
    store.delete("../x").await.expect("absent is fine");
    assert!(store.list_ids().await.expect("list").is_empty());
}

/// A request body fed by a channel: it stalls while the sender is quiet.
struct Fed(tokio::sync::mpsc::Receiver<Result<Bytes, std::io::Error>>);

impl http_body::Body for Fed {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Bytes>, std::io::Error>>> {
        self.0
            .poll_recv(context)
            .map(|item| item.map(|chunk| chunk.map(http_body::Frame::data)))
    }
}
