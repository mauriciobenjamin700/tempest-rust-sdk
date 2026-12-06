//! Contract tests: the S3 client's calls against a real MinIO answer what
//! Python's `AsyncMinIOClient` and `BucketRoutedMinIOClient` answered.
//!
//! `tests/fixtures/storage_s3.json` (`operations`, `download`) is recorded
//! by `scripts/python_storage_s3_fixtures.py` against a fresh disposable
//! MinIO; this test replays the same calls, in the same order, against
//! another fresh one (`scripts/with_minio.sh`, D38): bucket lifecycle,
//! single and multipart uploads (`ETag` included), stat, listing, ranged
//! streams, copies within and across credentials, batch calls, deletes and
//! the `S3Error` of each failure. Then `download_response` serves the
//! objects left behind through axum, as FastAPI served them.
//!
//! The test fails without `TEMPEST_TEST_MINIO_ENDPOINT`: run it through
//! `make test`, which starts the container.

#![cfg(feature = "minio")]

mod s3_support;

use std::fmt::Write;
use std::future::Future;
use std::path::PathBuf;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Path, Request};
use axum::http::HeaderMap;
use axum::response::Response;
use axum::routing::get;
use indexmap::IndexMap;
use s3_support::{fixtures, outcome};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::exceptions::AppError;
use tempest_rust_sdk::storage::{
    AsyncMinioClient, BatchOptions, CopyObjectOptions, DownloadOptions, MinioOptions, ObjectStat,
    PutObjectItem, PutObjectOptions, S3Credential, StorageError, StreamOptions,
};
use tower::ServiceExt;

const MIB: usize = 1024 * 1024;

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| {
        panic!("{name} must point at a disposable MinIO: run the tests with `make test`")
    })
}

fn client(bucket_credentials: IndexMap<String, S3Credential>) -> AsyncMinioClient {
    AsyncMinioClient::new(
        &env("TEMPEST_TEST_MINIO_ENDPOINT"),
        &env("TEMPEST_TEST_MINIO_ACCESS_KEY"),
        &env("TEMPEST_TEST_MINIO_SECRET_KEY"),
        MinioOptions {
            default_bucket: "tempest-ops".to_owned(),
            bucket_credentials,
            ..MinioOptions::default()
        },
    )
    .expect("client")
}

/// The recorder's `pattern(size, seed)`.
fn pattern(size: usize, seed: usize) -> Vec<u8> {
    (0..size)
        .map(|index| u8::try_from((index * 31 + seed) % 251).expect("byte"))
        .collect()
}

fn hex_sha(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .fold(String::new(), |mut out, byte| {
            write!(out, "{byte:02x}").expect("String write");
            out
        })
}

#[expect(clippy::needless_pass_by_value, reason = "the `Result::map` argument")]
fn stat_value(stat: ObjectStat) -> Value {
    json!({
        "bucket": stat.bucket,
        "key": stat.key,
        "size": stat.size,
        "etag": stat.etag,
        "content_type": stat.content_type,
        "metadata": stat.metadata,
        "has_last_modified": stat.last_modified.is_some(),
    })
}

fn put_options(
    content_type: &str,
    metadata: &[(&str, &str)],
    part_size: Option<u64>,
) -> PutObjectOptions {
    let defaults: PutObjectOptions = PutObjectOptions::default();
    PutObjectOptions {
        content_type: content_type.to_owned(),
        metadata: metadata
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect(),
        part_size: part_size.unwrap_or(defaults.part_size),
        ..defaults
    }
}

async fn chunks(
    client: &AsyncMinioClient,
    key: &str,
    options: StreamOptions,
) -> Result<Vec<u64>, StorageError> {
    let mut stream = client.stream_object(key, options).await?;
    let mut sizes: Vec<u64> = Vec::new();
    while let Some(chunk) = stream.next_chunk().await {
        sizes.push(chunk?.len() as u64);
    }
    Ok(sizes)
}

struct Recorder {
    steps: Vec<Value>,
}

