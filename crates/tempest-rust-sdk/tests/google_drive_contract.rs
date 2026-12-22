//! Contract tests: the Google Drive upload backend matches Python v1.0.0.
//!
//! `tests/fixtures/google_drive.json` is recorded by
//! `scripts/python_google_drive_fixtures.py` against a scripted transport.
//! Here the same replies come from a local server, and the requests it
//! receives must be the ones Python sent, byte for byte.

#![cfg(feature = "google-drive")]

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use axum::body::{Body, Bytes};
use chrono::TimeDelta;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tempest_rust_sdk::core::{BoxError, BoxFuture};
use tempest_rust_sdk::http_client::{HttpClient, HttpClientOptions};
use tempest_rust_sdk::integrations::storage::google_drive::{
    APP_PROPERTY_MAX_BYTES, ASSERTION_LIFETIME_SECONDS, AccessTokenProvider,
    DEFAULT_HTTP_TIMEOUT_SECONDS, DEFAULT_MAX_RETRIES, DEFAULT_UPLOAD_CHUNK_SIZE,
    DRIVE_API_BASE_URL, DRIVE_FILE_SCOPE, DRIVE_SCOPE, DRIVE_UPLOAD_BASE_URL, FILE_FIELDS,
    GOOGLE_DRIVE_BACKEND, GOOGLE_TOKEN_URI, GoogleDriveClient, GoogleDriveClientOptions,
    GoogleDriveConfigError, GoogleDriveError, GoogleDriveFile, GoogleDriveListOptions,
    GoogleDriveUploadStorage, GoogleDriveUploadStorageOptions, GoogleDriveWriteOptions,
    JWT_BEARER_GRANT_TYPE, RATE_LIMIT_REASONS, RESUME_INCOMPLETE, RETRY_AFTER_STATUSES,
    RETRYABLE_STATUSES, ServiceAccountCredentials, ServiceAccountTokenProvider,
    ServiceAccountTokenProviderOptions, TEMPEST_KEY_PROPERTY, TOKEN_REFRESH_MARGIN_SECONDS,
    UPLOAD_CHUNK_GRANULARITY, UPLOAD_SESSION_NOT_FOUND_REASON, escape_query_value,
};
use tempest_rust_sdk::integrations::storage::{UploadResult, UploadStorage};
use tempest_rust_sdk::{AppError, GoogleDriveException};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const FIXTURES: &str = include_str!("fixtures/google_drive.json");

const HEADERS: [&str; 6] = [
    "authorization",
    "accept",
    "content-type",
    "content-length",
    "content-range",
    "x-upload-content-type",
];

