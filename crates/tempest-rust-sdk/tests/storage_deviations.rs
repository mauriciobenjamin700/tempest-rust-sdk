//! The storage deviations from Python listed in the D11 table, each pinned.

#![cfg(feature = "storage")]

mod storage_support;

use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use axum::response::Response;
use serde_json::Value;
use storage_support::{FIXTURES_NOW, Scratch, fixtures};
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::storage::{
    LocalObjectStorageClient, LocalStorageOptions, LocalStorageRouterOptions, PresignedGetOptions,
    PresignedPostOptions, PutObjectOptions, StorageError, WriteStreamOptions, check_post_limits,
    guess_media_type, make_local_storage_router,
};
use tower::ServiceExt;

fn client(scratch: &Scratch) -> LocalObjectStorageClient {
    LocalObjectStorageClient::new(
        scratch.path(),
        "https://api.example.com",
        "s3cret",
        LocalStorageOptions::default(),
    )
    .expect("client")
    .with_clock(Arc::new(|| FIXTURES_NOW))
}

fn app(store: &LocalObjectStorageClient) -> Router {
    register_exception_handlers(
        make_local_storage_router(store, LocalStorageRouterOptions::default()),
        ExceptionHandlerOptions::default(),
    )
}

async fn send(app: &Router, method: &str, uri: &str, headers: &[(&str, &str)]) -> Response {
    let mut builder = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    app.clone()
        .oneshot(builder.body(Body::empty()).expect("request"))
        .await
        .expect("infallible")
}

/// Python raises `ValueError` for a negative `offset` or `min_bytes`; the
/// Rust sizes are `u64`, so those calls do not compile. The recorded cases
/// stay in the fixture, and the smallest Rust value is accepted.
#[test]
fn negative_sizes_cannot_be_written() {
    let recorded: Value = fixtures()["client"].clone();
    assert_eq!(
        recorded["links"]["post_negative"]["message"],
        "min_bytes must not be negative"
    );
    assert_eq!(recorded["ranges"][5]["offset"], -1);
    let smallest: u64 = PresignedPostOptions::default().min_bytes;
    assert_eq!(smallest, 0);
    assert!(check_post_limits(smallest, 1).is_ok());
}

/// Python's `verify_link` runs `int(expires)` unguarded: an `expires` past
/// 4300 digits raises `ValueError` and answers `500`. The Rust link is
/// refused as any malformed link, `403`.
#[tokio::test(flavor = "multi_thread")]
async fn huge_expiry_is_an_invalid_link() {
    let scratch: Scratch = Scratch::new("huge-expiry");
    let store: LocalObjectStorageClient = client(&scratch);
    store
        .put_object("a.txt", b"hi".to_vec(), PutObjectOptions::default())
        .await
        .expect("put");
    let expires: String = "9".repeat(5000);
    let response: Response = send(
        &app(&store),
        "GET",
        &format!("/storage/uploads/a.txt?expires={expires}&signature=x"),
        &[],
    )
    .await;
    assert_eq!(response.status().as_u16(), 403);
    let body: axum::body::Bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    assert!(
        String::from_utf8_lossy(&body).contains("SIGNED_URL_INVALID"),
        "{body:?}"
    );
}

/// Python's `mimetypes` also reads the machine's `/etc/mime.types`, so the
/// guess depends on the host (`.deb` is a Debian package on Linux). The Rust
/// guess is the compiled table only, the same on every host.
#[test]
fn media_type_guess_ignores_the_host_table() {
    assert_eq!(guess_media_type("a.deb"), None);
    assert_eq!(
        guess_media_type("report.pdf").as_deref(),
        Some("application/pdf")
    );
    assert_eq!(
        guess_media_type("backup.tar.gz").as_deref(),
        Some("application/x-tar")
    );
    assert_eq!(
        guess_media_type("sheet.xlsx").as_deref(),
        Some("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet")
    );
}

/// Starlette sends `304` and `204` without `Content-Length`; axum's router
/// writes `content-length: 0` on every body of exact size zero.
#[tokio::test(flavor = "multi_thread")]
async fn empty_answers_declare_zero_length() {
    let scratch: Scratch = Scratch::new("zero-length");
    let store: LocalObjectStorageClient = client(&scratch);
    let etag: String = store
        .put_object("a.txt", b"hi".to_vec(), PutObjectOptions::default())
        .await
        .expect("put");
    let link: String = store
        .presigned_get_url("a.txt", PresignedGetOptions::default())
        .expect("link");
    let path: &str = link
        .strip_prefix("https://api.example.com")
        .expect("public url");
    let response: Response = send(
        &app(&store),
        "GET",
        path,
        &[("if-none-match", &format!("\"{etag}\""))],
    )
    .await;
    assert_eq!(response.status().as_u16(), 304);
    assert_eq!(
        response
            .headers()
            .get("content-length")
            .map(|value| value.to_str().expect("ASCII")),
        Some("0")
    );
}

/// Python's `put_object` also takes a file object and its length; Rust
/// takes bytes, and a stream goes through `write_stream`, whose cap stops
/// the write before anything is stored.
#[tokio::test(flavor = "multi_thread")]
async fn streams_go_through_write_stream() {
    let scratch: Scratch = Scratch::new("write-stream");
    let store: LocalObjectStorageClient = client(&scratch);
    let refused: Result<String, StorageError> = store
        .write_stream(
            "big.txt",
            Body::from("12345"),
            WriteStreamOptions {
                max_bytes: Some(3),
                ..WriteStreamOptions::default()
            },
        )
        .await;
    assert!(
        matches!(&refused, Err(StorageError::TooLarge(_))),
        "{refused:?}"
    );
    assert!(matches!(
        store.stat_object("big.txt", None).await,
        Err(StorageError::NotFound(_))
    ));
    let etag: String = store
        .write_stream("ok.txt", Body::from("123"), WriteStreamOptions::default())
        .await
        .expect("stored");
    assert_eq!(etag, "202cb962ac59075b964b07152d234b70");
}
