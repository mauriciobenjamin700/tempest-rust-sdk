//! Contract tests: the S3 client signs what Python's `AsyncMinIOClient`
//! signs, byte for byte.
//!
//! `tests/fixtures/storage_s3.json` (`presign`) is recorded by
//! `scripts/python_storage_s3_fixtures.py` at a frozen instant: ten clients
//! (MinIO, split endpoint, AWS virtual-host and dual-stack, Aliyun, STS
//! session token, anonymous, `X-Accel-Redirect`, routed buckets) and their
//! presigned `GET`, `PUT`, `POST` policies and nginx hand-offs, plus the
//! constructor and argument errors. Signing is local: no store is needed.

#![cfg(feature = "minio")]

mod s3_support;

use axum::response::Response;
use chrono::TimeDelta;
use indexmap::IndexMap;
use s3_support::{build, failure, fixtures, outcome};
use serde_json::{Map, Value, json};
use tempest_rust_sdk::storage::{
    AccelRedirectOptions, AsyncMinioClient, PresignedGetOptions, PresignedGetUrlsOptions,
    PresignedPost, PresignedPostOptions, PresignedPutOptions, StorageError, StreamOptions,
    download_overrides,
};

fn text(case: &Value, name: &str) -> Option<String> {
    case.get(name)
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
}

fn seconds(case: &Value, default: TimeDelta) -> TimeDelta {
    case.get("expires")
        .and_then(Value::as_i64)
        .map_or(default, TimeDelta::seconds)
}

#[expect(clippy::needless_pass_by_value, reason = "the `Result::map` argument")]
fn post_value(post: PresignedPost) -> Value {
    json!({"url": post.url, "max_bytes": post.max_bytes, "fields": post.fields})
}

#[expect(clippy::needless_pass_by_value, reason = "the `Result::map` argument")]
fn accel_value(response: Response) -> Value {
    let headers: Vec<Value> = response
        .headers()
        .iter()
        .map(|(name, value)| json!([name.as_str(), value.to_str().expect("ASCII")]))
        .collect();
    json!({"status": response.status().as_u16(), "headers": headers})
}

#[expect(
    clippy::too_many_lines,
    reason = "one block per recorded presign family"
)]
fn presign_client(client: &AsyncMinioClient, cases: &Value) -> Value {
    let mut get: Vec<Value> = Vec::new();
    for case in cases["get"].as_array().expect("get") {
        get.push(outcome(client.presigned_get_url(
            case["key"].as_str().expect("key"),
            PresignedGetOptions {
                bucket: text(case, "bucket"),
                expires: seconds(case, TimeDelta::hours(1)),
                filename: text(case, "filename"),
                media_type: text(case, "media_type"),
                as_attachment: case.get("as_attachment").and_then(Value::as_bool),
            },
        )));
    }
    let put: Vec<Value> = ["avatar.png", "dir/naïve file (1).txt"]
        .into_iter()
        .map(|key| outcome(client.presigned_put_url(key, &PresignedPutOptions::default())))
        .collect();
    let mut post: Vec<Value> = Vec::new();
    for case in cases["post"].as_array().expect("post") {
        post.push(outcome(
            client
                .presigned_post_policy(
                    case["key"].as_str().expect("key"),
                    case["max_bytes"].as_u64().expect("max_bytes"),
                    PresignedPostOptions {
                        content_type: text(case, "content_type"),
                        min_bytes: case.get("min_bytes").and_then(Value::as_u64).unwrap_or(0),
                        bucket: text(case, "bucket"),
                        expires: seconds(case, TimeDelta::minutes(15)),
                    },
                )
                .map(post_value),
        ));
    }
    let mut accel: Vec<Value> = Vec::new();
    for case in cases["accel"].as_array().expect("accel") {
        accel.push(outcome(
            client
                .accel_redirect_response(
                    case["key"].as_str().expect("key"),
                    AccelRedirectOptions {
                        internal_prefix: text(case, "internal_prefix"),
                        filename: text(case, "filename"),
                        media_type: text(case, "media_type"),
                        as_attachment: case
                            .get("as_attachment")
                            .and_then(Value::as_bool)
                            .unwrap_or(true),
                        cache_control: text(case, "cache_control"),
                        headers: case
                            .get("headers")
                            .and_then(Value::as_object)
                            .map(|headers| {
                                headers
                                    .iter()
                                    .map(|(name, value)| {
                                        (name.clone(), value.as_str().expect("value").to_owned())
                                    })
                                    .collect()
                            })
                            .unwrap_or_default(),
                        ..AccelRedirectOptions::default()
                    },
                )
                .map(accel_value),
        ));
    }
    let urls: Value = outcome(
        client
            .presigned_get_urls(
                ["b", "a", "b"],
                &PresignedGetUrlsOptions {
                    expires: TimeDelta::minutes(5),
                    ..PresignedGetUrlsOptions::default()
                },
            )
            .map(|urls| serde_json::to_value(urls).expect("JSON")),
    );
    let urls_zero: Value = outcome(
        client
            .presigned_get_urls(
                ["a"],
                &PresignedGetUrlsOptions {
                    max_concurrency: 0,
                    ..PresignedGetUrlsOptions::default()
                },
            )
            .map(|urls| serde_json::to_value(urls).expect("JSON")),
    );
    json!({
        "attributes": {
            "public_endpoint": client.public_endpoint(),
            "public_secure": client.public_secure(),
            "routed_buckets": client.routed_buckets(),
        },
        "get": get,
        "put": put,
        "post": post,
        "accel": accel,
        "urls": urls,
        "urls_zero": urls_zero,
    })
}

