//! The S3 client against a fake endpoint that records what it was sent:
//! the D11 deviations pinned, and the wire details the disposable MinIO of
//! `storage_s3_minio_contract.rs` accepts either way (`Content-MD5`, the
//! quiet `<Delete>` body, `NoSuchVersion` of a versioned bucket).

#![cfg(feature = "s3")]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Bytes, to_bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use tempest_rust_sdk::storage::{
    AsyncS3Client, CopyObjectOptions, PutObjectOptions, S3Cause, S3Options, StorageError,
};
use tokio::net::TcpListener;

/// One request the fake endpoint saw.
#[derive(Debug, Clone)]
struct Seen {
    method: Method,
    target: String,
    authorization: String,
    content_md5: Option<String>,
    body: String,
}

/// What the fake endpoint answers to every request.
#[derive(Clone)]
struct Fake {
    seen: Arc<Mutex<Vec<Seen>>>,
    answer: fn(&Method) -> Response,
}

fn header(request: &Request, name: &str) -> Option<String> {
    request
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(ToOwned::to_owned)
}

async fn record(State(fake): State<Fake>, request: Request) -> Response {
    let method: Method = request.method().clone();
    let target: String = request
        .uri()
        .path_and_query()
        .map(ToString::to_string)
        .unwrap_or_default();
    let authorization: String = header(&request, "authorization").unwrap_or_default();
    let content_md5: Option<String> = header(&request, "content-md5");
    let body: Bytes = to_bytes(request.into_body(), usize::MAX)
        .await
        .expect("body");
    fake.seen.lock().expect("lock").push(Seen {
        method: method.clone(),
        target,
        authorization,
        content_md5,
        body: String::from_utf8(body.to_vec()).expect("UTF-8"),
    });
    (fake.answer)(&method)
}

async fn serve(
    answer: fn(&Method) -> Response,
    access_key: &str,
) -> (AsyncS3Client, Arc<Mutex<Vec<Seen>>>) {
    let seen: Arc<Mutex<Vec<Seen>>> = Arc::new(Mutex::new(Vec::new()));
    let app: Router = Router::new().fallback(record).with_state(Fake {
        seen: Arc::clone(&seen),
        answer,
    });
    let listener: TcpListener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let endpoint: String = listener.local_addr().expect("addr").to_string();
    tokio::spawn(async move { axum::serve(listener, app).await });
    let client: AsyncS3Client =
        AsyncS3Client::new(&endpoint, access_key, "secret-key", S3Options::default())
            .expect("client");
    (client, seen)
}

fn slow_down(_: &Method) -> Response {
    let mut headers: HeaderMap = HeaderMap::new();
    headers.insert("content-type", HeaderValue::from_static("application/xml"));
    headers.insert("retry-after", HeaderValue::from_static("3600"));
    (
        StatusCode::SERVICE_UNAVAILABLE,
        headers,
        "<Error><Code>SlowDown</Code><Message>Reduce your request rate.</Message></Error>",
    )
        .into_response()
}

/// Python's `urllib3.Retry` honours `Retry-After` (an hour here) and,
/// once the five retries are spent, raises `MaxRetryError`. Rust waits the
/// backoff alone (0, 0.4, 0.8, 1.6, 3.2 s) and returns the last answer,
/// `SlowDown`: a `StorageUnavailableException` whose cause carries the
/// HTTP status.
#[tokio::test]
async fn retries_ignore_retry_after_and_return_the_last_answer() {
    let (client, seen) = serve(slow_down, "key").await;
    let started: Instant = Instant::now();
    let result: Result<Vec<u8>, StorageError> = client.get_object_bytes("a.txt", None).await;
    assert!(started.elapsed() < Duration::from_secs(60));
    assert_eq!(seen.lock().expect("lock").len(), 6);
    let Err(StorageError::Unavailable(failure)) = result else {
        panic!("expected StorageUnavailableException, got {result:?}");
    };
    let S3Cause::Answer(error) = failure.cause else {
        panic!("expected an S3 answer, got {:?}", failure.cause);
    };
    assert_eq!(error.status, 503);
    assert_eq!(error.code.as_deref(), Some("SlowDown"));
}

fn huge_object(method: &Method) -> Response {
    if method == Method::HEAD {
        let mut headers: HeaderMap = HeaderMap::new();
        headers.insert("content-length", HeaderValue::from(6_u64 << 30));
        headers.insert("etag", HeaderValue::from_static("\"abc\""));
        return (StatusCode::OK, headers).into_response();
    }
    StatusCode::INTERNAL_SERVER_ERROR.into_response()
}

/// Python copies a source over 5 GiB with `compose_object` (a multipart
/// copy). Rust refuses it after the `HEAD`, before any copy is sent.
#[tokio::test]
async fn a_copy_over_five_gib_is_refused() {
    let (client, seen) = serve(huge_object, "key").await;
    let result: Result<String, StorageError> = client
        .copy_object("big.bin", "copy.bin", CopyObjectOptions::default())
        .await;
    let Err(StorageError::Invalid(message)) = result else {
        panic!("expected Invalid, got {result:?}");
    };
    assert_eq!(
        message,
        "copying an object larger than 5 GiB is not supported"
    );
    let seen: Vec<Seen> = seen.lock().expect("lock").clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].method, Method::HEAD);
}

