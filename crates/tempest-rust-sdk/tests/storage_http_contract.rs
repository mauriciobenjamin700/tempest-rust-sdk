//! Contract tests: the local storage routes answer as Python's
//! `make_local_storage_router`.
//!
//! `tests/fixtures/storage.json` (`http`) is recorded by
//! `scripts/python_storage_fixtures.py`: two stores behind FastAPI (a
//! plaintext one at `/storage`, capped at 64 bytes, and an encrypted one at
//! `/vault`), and every request with its status, the recorded headers and
//! the body. Downloads cover `Range`, `If-None-Match`, `If-Modified-Since`
//! and `If-Range`; uploads cover `PUT`, streamed `PUT` and the `POST` form.

#![cfg(feature = "storage")]

mod storage_support;

use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::http::Request;
use axum::response::Response;
use http_body::Frame;
use serde_json::{Map, Value, json};
use storage_support::{
    FIXTURES_NOW, Scratch, cipher, fixtures, keys, pattern, seal, set_mtime, sha256_hex,
};
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::storage::{
    LOCAL_ENCRYPTION_BLOCK_SIZE, LocalObjectCipher, LocalObjectStorageClient, LocalStorageOptions,
    LocalStorageRouterOptions, PutObjectOptions, make_local_storage_router,
};
use tower::ServiceExt;

const RECORDED_HEADERS: [&str; 11] = [
    "content-type",
    "content-length",
    "content-range",
    "content-disposition",
    "accept-ranges",
    "etag",
    "last-modified",
    "cache-control",
    "x-content-type-options",
    "content-security-policy",
    "cross-origin-resource-policy",
];

/// A request body sent in separate frames, without a declared length:
/// what `httpx` does with an iterator.
struct Chunked {
    frames: VecDeque<Bytes>,
}

impl http_body::Body for Chunked {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        Poll::Ready(self.frames.pop_front().map(|chunk| Ok(Frame::data(chunk))))
    }
}

fn latin1(text: &str) -> Vec<u8> {
    text.chars()
        .map(|character| u8::try_from(u32::from(character)).expect("Latin-1"))
        .collect()
}

fn latin1_text(data: &[u8]) -> String {
    data.iter().map(|byte| char::from(*byte)).collect()
}

struct Stores {
    plain: LocalObjectStorageClient,
    vault: LocalObjectStorageClient,
    app: Router,
}

async fn stores(scratch: &Scratch) -> Stores {
    let recorded: Value = fixtures();
    let crypto: &Value = &recorded["crypto"];
    let clock: Arc<dyn Fn() -> chrono::DateTime<chrono::Utc> + Send + Sync> =
        Arc::new(|| FIXTURES_NOW);
    let plain: LocalObjectStorageClient = LocalObjectStorageClient::new(
        scratch.path().join("plain"),
        "https://api.example.com",
        "s3cret",
        LocalStorageOptions {
            max_upload_bytes: 64,
            ..LocalStorageOptions::default()
        },
    )
    .expect("plain")
    .with_clock(Arc::clone(&clock));
    let vault: LocalObjectStorageClient = LocalObjectStorageClient::new(
        scratch.path().join("vault"),
        "https://api.example.com",
        "v4ult",
        LocalStorageOptions {
            route_prefix: "/vault".to_owned(),
            encryption_keys: keys(crypto),
            ..LocalStorageOptions::default()
        },
    )
    .expect("vault")
    .with_clock(clock);
    let seeds: [(&str, Vec<u8>, &str); 5] = [
        ("docs/a.txt", b"hello world".to_vec(), "text/plain"),
        ("img.png", pattern(10, 3), "image/png"),
        (
            "page.html",
            b"<script>alert(1)</script>".to_vec(),
            "text/html",
        ),
        ("empty.bin", Vec::new(), "application/octet-stream"),
        (
            "z/ç é.txt",
            "olá".as_bytes().to_vec(),
            "text/plain; charset=utf-8",
        ),
    ];
    for ((key, data, content_type), wanted) in seeds
        .into_iter()
        .zip(recorded["http"]["seeds"].as_array().expect("seeds"))
    {
        assert_eq!(wanted["key"], key);
        plain
            .put_object(
                key,
                data,
                PutObjectOptions {
                    content_type: content_type.to_owned(),
                    ..PutObjectOptions::default()
                },
            )
            .await
            .expect("seed");
        set_mtime(&plain.object_path(key, None).expect("path"));
    }
    plain
        .put_object(
            "o.txt",
            b"other bucket".to_vec(),
            PutObjectOptions {
                bucket: Some("other".to_owned()),
                ..PutObjectOptions::default()
            },
        )
        .await
        .expect("seed");
    set_mtime(&plain.object_path("o.txt", Some("other")).expect("path"));
    write_vault_files(&vault, crypto, &recorded["http"]["vault_files"], scratch);
    let app: Router = register_exception_handlers(
        Router::new()
            .merge(make_local_storage_router(
                &plain,
                LocalStorageRouterOptions::default(),
            ))
            .merge(make_local_storage_router(
                &vault,
                LocalStorageRouterOptions::default(),
            )),
        ExceptionHandlerOptions::default(),
    );
    Stores { plain, vault, app }
}