#[test]
fn presigned_links_match_python_byte_for_byte() {
    let recorded: Value = fixtures()["presign"].clone();
    let cases: Value = recorded["cases"].clone();
    let results: &Map<String, Value> = recorded["results"].as_object().expect("results");
    assert_eq!(results.len(), 10);
    for (name, wanted) in results {
        let client: AsyncMinioClient = build(&recorded["clients"][name]).expect("client");
        let got: Value = presign_client(&client, &cases);
        for part in [
            "attributes",
            "get",
            "put",
            "post",
            "accel",
            "urls",
            "urls_zero",
        ] {
            assert_eq!(got[part], wanted[part], "{name}: {part}");
        }
    }
}

#[test]
fn constructor_errors_match_python() {
    let recorded: Value = fixtures()["presign"].clone();
    for case in recorded["constructors"].as_array().expect("constructors") {
        let got: Value = match build(&case["spec"]) {
            Ok(_) => json!({"ok": null}),
            Err(error) => failure(&error),
        };
        let mut wanted: Map<String, Value> = case.as_object().expect("case").clone();
        wanted.remove("spec");
        assert_eq!(got, Value::Object(wanted), "{}", case["spec"]);
    }
}

#[tokio::test]
async fn a_disabled_client_refuses_like_python() {
    let recorded: Value = fixtures()["presign"]["disabled"].clone();
    let client: AsyncMinioClient = build(&json!({
        "endpoint": "localhost:9000", "access_key": "a", "secret_key": "b", "enabled": false,
    }))
    .expect("client");
    assert!(!client.enabled());
    let got: Value = json!({
        "get": outcome(client.presigned_get_url("k", PresignedGetOptions::default())),
        "put": outcome(client.presigned_put_url("k", &PresignedPutOptions::default())),
        "post": outcome(client.presigned_post_policy("k", 1, PresignedPostOptions::default()).map(post_value)),
        "accel": outcome(client.accel_redirect_response("k", AccelRedirectOptions::default()).map(accel_value)),
        "stat": outcome(client.stat_object("k", None).await.map(|_| Value::Null)),
        "list_buckets": outcome(client.list_buckets().await),
        "remove_none": outcome(client.remove_objects(Vec::<String>::new(), None).await.map(|errors| errors.len() as u64).map(|_| json!([]))),
    });
    assert_eq!(got, recorded);
    let stream: Result<_, StorageError> = client.stream_object("k", StreamOptions::default()).await;
    assert!(matches!(stream, Err(StorageError::Disabled(_))));
}

#[test]
fn download_overrides_match_python() {
    let recorded: Value = fixtures()["presign"]["overrides"].clone();
    let to_value =
        |overrides: IndexMap<String, String>| serde_json::to_value(overrides).expect("JSON");
    let got: Value = json!([
        outcome(download_overrides("dir/a.txt", None, None, None).map(to_value)),
        outcome(download_overrides("dir/a.txt", Some(""), Some("text/plain"), None).map(to_value)),
        outcome(download_overrides("dir/a.txt", Some("b c.txt"), None, Some(false)).map(to_value)),
        outcome(download_overrides("a", None, Some("text"), None).map(to_value)),
    ]);
    assert_eq!(got, recorded);
}

#[test]
fn the_recorded_instant_is_the_test_clock() {
    let recorded: Value = fixtures()["presign"]["now"].clone();
    assert_eq!(
        recorded,
        json!(
            s3_support::now()
                .format("%Y-%m-%dT%H:%M:%S%.6f+00:00")
                .to_string()
        )
    );
}