/// Fill the key placeholders of a fixture value.
fn expand(value: &Value, key: &str) -> Value {
    match value {
        Value::String(text) => Value::from(
            text.replace("{key}", key)
                .replace("{escaped_key}", &key.replace('\n', "\\n")),
        ),
        Value::Array(items) => items.iter().map(|item| expand(item, key)).collect(),
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(name, item)| (name.clone(), expand(item, key)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn fixtures() -> Value {
    let raw: Value = serde_json::from_str(FIXTURES).expect("fixture is valid JSON");
    expand(&raw, raw["key"].as_str().expect("key"))
}

fn text(value: &Value) -> &str {
    value.as_str().expect("string")
}

fn list(value: &Value) -> &Vec<Value> {
    value.as_array().expect("array")
}

fn size(value: &Value) -> usize {
    usize::try_from(value.as_u64().expect("integer")).expect("usize")
}

/// A local HTTP/1.1 server that answers `replies` in order, one connection
/// each, and keeps what it got. A `drop` reply closes the connection.
struct Server {
    url: String,
    sent: Arc<Mutex<Vec<Value>>>,
}

impl Server {
    async fn start(replies: Vec<Value>) -> Self {
        let listener: TcpListener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let url: String = format!("http://{}", listener.local_addr().expect("address"));
        let sent: Arc<Mutex<Vec<Value>>> = Arc::default();
        let (kept, server): (Arc<Mutex<Vec<Value>>>, String) = (Arc::clone(&sent), url.clone());
        tokio::spawn(async move {
            let mut replies = replies.into_iter();
            while let Ok((mut stream, _)) = listener.accept().await {
                let Some(request) = Self::read(&mut stream).await else {
                    continue;
                };
                kept.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(request);
                let reply: Value = replies
                    .next()
                    .unwrap_or_else(|| json!({"status": 599, "body": "unscripted"}));
                if reply.get("drop").is_some() {
                    continue;
                }
                let body: &str = reply["body"].as_str().unwrap_or_default();
                let mut head: String = format!(
                    "HTTP/1.1 {} X\r\nconnection: close\r\n",
                    size(&reply["status"])
                );
                if reply["status"] != 204 {
                    head = format!("{head}content-length: {}\r\n", body.len());
                }
                for (name, value) in reply["headers"].as_object().into_iter().flatten() {
                    let value: String = text(value).replace("{server}", &server);
                    head = format!("{head}{name}: {value}\r\n");
                }
                let _ = stream
                    .write_all(format!("{head}\r\n{body}").as_bytes())
                    .await;
                let _ = stream.shutdown().await;
            }
        });
        Self { url, sent }
    }

    async fn read(stream: &mut TcpStream) -> Option<Value> {
        let mut data: Vec<u8> = Vec::new();
        let split: usize = loop {
            if let Some(at) = data.windows(4).position(|window| window == b"\r\n\r\n") {
                break at;
            }
            if stream.read_buf(&mut data).await.ok()? == 0 {
                return None;
            }
        };
        let head: String = String::from_utf8(data[..split].to_vec()).ok()?;
        let mut body: Vec<u8> = data.split_off(split + 4);
        let mut lines = head.split("\r\n");
        let mut first = lines.next()?.split(' ');
        let got: Vec<(String, String)> = lines
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.to_ascii_lowercase(), value.trim().to_owned()))
            .collect();
        let headers: Map<String, Value> = HEADERS
            .iter()
            .filter_map(|wanted| got.iter().find(|(name, _)| name == wanted))
            .map(|(name, value)| (name.clone(), Value::from(value.as_str())))
            .collect();
        let length: usize = headers
            .get("content-length")
            .map_or(0, |length| text(length).parse().expect("length"));
        while body.len() < length {
            if stream.read_buf(&mut body).await.ok()? == 0 {
                return None;
            }
        }
        let shown: Value = if body.len() > 1000 {
            let digest: Vec<String> = Sha256::digest(&body)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            json!([body.len(), digest.concat()])
        } else {
            Value::from(String::from_utf8(body).ok()?)
        };
        Some(
            json!({"method": first.next()?, "target": first.next()?, "headers": headers, "body": shown}),
        )
    }

    fn sent(&self) -> Vec<Value> {
        self.sent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

struct StaticToken;

impl AccessTokenProvider for StaticToken {
    fn access_token(&self) -> BoxFuture<'_, Result<String, GoogleDriveException>> {
        Box::pin(async { Ok("test-token".to_owned()) })
    }
}

fn http() -> HttpClient {
    HttpClient::new(HttpClientOptions::default()).expect("client")
}

/// A backend on `server`, and the delays it slept.
fn backend(server: &Server, case: &Value) -> (GoogleDriveUploadStorage, Arc<Mutex<Vec<f64>>>) {
    let slept: Arc<Mutex<Vec<f64>>> = Arc::default();
    let kept: Arc<Mutex<Vec<f64>>> = Arc::clone(&slept);
    let client: GoogleDriveClient = GoogleDriveClient::new(
        Arc::new(StaticToken),
        http(),
        GoogleDriveClientOptions {
            principal_email: case.get("principal").map_or_else(
                || Some("uploader@demo-project.iam.gserviceaccount.com".to_owned()),
                |email| email.as_str().map(str::to_owned),
            ),
            chunk_size: case.get("chunk_size").map_or(256 * 1024, size),
            max_retries: case
                .get("max_retries")
                .map_or(3, |retries| u32::try_from(size(retries)).expect("retries")),
            sleep: Arc::new(move |delay| {
                kept.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(delay.as_secs_f64());
                Box::pin(async {})
            }),
            api_base_url: format!("{}/drive/v3/", server.url),
            upload_base_url: format!("{}/upload/drive/v3", server.url),
            ..GoogleDriveClientOptions::default()
        },
    )
    .expect("options");
    let storage: GoogleDriveUploadStorage = GoogleDriveUploadStorage::new(
        client,
        case["folder_id"].as_str().unwrap_or("folder-123"),
        case["drive_id"].as_str().map(str::to_owned),
    )
    .expect("folder");
    (storage, slept)
}

fn chunks(parts: &Value) -> Body {
    let chunks: Vec<Result<Bytes, BoxError>> = parts
        .as_array()
        .into_iter()
        .flatten()
        .map(|part| Ok(Bytes::from(text(&part[0]).repeat(size(&part[1])))))
        .collect();
    Body::from_stream(futures_util::stream::iter(chunks))
}

fn write_options(case: &Value) -> GoogleDriveWriteOptions {
    let mut options: GoogleDriveWriteOptions = GoogleDriveWriteOptions::default();
    let kwargs: &Value = &case["kwargs"];
    if let Some(content_type) = kwargs["content_type"].as_str() {
        content_type.clone_into(&mut options.content_type);
    }
    if let Some(metadata) = kwargs.get("metadata") {
        options.metadata = serde_json::from_value(metadata.clone()).expect("metadata");
    }
    options.max_size_bytes = kwargs["max_size_bytes"].as_u64();
    if let Some(prefix) = case["validator"].as_str().map(str::to_owned) {
        options.validator = Some(Arc::new(move |head| head.starts_with(prefix.as_bytes())));
    }
    options
}

fn file(file: &GoogleDriveFile) -> Value {
    json!({
        "id": file.id,
        "name": file.name,
        "mime_type": file.mime_type,
        "size": file.size,
        "web_view_link": file.web_view_link,
        "app_properties": file.app_properties,
    })
}

fn files(found: &[GoogleDriveFile]) -> Value {
    found.iter().map(file).collect()
}

fn stored(result: &UploadResult) -> Value {
    json!({"key": result.key, "size": result.size, "path": result.path, "url": result.url})
}

fn app(error: impl Into<AppError>) -> Value {
    let error: AppError = error.into();
    json!({"app": {
        "status": error.status_code,
        "code": error.code,
        "message": error.message,
        "details": error.details,
    }})
}

fn failure(error: GoogleDriveError) -> Value {
    match error {
        GoogleDriveError::ReservedMetadata(message) => json!({"error": message}),
        other => app(other),
    }
}

async fn call(storage: &GoogleDriveUploadStorage, case: &Value) -> Result<Value, GoogleDriveError> {
    let key: &str = text(&case["key"]);
    Ok(match text(&case["call"]) {
        "write_stream" => stored(
            &storage
                .write_stream(key, chunks(&case["parts"]), write_options(case))
                .await?,
        ),
        "exists" => json!(storage.exists(key).await?),
        "delete" => json!(storage.delete(key).await?),
        "web_view_link" => json!(storage.web_view_link(key).await?),
        "find" => files(&storage.find(key).await?),
        "get_file" => file(&storage.client().get_file(key).await?),
        "list_files" => files(
            &storage
                .client()
                .list_files(
                    key,
                    GoogleDriveListOptions {
                        page_size: 7,
                        ..GoogleDriveListOptions::default()
                    },
                )
                .await?,
        ),
        other => panic!("unknown call {other}"),
    })
}

#[test]
fn constants_match_python() {
    let fixture: Value = fixtures();
    assert_eq!(
        json!({
            "APP_PROPERTY_MAX_BYTES": APP_PROPERTY_MAX_BYTES,
            "ASSERTION_LIFETIME_SECONDS": ASSERTION_LIFETIME_SECONDS,
            "DEFAULT_HTTP_TIMEOUT_SECONDS": DEFAULT_HTTP_TIMEOUT_SECONDS,
            "DEFAULT_MAX_RETRIES": DEFAULT_MAX_RETRIES,
            "DEFAULT_UPLOAD_CHUNK_SIZE": DEFAULT_UPLOAD_CHUNK_SIZE,
            "DRIVE_API_BASE_URL": DRIVE_API_BASE_URL,
            "DRIVE_FILE_SCOPE": DRIVE_FILE_SCOPE,
            "DRIVE_SCOPE": DRIVE_SCOPE,
            "DRIVE_UPLOAD_BASE_URL": DRIVE_UPLOAD_BASE_URL,
            "FILE_FIELDS": FILE_FIELDS,
            "GOOGLE_DRIVE_BACKEND": GOOGLE_DRIVE_BACKEND,
            "GOOGLE_TOKEN_URI": GOOGLE_TOKEN_URI,
            "JWT_BEARER_GRANT_TYPE": JWT_BEARER_GRANT_TYPE,
            "RESUME_INCOMPLETE": RESUME_INCOMPLETE,
            "TEMPEST_KEY_PROPERTY": TEMPEST_KEY_PROPERTY,
            "TOKEN_REFRESH_MARGIN_SECONDS": TOKEN_REFRESH_MARGIN_SECONDS,
            "UPLOAD_CHUNK_GRANULARITY": UPLOAD_CHUNK_GRANULARITY,
            "UPLOAD_SESSION_NOT_FOUND_REASON": UPLOAD_SESSION_NOT_FOUND_REASON,
            "RATE_LIMIT_REASONS": RATE_LIMIT_REASONS,
            "RETRYABLE_STATUSES": RETRYABLE_STATUSES,
            "RETRY_AFTER_STATUSES": RETRY_AFTER_STATUSES,
        }),
        fixture["constants"]
    );
    let client: GoogleDriveClientOptions = GoogleDriveClientOptions::default();
    let storage: GoogleDriveUploadStorageOptions = GoogleDriveUploadStorageOptions::default();
    assert_eq!(client.chunk_size, storage.chunk_size);
    assert_eq!(
        json!({
            "chunk_size": client.chunk_size,
            "max_retries": client.max_retries,
            "backoff_base_seconds": client.backoff_base_seconds,
            "backoff_max_seconds": client.backoff_max_seconds,
            "api_base_url": client.api_base_url,
            "upload_base_url": client.upload_base_url,
            "page_size": GoogleDriveListOptions::default().page_size,
            "content_type": GoogleDriveWriteOptions::default().content_type,
            "scopes": storage.scopes,
        }),
        fixture["defaults"]
    );
}

#[test]
fn credentials_match_python() {
    let fixture: Value = fixtures();
    assert_eq!(list(&fixture["credentials"]).len(), 18);
    for case in list(&fixture["credentials"]) {
        let answer: Value = match ServiceAccountCredentials::from_json(text(&case[0])) {
            Ok(parsed) => json!({"ok": {
                "client_email": parsed.client_email,
                "private_key": parsed.private_key,
                "private_key_id": parsed.private_key_id,
                "token_uri": parsed.token_uri,
            }}),
            Err(error) => json!({"error": error.to_string()}),
        };
        assert_eq!(answer, case[1]);
    }
}

#[test]
fn refusals_match_python() {
    let fixture: Value = fixtures();
    assert_eq!(list(&fixture["config"]).len(), 11);
    for case in list(&fixture["config"]) {
        let defaults: GoogleDriveUploadStorageOptions = GoogleDriveUploadStorageOptions::default();
        let given: &Value = &case[0];
        let options: GoogleDriveUploadStorageOptions = GoogleDriveUploadStorageOptions {
            folder_id: text(&given["folder_id"]).to_owned(),
            credentials_json: given["credentials_json"].as_str().map(str::to_owned),
            scopes: given.get("scopes").map_or(defaults.scopes, |scopes| {
                serde_json::from_value(scopes.clone()).expect("scopes")
            }),
            chunk_size: given.get("chunk_size").map_or(defaults.chunk_size, size),
            ..GoogleDriveUploadStorageOptions::default()
        };
        let refused: Option<String> = GoogleDriveUploadStorage::from_service_account(options)
            .err()
            .map(|error| error.to_string());
        assert_eq!(json!(refused), case[1]);
    }
}

#[test]
fn escapes_and_files_match_python() {
    let fixture: Value = fixtures();
    for case in list(&fixture["escapes"]) {
        assert_eq!(escape_query_value(text(&case[0])), text(&case[1]));
    }
    for case in list(&fixture["files"]) {
        let answer: Value =
            match GoogleDriveFile::from_resource(case[0].as_object().expect("object")) {
                Ok(parsed) => json!({"ok": file(&parsed)}),
                Err(error) => app(error),
            };
        assert_eq!(answer, case[1], "{}", case[0]);
    }
}

#[tokio::test]
async fn tokens_match_python() {
    let fixture: Value = fixtures();
    assert_eq!(list(&fixture["tokens"]).len(), 25);
    for case in list(&fixture["tokens"]) {
        let name: &str = text(&case["name"]);
        let server: Server = Server::start(list(&case["replies"]).clone()).await;
        let mut info: Map<String, Value> = fixture["info"].as_object().expect("info").clone();
        info.extend(case["info"].as_object().cloned().unwrap_or_default());
        info.insert(
            "token_uri".to_owned(),
            Value::from(format!("{}/token", server.url)),
        );
        let now: Arc<Mutex<f64>> = Arc::default();
        let clock: Arc<Mutex<f64>> = Arc::clone(&now);
        let provider: ServiceAccountTokenProvider = ServiceAccountTokenProvider::new(
            ServiceAccountCredentials::from_info(&info).expect("info"),
            http(),
            ServiceAccountTokenProviderOptions {
                refresh_margin_seconds: case["margin"]
                    .as_f64()
                    .unwrap_or(TOKEN_REFRESH_MARGIN_SECONDS),
                clock: Arc::new(move || *clock.lock().unwrap_or_else(PoisonError::into_inner)),
                ..ServiceAccountTokenProviderOptions::default()
            },
        )
        .expect("provider");
        let mut answers: Vec<Value> = Vec::new();
        for at in list(&case["at"]) {
            *now.lock().unwrap_or_else(PoisonError::into_inner) = at.as_f64().expect("time");
            answers.push(match provider.access_token().await {
                Ok(token) => json!({"ok": token}),
                Err(error) => app(error),
            });
        }
        assert_eq!(json!(answers), case["answers"], "{name}");
        let sent: Vec<Value> = server
            .sent()
            .into_iter()
            .map(|mut request| {
                let body: String = text(&request["body"]).to_owned();
                let (form, assertion) = body.split_once("&assertion=").expect("assertion");
                assert_eq!(assertion.split('.').count(), 3, "{name}");
                request["body"] = Value::from(format!("{form}&assertion=ASSERTION"));
                request["headers"]
                    .as_object_mut()
                    .expect("headers")
                    .shift_remove("content-length");
                request
            })
            .collect();
        assert_eq!(json!(sent), case["sent"], "{name}");
        assert!(!format!("{provider:?}{answers:?}").contains("MIIE"));
    }
}

#[tokio::test]
async fn calls_match_python() {
    let fixture: Value = fixtures();
    assert_eq!(list(&fixture["calls"]).len(), 104);
    for case in list(&fixture["calls"]) {
        let name: &str = text(&case["name"]);
        if case.get("python_bug").is_some() || case["call"] == "presigned_url" {
            continue;
        }
        let server: Server =
            Server::start(case["replies"].as_array().cloned().unwrap_or_default()).await;
        let (storage, slept) = backend(&server, case);
        let (key, answer): (&str, Value) = match call(&storage, case).await {
            Ok(answer) => ("ok", answer),
            Err(error) => match failure(error) {
                Value::Object(mut failed) if failed.contains_key("app") => {
                    ("app", failed.remove("app").unwrap_or_default())
                }
                failed => ("error", failed["error"].clone()),
            },
        };
        assert_eq!(Some(&answer), case.get(key), "{name}");
        assert_eq!(json!(server.sent()), case["sent"], "{name}");
        assert_eq!(
            json!(*slept.lock().unwrap_or_else(PoisonError::into_inner)),
            case["slept"],
            "{name}"
        );
    }
}

/// The case Python gets wrong: a `308` naming bytes that were never sent
/// makes it skip them and report success. Here the upload fails.
#[tokio::test]
async fn an_overrun_is_refused_where_python_drops_bytes() {
    let fixture: Value = fixtures();
    let case: &Value = list(&fixture["calls"])
        .iter()
        .find(|case| case["name"] == "overrun")
        .expect("case");
    assert!(case.get("ok").is_some());
    assert_eq!(
        case["sent"][3]["headers"]["content-range"],
        "bytes 262149-262153/262154"
    );
    let server: Server = Server::start(list(&case["replies"]).clone()).await;
    let (storage, _) = backend(&server, case);
    let error: GoogleDriveError = call(&storage, case).await.expect_err("overrun");
    assert_eq!(
        error.drive().and_then(|error| error.reason.as_deref()),
        Some("upload_range_overrun")
    );
    assert_eq!(server.sent().len(), 3);
}

#[tokio::test]
async fn presigned_urls_are_refused_and_the_trait_answers_none() {
    let fixture: Value = fixtures();
    let case: &Value = list(&fixture["calls"])
        .iter()
        .find(|case| case["call"] == "presigned_url")
        .expect("case");
    let server: Server = Server::start(vec![
        json!({"status": 200, "body": r#"{"files": [{"id": "a", "webViewLink": "https://d/a"}]}"#}),
        json!({"status": 200, "body": "{}"}),
    ])
    .await;
    let (storage, _) = backend(&server, case);
    let refused = storage
        .presigned_url("k", TimeDelta::minutes(5))
        .expect_err("refused");
    assert_eq!(app(refused)["app"], case["app"]);
    let shared: Arc<dyn UploadStorage> = Arc::new(storage);
    assert_eq!(
        shared
            .presigned_url("k", TimeDelta::hours(1))
            .await
            .expect("none"),
        None
    );
    assert_eq!(
        shared.web_view_link("k").await.expect("link").as_deref(),
        Some("https://d/a")
    );
    assert!(!shared.exists("k").await.expect("exists"));
    assert_eq!(shared.local_path("k"), None);
}

#[tokio::test]
async fn the_trait_writes_and_deletes() {
    let server: Server = Server::start(vec![
        json!({"status": 200, "body": "{}"}),
        json!({"status": 200, "headers": {"Location": "{server}/session?upload_id=S1"}}),
        json!({"status": 200, "body": r#"{"id": "a", "size": "5", "webViewLink": "https://d/a"}"#}),
        json!({"status": 200, "body": r#"{"files": [{"id": "a"}]}"#}),
        json!({"status": 204}),
        json!({"status": 404}),
    ])
    .await;
    let (storage, _) = backend(&server, &Value::Null);
    let shared: Arc<dyn UploadStorage> = Arc::new(storage);
    let written: UploadResult = shared
        .write_stream("notes/a.txt", b"hello".to_vec(), "text/plain")
        .await
        .expect("written");
    assert_eq!(
        stored(&written),
        json!({"key": "notes/a.txt", "size": 5, "path": null, "url": "https://d/a"})
    );
    assert_eq!(server.sent()[2]["body"], "hello");
    assert!(shared.delete("notes/a.txt").await.expect("deleted"));
    let error: BoxError = shared.exists("x").await.expect_err("folder");
    assert!(
        error
            .downcast_ref::<GoogleDriveError>()
            .is_some_and(|error| matches!(error, GoogleDriveError::FolderNotFound(_)))
    );
}

#[tokio::test]
async fn concurrent_callers_share_one_exchange() {
    let fixture: Value = fixtures();
    let server: Server = Server::start(vec![
        json!({"status": 200, "body": r#"{"access_token": "one", "expires_in": 3599}"#}),
    ])
    .await;
    let mut info: Map<String, Value> = fixture["info"].as_object().expect("info").clone();
    info.insert("token_uri".to_owned(), Value::from(server.url.as_str()));
    let provider: ServiceAccountTokenProvider = ServiceAccountTokenProvider::new(
        ServiceAccountCredentials::from_info(&info).expect("info"),
        http(),
        ServiceAccountTokenProviderOptions::default(),
    )
    .expect("provider");
    let tokens: Vec<Result<String, GoogleDriveException>> =
        futures_util::future::join_all((0..20).map(|_| provider.access_token())).await;
    assert!(tokens.iter().all(|token| token.as_deref() == Ok("one")));
    assert_eq!(server.sent().len(), 1);
}

/// Sets its flag when dropped, as a caller's stream releasing a file.
struct Released(Arc<AtomicBool>);

impl Drop for Released {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn a_failed_upload_releases_the_stream_and_keeps_its_error() {
    let server: Server = Server::start(vec![json!({"status": 200, "body": "{}"})]).await;
    let (storage, _) = backend(&server, &Value::Null);
    let released: Arc<AtomicBool> = Arc::default();
    let guard: Released = Released(Arc::clone(&released));
    let source = futures_util::stream::iter((0..2).map(move |index| {
        let _held: &Released = &guard;
        if index == 0 {
            return Ok(Bytes::from_static(b"x"));
        }
        Err(AppError {
            status_code: 418,
            code: "TEAPOT".to_owned(),
            ..AppError::default()
        })
    }));
    let error: GoogleDriveError = storage
        .write_stream(
            "k",
            Body::from_stream(source),
            GoogleDriveWriteOptions::default(),
        )
        .await
        .expect_err("source");
    assert!(released.load(Ordering::SeqCst));
    assert_eq!(server.sent().len(), 1);
    assert!(matches!(error, GoogleDriveError::Source(_)));
    assert_eq!(AppError::from(error).code, "TEAPOT");
}

#[tokio::test]
async fn an_injected_client_never_retries_on_its_own() {
    let server: Server = Server::start(vec![json!({"status": 503}), json!({"status": 200})]).await;
    let (storage, _) = backend(&server, &json!({"max_retries": 0}));
    assert!(storage.exists("k").await.is_err());
    assert_eq!(server.sent().len(), 1);
}

#[tokio::test]
async fn a_body_that_is_not_json_is_a_drive_error() {
    let server: Server = Server::start(vec![json!({"status": 200, "body": "<html>"})]).await;
    let (storage, _) = backend(&server, &Value::Null);
    let error: GoogleDriveError = storage.exists("k").await.expect_err("html");
    assert_eq!(
        error.drive().and_then(|error| error.reason.as_deref()),
        Some("malformed_response")
    );
}

#[tokio::test]
async fn a_refused_session_url_is_final_and_never_shown() {
    let server: Server = Server::start(vec![
        json!({"status": 200, "body": "{}"}),
        json!({"status": 200, "headers": {"Location": "not a url upload_id=SECRET"}}),
    ])
    .await;
    let (storage, slept) = backend(&server, &Value::Null);
    let error: GoogleDriveError = storage
        .write_stream("k", Body::from("x"), GoogleDriveWriteOptions::default())
        .await
        .expect_err("url");
    assert!(!format!("{error} {error:?}").contains("SECRET"));
    assert_eq!(
        error.to_string(),
        "Could not reach Google Drive while uploading (InvalidURL)."
    );
    assert!(
        slept
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty()
    );
}

#[tokio::test]
async fn a_server_that_is_down_names_the_connection() {
    let server: Server = Server::start(Vec::new()).await;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let url: String = format!("http://{}", listener.local_addr().expect("address"));
    drop(listener);
    let (storage, slept) = backend(
        &Server {
            url,
            sent: Arc::clone(&server.sent),
        },
        &json!({"max_retries": 1}),
    );
    let error: GoogleDriveError = storage.exists("k").await.expect_err("down");
    assert_eq!(
        error.to_string(),
        "Could not reach Google Drive (ConnectError)."
    );
    assert_eq!(*slept.lock().unwrap_or_else(PoisonError::into_inner), [0.5]);
}

#[test]
fn the_key_file_is_read_and_the_inline_json_wins() {
    let fixture: Value = fixtures();
    let mut info: Value = fixture["info"].clone();
    let inline: String = info.to_string();
    info["client_email"] = Value::from("file@demo.iam.gserviceaccount.com");
    let path: std::path::PathBuf =
        std::env::temp_dir().join(format!("tempest-drive-{}.json", uuid::Uuid::new_v4()));
    std::fs::write(&path, info.to_string()).expect("written");
    let read = ServiceAccountCredentials::load(Some(&path), Some("")).expect("file");
    let given = ServiceAccountCredentials::load(Some(&path), Some(&inline)).expect("inline");
    std::fs::remove_file(&path).expect("removed");
    assert_eq!(read.client_email, "file@demo.iam.gserviceaccount.com");
    assert_eq!(text(&fixture["info"]["client_email"]), given.client_email);
    assert!(matches!(
        ServiceAccountCredentials::load(Some(Path::new("/nonexistent/key.json")), None),
        Err(GoogleDriveConfigError::Io(_))
    ));
}

#[test]
fn debug_never_shows_the_key() {
    let fixture: Value = fixtures();
    let inline: String = fixture["info"].to_string();
    let options: GoogleDriveUploadStorageOptions = GoogleDriveUploadStorageOptions {
        folder_id: "folder".to_owned(),
        credentials_json: Some(inline.clone()),
        ..GoogleDriveUploadStorageOptions::default()
    };
    let credentials: ServiceAccountCredentials =
        ServiceAccountCredentials::from_json(&inline).expect("key");
    let storage: GoogleDriveUploadStorage =
        GoogleDriveUploadStorage::from_service_account(options.clone()).expect("storage");
    let shown: String = format!("{options:?} {credentials:?} {storage:?}");
    assert!(!shown.contains("PRIVATE KEY"), "{shown}");
    assert!(shown.contains("uploader@demo-project"));
}

#[cfg(feature = "settings")]
#[test]
fn the_settings_build_the_backend() {
    use tempest_rust_sdk::settings::{BaseAppSettings, GoogleDriveSettings, SettingsSources};

    let inline: String = fixtures()["info"].to_string();
    let settings: GoogleDriveSettings = GoogleDriveSettings::load_from(
        SettingsSources::new()
            .with_env("GOOGLE_DRIVE_CREDENTIALS_JSON", &inline)
            .with_env("GOOGLE_DRIVE_FOLDER_ID", "folder")
            .with_env("GOOGLE_DRIVE_DRIVE_ID", "0A"),
    )
    .expect("settings");
    let kwargs = settings.google_drive_kwargs();
    assert!(!format!("{kwargs:?}").contains("PRIVATE KEY"));
    let storage: GoogleDriveUploadStorage =
        GoogleDriveUploadStorage::from_service_account(kwargs.into()).expect("storage");
    assert_eq!(storage.folder_id(), "folder");
    assert_eq!(storage.drive_id(), Some("0A"));
    assert_eq!(
        storage.client().principal_email(),
        Some("uploader@demo-project.iam.gserviceaccount.com")
    );
}