/// Rebuild the recorded vault files: sealed with the recorded nonce prefix,
/// one damaged, one bound to another name, one never encrypted. Each must
/// hash as the Python file did.
fn write_vault_files(
    vault: &LocalObjectStorageClient,
    crypto: &Value,
    recorded: &Value,
    scratch: &Scratch,
) {
    let ring: LocalObjectCipher = cipher(crypto);
    let header_len: usize =
        usize::try_from(crypto["header_len"].as_u64().expect("header_len")).expect("usize");
    let mut bad: Vec<u8> = seal(&ring, "uploads/bad.bin", b"tamper me", 4096);
    bad[header_len + 2] ^= 1;
    let files: [(&str, Vec<u8>); 4] = [
        (
            "big.bin",
            seal(
                &ring,
                "uploads/big.bin",
                &pattern(LOCAL_ENCRYPTION_BLOCK_SIZE + 10, 11),
                4096,
            ),
        ),
        ("bad.bin", bad),
        ("moved.bin", seal(&ring, "vault/other.bin", b"moved", 4096)),
        ("plain.txt", b"not encrypted".to_vec()),
    ];
    for (key, data) in files {
        let wanted: &Value = &recorded[key];
        assert_eq!(json!(sha256_hex(&data)), wanted["file_sha256"], "{key}");
        let path: std::path::PathBuf = vault.object_path(key, None).expect("path");
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        std::fs::write(&path, &data).expect("write");
        set_mtime(&path);
        if let Some(meta) = wanted["meta_file"].as_str() {
            let meta_path: std::path::PathBuf = scratch
                .path()
                .join("vault/meta/uploads")
                .join(format!("{key}.meta.json"));
            std::fs::create_dir_all(meta_path.parent().expect("parent")).expect("dir");
            std::fs::write(meta_path, meta).expect("meta");
        }
    }
}

fn request_of(case: &Value) -> Request<Body> {
    let mut builder = Request::builder()
        .method(case["method"].as_str().expect("method"))
        .uri(case["url"].as_str().expect("url"));
    let headers: Map<String, Value> = case["headers"].as_object().cloned().unwrap_or_default();
    for (name, value) in &headers {
        builder = builder.header(name, value.as_str().expect("header"));
    }
    if let Some(chunks) = case["chunks"].as_array() {
        let frames: VecDeque<Bytes> = chunks
            .iter()
            .map(|chunk| Bytes::from(chunk.as_str().expect("chunk").as_bytes().to_vec()))
            .collect();
        return builder
            .body(Body::new(Chunked { frames }))
            .expect("request");
    }
    let Some(text) = case["request_body"].as_str() else {
        return builder.body(Body::empty()).expect("request");
    };
    let data: Vec<u8> = if case["method"] == "POST" {
        latin1(text)
    } else {
        text.as_bytes().to_vec()
    };
    if !headers.contains_key("Content-Length") {
        builder = builder.header("content-length", data.len());
    }
    builder.body(Body::from(data)).expect("request")
}

/// Send one recorded request and describe the answer as the fixture does.
///
/// An empty `204`/`304`/`416` drops the `content-length: 0` axum's router
/// adds when Python sent none (D11, pinned in `storage_deviations.rs`).
async fn answer(app: &Router, case: &Value) -> Value {
    let response: Response = app
        .clone()
        .oneshot(request_of(case))
        .await
        .expect("infallible");
    let status: u16 = response.status().as_u16();
    let mut headers: Map<String, Value> = Map::new();
    for name in RECORDED_HEADERS {
        if let Some(value) = response.headers().get(name) {
            headers.insert(
                name.to_owned(),
                json!(value.to_str().expect("ASCII header")),
            );
        }
    }
    if case["random_etag"] == true {
        headers.remove("etag");
    }
    let empty_status: bool = matches!(status, 204 | 304 | 416);
    if empty_status
        && headers.get("content-length") == Some(&json!("0"))
        && case["response_headers"].get("content-length").is_none()
    {
        headers.remove("content-length");
    }
    let body: Bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let body: Value = if body.len() < 2048 {
        json!(latin1_text(&body))
    } else {
        json!({"sha256": sha256_hex(&body), "size": body.len()})
    };
    json!({"status": status, "response_headers": headers, "body": body})
}

#[tokio::test(flavor = "multi_thread")]
async fn every_request_matches_fastapi() {
    let scratch: Scratch = Scratch::new("http");
    let Stores { plain, vault, app } = stores(&scratch).await;
    let recorded: Value = fixtures()["http"].clone();
    let mut failures: Vec<String> = Vec::new();
    for case in recorded["requests"].as_array().expect("requests") {
        if let Some(key) = case["touch"].as_str() {
            set_mtime(&plain.object_path(key, None).expect("path"));
        }
        if let Some(key) = case["touch_vault"].as_str() {
            set_mtime(&vault.object_path(key, None).expect("path"));
        }
        let actual: Value = answer(&app, case).await;
        let wanted: Value = json!({
            "status": case["status"],
            "response_headers": case["response_headers"],
            "body": case["body"],
        });
        if actual != wanted {
            failures.push(format!(
                "{}:\n  rust   {actual}\n  python {wanted}",
                case["name"]
            ));
        }
    }
    for (key, wanted) in recorded["stored"].as_object().expect("stored") {
        let meta: String = std::fs::read_to_string(
            scratch
                .path()
                .join("plain/meta/uploads")
                .join(format!("{key}.meta.json")),
        )
        .expect("meta");
        if json!(meta) != wanted["meta_file"] {
            failures.push(format!("stored {key}: rust {meta} python {wanted}"));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} requests differ:\n{}",
        failures.len(),
        recorded["requests"].as_array().map_or(0, Vec::len),
        failures.join("\n")
    );
}