impl Recorder {
    async fn step<T, F>(&mut self, op: &str, call: F)
    where
        T: Into<Value>,
        F: Future<Output = Result<T, StorageError>>,
    {
        self.steps
            .push(json!({"op": op, "outcome": outcome(call.await)}));
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "one step per recorded Python call, in order"
)]
async fn run_operations(scratch: &std::path::Path) -> Vec<Value> {
    let ops: AsyncMinioClient = client(IndexMap::new());
    let routed: AsyncMinioClient = client(IndexMap::from([
        (
            "routed-bucket".to_owned(),
            S3Credential::new(
                env("TEMPEST_TEST_MINIO_ACCESS_KEY"),
                env("TEMPEST_TEST_MINIO_SECRET_KEY"),
            ),
        ),
        (
            "denied-bucket".to_owned(),
            S3Credential::new("nobody", "wrong-secret"),
        ),
    ]));
    let small_file: PathBuf = scratch.join("small.bin");
    std::fs::write(&small_file, pattern(1024, 5)).expect("write");
    let big_file: PathBuf = scratch.join("big.bin");
    std::fs::write(&big_file, pattern(7 * MIB, 9)).expect("write");
    let octet: &str = "application/octet-stream";
    let mut r: Recorder = Recorder { steps: Vec::new() };
    r.step("ensure_bucket", ops.ensure_bucket(None)).await;
    r.step("ensure_bucket", ops.ensure_bucket(None)).await;
    r.step(
        "bucket_exists missing-bucket",
        ops.bucket_exists(Some("missing-bucket")),
    )
    .await;
    r.step(
        "ensure_bucket other-bucket",
        ops.ensure_bucket(Some("other-bucket")),
    )
    .await;
    r.step(
        "ensure_bucket Bad_Name",
        ops.ensure_bucket(Some("Bad_Name")),
    )
    .await;
    r.step("list_buckets", ops.list_buckets()).await;
    r.step(
        "put a.txt",
        ops.put_object(
            "a.txt",
            b"hello".to_vec(),
            put_options(
                "text/plain",
                &[
                    ("owner", "ana"),
                    ("Cache-Control", "no-cache"),
                    ("x-amz-meta-team", "core"),
                ],
                None,
            ),
        ),
    )
    .await;
    r.step(
        "put dir/b.bin",
        ops.put_object("dir/b.bin", pattern(1000, 7), put_options(octet, &[], None)),
    )
    .await;
    r.step(
        "put dir/sub/c.txt",
        ops.put_object(
            "dir/sub/c.txt",
            b"c".to_vec(),
            put_options("text/plain", &[], None),
        ),
    )
    .await;
    r.step(
        "put naïve key",
        ops.put_object(
            "naïve key+1.txt",
            "olá".as_bytes().to_vec(),
            put_options("text/plain", &[], None),
        ),
    )
    .await;
    r.step(
        "put doc.pdf",
        ops.put_object(
            "doc.pdf",
            pattern(2000, 3),
            put_options("application/pdf", &[], None),
        ),
    )
    .await;
    r.step(
        "put bad metadata",
        ops.put_object(
            "m.txt",
            b"m".to_vec(),
            put_options(octet, &[("name", "José")], None),
        ),
    )
    .await;
    r.step(
        "put small part_size",
        ops.put_object(
            "m.txt",
            b"m".to_vec(),
            put_options(octet, &[], Some(MIB as u64)),
        ),
    )
    .await;
    r.step(
        "put empty",
        ops.put_object("empty.bin", Vec::new(), put_options(octet, &[], None)),
    )
    .await;
    r.step(
        "put multipart",
        ops.put_object(
            "big.bin",
            pattern(11 * MIB + 3, 1),
            put_options(octet, &[], Some(5 * MIB as u64)),
        ),
    )
    .await;
    let unknown: Vec<u8> = pattern(6 * MIB, 2);
    r.step(
        "put unknown length",
        ops.put_object_stream(
            "stream.bin",
            &mut &unknown[..],
            None,
            put_options(octet, &[], Some(5 * MIB as u64)),
        ),
    )
    .await;
    let small: Vec<u8> = pattern(100, 2);
    r.step(
        "put unknown length one part",
        ops.put_object_stream(
            "stream-small.bin",
            &mut &small[..],
            None,
            put_options(octet, &[], Some(5 * MIB as u64)),
        ),
    )
    .await;
    r.step(
        "fput small",
        ops.fput_object("f/small.bin", &small_file, put_options(octet, &[], None)),
    )
    .await;
    r.step(
        "fput big",
        ops.fput_object(
            "f/big.bin",
            &big_file,
            put_options("application/x-big", &[], None),
        ),
    )
    .await;
    r.step("stat a.txt", async {
        ops.stat_object("a.txt", None).await.map(stat_value)
    })
    .await;
    r.step("stat big.bin", async {
        ops.stat_object("big.bin", None).await.map(stat_value)
    })
    .await;
    r.step("stat missing", async {
        ops.stat_object("missing.txt", None).await.map(stat_value)
    })
    .await;
    r.step("stat missing bucket", async {
        ops.stat_object("x", Some("missing-bucket"))
            .await
            .map(stat_value)
    })
    .await;
    r.step("list recursive", ops.list_objects("", None, true))
        .await;
    r.step("list top", ops.list_objects("", None, false)).await;
    r.step("list dir/", ops.list_objects("dir/", None, false))
        .await;
    r.step("list nothing", ops.list_objects("nope/", None, true))
        .await;
    r.step(
        "list missing bucket",
        ops.list_objects("", Some("missing-bucket"), true),
    )
    .await;
    r.step("get a.txt", async {
        ops.get_object_bytes("a.txt", None)
            .await
            .map(|bytes| String::from_utf8(bytes).expect("UTF-8"))
    })
    .await;
    r.step("get missing", async {
        ops.get_object_bytes("missing.txt", None)
            .await
            .map(|_| Value::Null)
    })
    .await;
    r.step(
        "stream range",
        chunks(
            &ops,
            "dir/b.bin",
            StreamOptions {
                chunk_size: 300,
                offset: 10,
                length: Some(700),
                ..StreamOptions::default()
            },
        ),
    )
    .await;
    r.step(
        "stream offset",
        chunks(
            &ops,
            "dir/b.bin",
            StreamOptions {
                chunk_size: 256,
                offset: 900,
                ..StreamOptions::default()
            },
        ),
    )
    .await;
    r.step(
        "stream whole",
        chunks(&ops, "big.bin", StreamOptions::default()),
    )
    .await;
    r.step(
        "stream zero length",
        chunks(
            &ops,
            "dir/b.bin",
            StreamOptions {
                length: Some(0),
                ..StreamOptions::default()
            },
        ),
    )
    .await;
    r.step(
        "stream missing",
        chunks(&ops, "missing.txt", StreamOptions::default()),
    )
    .await;
    r.step(
        "copy a.txt",
        ops.copy_object("a.txt", "copy/a.txt", CopyObjectOptions::default()),
    )
    .await;
    r.step(
        "copy to other-bucket",
        ops.copy_object(
            "a.txt",
            "a.txt",
            CopyObjectOptions {
                dest_bucket: Some("other-bucket".to_owned()),
                ..CopyObjectOptions::default()
            },
        ),
    )
    .await;
    r.step("stat copy", async {
        ops.stat_object("a.txt", Some("other-bucket"))
            .await
            .map(stat_value)
    })
    .await;
    r.step(
        "copy missing",
        ops.copy_object("missing.txt", "x.txt", CopyObjectOptions::default()),
    )
    .await;
    r.step("fget copy", async {
        let path: PathBuf = ops
            .fget_object("copy/a.txt", scratch.join("out").join("a.txt"), None)
            .await?;
        Ok::<String, StorageError>(std::fs::read_to_string(path).expect("read"))
    })
    .await;
    r.step("put_objects", async {
        let items: Vec<PutObjectItem> = vec![
            PutObjectItem {
                content_type: "text/plain".to_owned(),
                ..PutObjectItem::new("batch/1.txt", b"one".to_vec())
            },
            PutObjectItem::new("batch/2.txt", b"two".to_vec()),
            PutObjectItem::new("batch/3.txt", b"uno".to_vec()),
        ];
        ops.put_objects(
            items,
            BatchOptions {
                max_concurrency: 2,
                ..BatchOptions::default()
            },
        )
        .await
        .map(|etags| serde_json::to_value(etags).expect("JSON"))
    })
    .await;
    r.step("get_objects_bytes", async {
        ops.get_objects_bytes(
            ["batch/2.txt", "batch/1.txt", "batch/2.txt"],
            BatchOptions {
                max_concurrency: 1,
                ..BatchOptions::default()
            },
        )
        .await
        .map(|blobs| {
            Value::Object(
                blobs
                    .into_iter()
                    .map(|(key, value)| {
                        (key, Value::from(String::from_utf8(value).expect("UTF-8")))
                    })
                    .collect::<Map<String, Value>>(),
            )
        })
    })
    .await;
    r.step("get_objects_bytes missing", async {
        ops.get_objects_bytes(["batch/1.txt", "missing.txt"], BatchOptions::default())
            .await
            .map(|_| Value::Null)
    })
    .await;
    r.step("remove_objects", async {
        ops.remove_objects(["batch/1.txt", "missing.txt", "batch/1.txt"], None)
            .await
            .map(|errors| {
                errors
                    .into_iter()
                    .map(|error| json!([error.key, error.code, error.message]))
                    .collect::<Vec<Value>>()
            })
    })
    .await;
    r.step("remove_objects none", async {
        ops.remove_objects(Vec::<String>::new(), None)
            .await
            .map(|errors| Value::Array(errors.iter().map(|_| Value::Null).collect()))
    })
    .await;
    r.step("remove dir/b.bin", async {
        ops.remove_object("dir/b.bin", None)
            .await
            .map(|()| Value::Null)
    })
    .await;
    r.step("remove missing", async {
        ops.remove_object("missing.txt", None)
            .await
            .map(|()| Value::Null)
    })
    .await;
    r.step("list after removals", ops.list_objects("", None, true))
        .await;
    r.step("remove_bucket not empty", async {
        ops.remove_bucket(Some("other-bucket"))
            .await
            .map(|()| Value::Null)
    })
    .await;
    r.step("remove a.txt other", async {
        ops.remove_object("a.txt", Some("other-bucket"))
            .await
            .map(|()| Value::Null)
    })
    .await;
    r.step("remove_bucket", async {
        ops.remove_bucket(Some("other-bucket"))
            .await
            .map(|()| Value::Null)
    })
    .await;
    r.step("remove_bucket missing", async {
        ops.remove_bucket(Some("other-bucket"))
            .await
            .map(|()| Value::Null)
    })
    .await;
    r.step("routed ensure", routed.ensure_bucket(Some("routed-bucket")))
        .await;
    r.step(
        "routed copy across",
        routed.copy_object(
            "a.txt",
            "from-ops.txt",
            CopyObjectOptions {
                dest_bucket: Some("routed-bucket".to_owned()),
                ..CopyObjectOptions::default()
            },
        ),
    )
    .await;
    r.step("routed stat copy", async {
        routed
            .stat_object("from-ops.txt", Some("routed-bucket"))
            .await
            .map(stat_value)
    })
    .await;
    r.step(
        "routed copy same",
        routed.copy_object(
            "from-ops.txt",
            "again.txt",
            CopyObjectOptions {
                source_bucket: Some("routed-bucket".to_owned()),
                dest_bucket: Some("routed-bucket".to_owned()),
            },
        ),
    )
    .await;
    r.step(
        "routed denied exists",
        routed.bucket_exists(Some("denied-bucket")),
    )
    .await;
    r.step(
        "routed denied put",
        routed.put_object(
            "x.txt",
            b"x".to_vec(),
            PutObjectOptions {
                bucket: Some("denied-bucket".to_owned()),
                ..PutObjectOptions::default()
            },
        ),
    )
    .await;
    r.step("routed list_buckets", routed.list_buckets()).await;
    r.steps
}