fn created(_: &Method) -> Response {
    let mut headers: HeaderMap = HeaderMap::new();
    headers.insert(
        "etag",
        HeaderValue::from_static("\"0cc175b9c0f1b6a831c399e269772661\""),
    );
    (StatusCode::OK, headers).into_response()
}

/// Python asks the store for each bucket's region (`GET ?location`) when
/// the client has none. Rust never does: it signs for `us-east-1` (or the
/// configured `region`), which is what MinIO answers anyway.
#[tokio::test]
async fn no_bucket_location_lookup_is_made() {
    let (client, seen) = serve(created, "key").await;
    let etag: String = client
        .put_object("a.txt", b"a".to_vec(), PutObjectOptions::default())
        .await
        .expect("put");
    assert_eq!(etag, "0cc175b9c0f1b6a831c399e269772661");
    let seen: Vec<Seen> = seen.lock().expect("lock").clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].method, Method::PUT);
    assert_eq!(seen[0].target, "/uploads/a.txt");
    assert!(
        seen[0].authorization.contains("/us-east-1/s3/aws4_request"),
        "{}",
        seen[0].authorization
    );
}

fn html_error(_: &Method) -> Response {
    let mut headers: HeaderMap = HeaderMap::new();
    headers.insert("content-type", HeaderValue::from_static("text/html"));
    (StatusCode::BAD_REQUEST, headers, "nope").into_response()
}

fn html_bad_gateway(_: &Method) -> Response {
    let mut headers: HeaderMap = HeaderMap::new();
    headers.insert("content-type", HeaderValue::from_static("text/html"));
    (StatusCode::BAD_GATEWAY, headers, "down").into_response()
}

/// `minio.error.InvalidResponseError` is translated as Python's
/// `translate_storage_error`: a `400` is a `StorageException` (`502`), a
/// `502` from a proxy in front of the store a `StorageUnavailableException`
/// (`503`). The `minio` message stays in the cause.
#[tokio::test]
async fn a_non_xml_error_is_translated_by_its_status() {
    let (client, _seen) = serve(html_error, "key").await;
    let result: Result<Vec<u8>, StorageError> = client.get_object_bytes("a.txt", None).await;
    let Err(StorageError::Refused(failure)) = result else {
        panic!("expected StorageException, got {result:?}");
    };
    assert_eq!(failure.s3_code, None);
    assert_eq!(
        failure.cause.to_string(),
        "non-XML response from server; Response code: 400, Content-Type: text/html, Body: nope"
    );
    let (client, _seen) = serve(html_bad_gateway, "key").await;
    let result: Result<Vec<u8>, StorageError> = client.get_object_bytes("a.txt", None).await;
    assert!(
        matches!(result, Err(StorageError::Unavailable(_))),
        "{result:?}"
    );
}

fn delete_result(_: &Method) -> Response {
    let mut headers: HeaderMap = HeaderMap::new();
    headers.insert("content-type", HeaderValue::from_static("application/xml"));
    (
        StatusCode::OK,
        headers,
        "<DeleteResult>\
         <Error><Key>v.txt</Key><Code>NoSuchVersion</Code><Message>gone</Message></Error>\
         <Error><Key>a&amp;b's.txt</Key><Code>AccessDenied</Code><Message>no</Message></Error>\
         </DeleteResult>",
    )
        .into_response()
}

/// `remove_objects` sends `minio`'s quiet `<Delete>` body (escaped as
/// `ElementTree` escapes text) with its `Content-MD5`, and drops the
/// `NoSuchVersion` a versioned bucket reports for a key already gone.
#[tokio::test]
async fn remove_objects_sends_minios_body_and_skips_no_such_version() {
    let (client, seen) = serve(delete_result, "key").await;
    let failures = client
        .remove_objects(["a&b's.txt", "v.txt"], None)
        .await
        .expect("remove");
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].key, "a&b's.txt");
    assert_eq!(failures[0].code, "AccessDenied");
    let seen: Vec<Seen> = seen.lock().expect("lock").clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].target, "/uploads?delete=");
    let body: &str = "<Delete><Quiet>true</Quiet>\
                      <Object><Key>a&amp;b's.txt</Key></Object>\
                      <Object><Key>v.txt</Key></Object></Delete>";
    assert_eq!(seen[0].body, body);
    assert_eq!(
        seen[0].content_md5.as_deref(),
        Some("1ECjNtgpyPvkdeJ45X8GnA==")
    );
}

/// An anonymous client signs nothing, so `minio` sends the body's
/// `Content-MD5` instead of `x-amz-content-sha256`.
#[tokio::test]
async fn an_anonymous_upload_carries_the_body_md5() {
    let (client, seen) = serve(created, "").await;
    client
        .put_object("a.txt", b"a".to_vec(), PutObjectOptions::default())
        .await
        .expect("put");
    let seen: Vec<Seen> = seen.lock().expect("lock").clone();
    assert_eq!(seen[0].authorization, "");
    assert_eq!(
        seen[0].content_md5.as_deref(),
        Some("DMF1ucDxtqgxw5niaXcmYQ==")
    );
}