fn percent_decode(text: &str) -> String {
    let bytes: &[u8] = text.as_bytes();
    let mut out: Vec<u8> = Vec::new();
    let mut index: usize = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() + 1 {
            out.push(u8::from_str_radix(&text[index + 1..index + 3], 16).expect("hex"));
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).expect("UTF-8")
}

fn percent_encode(text: &str) -> String {
    text.bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-._~/+".contains(&byte) {
                char::from(byte).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

async fn serve(
    axum::extract::State(store): axum::extract::State<AsyncMinioClient>,
    Path(key): Path<String>,
    request: Request,
) -> Result<Response, AppError> {
    let query: IndexMap<String, String> = request
        .uri()
        .query()
        .unwrap_or_default()
        .split('&')
        .filter(|pair| !pair.is_empty())
        .filter_map(|pair| pair.split_once('='))
        .map(|(name, value)| (name.to_owned(), percent_decode(value)))
        .collect();
    let headers: HeaderMap = request.headers().clone();
    Ok(store
        .download_response(
            &key,
            DownloadOptions {
                request: Some(headers),
                filename: query.get("filename").cloned(),
                as_attachment: !query.contains_key("inline"),
                cache_control: Some("private".to_owned()),
                ..DownloadOptions::default()
            },
        )
        .await?)
}

/// One recorded download: key, request headers and query string.
type Download = (
    &'static str,
    &'static [(&'static str, &'static str)],
    &'static str,
);

const DOWNLOAD_HEADERS: [&str; 10] = [
    "content-type",
    "content-length",
    "content-range",
    "content-disposition",
    "accept-ranges",
    "etag",
    "cache-control",
    "x-content-type-options",
    "content-security-policy",
    "cross-origin-resource-policy",
];

/// Serve the objects the operations left behind and describe each answer
/// as the recorder did.
///
/// An empty `304`/`416` drops the `content-length: 0` axum's router adds
/// when Starlette sent none (D11, the same normalisation as
/// `storage_http_contract.rs`).
async fn run_downloads(recorded: &Value) -> Value {
    let store: AsyncMinioClient = client(IndexMap::new());
    let etag: String = format!(
        "\"{}\"",
        store
            .stat_object("doc.pdf", None)
            .await
            .expect("stat")
            .etag
            .expect("etag")
    );
    let app: Router = register_exception_handlers(
        Router::new()
            .route("/files/{*key}", get(serve))
            .with_state(store),
        ExceptionHandlerOptions::default(),
    );
    let requests: [Download; 10] = [
        ("copy/a.txt", &[], ""),
        ("doc.pdf", &[("range", "bytes=0-9")], ""),
        ("doc.pdf", &[("range", "bytes=-5")], ""),
        ("doc.pdf", &[("range", "bytes=5000-")], ""),
        ("doc.pdf", &[("range", "bytes=0-1,4-5")], ""),
        ("doc.pdf", &[], "inline=1"),
        ("doc.pdf", &[("if-none-match", "ETAG")], ""),
        (
            "doc.pdf",
            &[("if-range", "\"nope\""), ("range", "bytes=0-1")],
            "",
        ),
        ("naïve key+1.txt", &[], "filename=ol%C3%A1.txt"),
        ("missing.txt", &[], ""),
    ];
    let wanted: &Vec<Value> = recorded["answers"].as_array().expect("answers");
    assert_eq!(requests.len(), wanted.len());
    let mut answers: Vec<Value> = Vec::new();
    for ((key, headers, query), wanted) in requests.into_iter().zip(wanted) {
        let mut uri: String = format!("/files/{}", percent_encode(key));
        if !query.is_empty() {
            uri = format!("{uri}?{query}");
        }
        let mut builder = axum::http::Request::builder().uri(uri);
        for (name, value) in headers {
            builder = builder.header(*name, value.replace("ETAG", &etag));
        }
        let response: Response = app
            .clone()
            .oneshot(builder.body(Body::empty()).expect("request"))
            .await
            .expect("infallible");
        let status: u16 = response.status().as_u16();
        let mut recorded_headers: Map<String, Value> = Map::new();
        for name in DOWNLOAD_HEADERS {
            if let Some(value) = response.headers().get(name) {
                recorded_headers
                    .insert(name.to_owned(), Value::from(value.to_str().expect("ASCII")));
            }
        }
        if matches!(status, 304 | 416)
            && recorded_headers.get("content-length") == Some(&json!("0"))
            && wanted["headers"].get("content-length").is_none()
        {
            recorded_headers.remove("content-length");
        }
        let body = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        answers.push(json!({
            "status": status,
            "headers": recorded_headers,
            "body_sha": hex_sha(&body),
            "body_len": body.len(),
        }));
    }
    json!({"etag": etag, "answers": answers})
}

#[tokio::test(flavor = "multi_thread")]
async fn operations_and_downloads_match_python_on_minio() {
    let recorded: Value = fixtures();
    let scratch: PathBuf = std::env::temp_dir().join(format!("trs-s3-{}", std::process::id()));
    std::fs::create_dir_all(&scratch).expect("scratch");
    let steps: Vec<Value> = run_operations(&scratch).await;
    let _ = std::fs::remove_dir_all(&scratch);
    let wanted: &Vec<Value> = recorded["operations"].as_array().expect("operations");
    assert_eq!(steps.len(), wanted.len());
    for (got, wanted) in steps.iter().zip(wanted) {
        assert_eq!(got, wanted, "{}", wanted["op"]);
    }
    let downloads: Value = run_downloads(&recorded["download"]).await;
    for (index, (got, wanted)) in downloads["answers"]
        .as_array()
        .expect("answers")
        .iter()
        .zip(recorded["download"]["answers"].as_array().expect("answers"))
        .enumerate()
    {
        assert_eq!(got, wanted, "download {index}");
    }
    assert_eq!(downloads["etag"], recorded["download"]["etag"]);
}
