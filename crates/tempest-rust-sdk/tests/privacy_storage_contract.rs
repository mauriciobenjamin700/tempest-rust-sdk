//! Contract tests: `SubjectObjectStorage` keys, stores, reads, signs and
//! erases as Python's.
//!
//! `tests/fixtures/privacy.json` (`storage`) is recorded by
//! `scripts/python_privacy_fixtures.py` over a `LocalObjectStorageClient` in a
//! temporary directory, links signed at a frozen instant: every step's
//! value or error, the files left on disk, and the erasure error of a store
//! that refuses keys.

#![cfg(all(feature = "storage", feature = "testing"))]

mod privacy_support;
mod storage_support;

use std::fmt::Display;
use std::path::Path;
use std::sync::Arc;

use axum::body::Bytes;
use chrono::TimeDelta;
use indexmap::IndexMap;
use privacy_support::fixtures;
use serde_json::{Value, json};
use storage_support::{FIXTURES_NOW, Scratch, hex, pattern, sha256_hex};
use tempest_rust_sdk::core::BoxFuture;
use tempest_rust_sdk::privacy::{
    SubjectObjectStorage, SubjectObjectStorageOptions, SubjectPresignOptions,
    SubjectPresignPostOptions, SubjectPresignPutOptions, SubjectPutOptions, SubjectReadOptions,
    SubjectStorageClient,
};
use tempest_rust_sdk::storage::{
    LocalObjectStorageClient, LocalStorageOptions, ObjectDeleteError, ObjectStat, ObjectStream,
    PresignedGetOptions, PresignedPost, PresignedPostOptions, PresignedPutOptions,
    PutObjectOptions, StorageError, StreamOptions,
};

/// A client the key checks never reach.
struct Unreachable;

impl SubjectStorageClient for Unreachable {
    fn put_object<'a>(
        &'a self,
        _key: &'a str,
        _data: Bytes,
        _options: PutObjectOptions,
    ) -> BoxFuture<'a, Result<String, StorageError>> {
        unreachable!()
    }

    fn presigned_get_url(
        &self,
        _key: &str,
        _options: PresignedGetOptions,
    ) -> Result<String, StorageError> {
        unreachable!()
    }

    fn presigned_put_url(
        &self,
        _key: &str,
        _options: &PresignedPutOptions,
    ) -> Result<String, StorageError> {
        unreachable!()
    }

    fn presigned_post_policy(
        &self,
        _key: &str,
        _max_bytes: u64,
        _options: PresignedPostOptions,
    ) -> Result<PresignedPost, StorageError> {
        unreachable!()
    }

    fn stat_object<'a>(
        &'a self,
        _key: &'a str,
        _bucket: Option<&'a str>,
    ) -> BoxFuture<'a, Result<ObjectStat, StorageError>> {
        unreachable!()
    }

    fn stream_object<'a>(
        &'a self,
        _key: &'a str,
        _options: StreamOptions,
    ) -> BoxFuture<'a, Result<ObjectStream, StorageError>> {
        unreachable!()
    }

    fn list_objects<'a>(
        &'a self,
        prefix: &'a str,
        _bucket: Option<&'a str>,
        _recursive: bool,
    ) -> BoxFuture<'a, Result<Vec<String>, StorageError>> {
        Box::pin(async move { Ok((0..7).map(|index| format!("{prefix}f{index}")).collect()) })
    }

    fn remove_object<'a>(
        &'a self,
        _key: &'a str,
        _bucket: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        unreachable!()
    }

    fn remove_objects<'a>(
        &'a self,
        keys: Vec<String>,
        _bucket: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Vec<ObjectDeleteError>, StorageError>> {
        Box::pin(async move {
            Ok(keys
                .into_iter()
                .skip(1)
                .map(|key| ObjectDeleteError {
                    key,
                    code: "AccessDenied".to_owned(),
                    message: "denied".to_owned(),
                })
                .collect())
        })
    }
}

/// Python's `{"value": ...}` / `{"error", "message"}` of a call.
fn outcome<T: Into<Value>>(result: Result<T, StorageError>) -> Value {
    match result {
        Ok(value) => json!({"value": value.into()}),
        Err(error) => {
            let kind: &str = match &error {
                StorageError::Invalid(_) => "ValueError",
                StorageError::SubjectErasure(_) => "SubjectErasureError",
                _ => "other",
            };
            json!({"error": kind, "message": error.to_string()})
        }
    }
}

fn storage(prefix: &str) -> Result<SubjectObjectStorage, StorageError> {
    SubjectObjectStorage::new(
        Arc::new(Unreachable),
        SubjectObjectStorageOptions {
            prefix: prefix.to_owned(),
            ..SubjectObjectStorageOptions::default()
        },
    )
}

#[test]
fn prefixes_keys_and_subject_prefixes_match_python() {
    let recorded: Value = fixtures();
    let storage_cases: &Value = &recorded["storage"];
    for case in storage_cases["prefixes"].as_array().expect("prefixes") {
        let prefix: &str = case["prefix"].as_str().expect("prefix");
        let mut actual: Value = outcome(storage(prefix).map(|built| built.prefix().to_owned()));
        actual["prefix"] = json!(prefix);
        assert_eq!(actual, *case);
    }
    let users: SubjectObjectStorage = storage("users").expect("storage");
    for case in storage_cases["keys"].as_array().expect("keys") {
        let (subject, name) = (
            case["subject"].as_str().expect("subject"),
            case["name"].as_str().expect("name"),
        );
        let mut actual: Value = outcome(users.key(subject, name));
        actual["subject"] = json!(subject);
        actual["name"] = json!(name);
        assert_eq!(actual, *case);
    }
    for case in storage_cases["subject_prefixes"]
        .as_array()
        .expect("prefixes")
    {
        let subject: &str = case["subject"].as_str().expect("subject");
        let mut actual: Value = outcome(users.subject_prefix(subject));
        actual["subject"] = json!(subject);
        assert_eq!(actual, *case);
    }
    assert_eq!(users.key(42, "x").expect("int subject"), "users/42/x");
}

/// What the recorder's `digest` reports of a read.
fn digest(data: &[u8]) -> Value {
    json!({"len": data.len(), "sha256": sha256_hex(data), "head": hex(&data[..data.len().min(16)])})
}

/// What the recorder's `post` reports of a presigned `POST`.
fn post(policy: &PresignedPost) -> Value {
    json!({"url": policy.url, "fields": policy.fields, "max_bytes": policy.max_bytes})
}

/// What the recorder's `stat` reports, without `last_modified`.
fn stat(found: &ObjectStat) -> Value {
    json!({
        "bucket": found.bucket,
        "key": found.key,
        "size": found.size,
        "etag": found.etag,
        "content_type": found.content_type,
        "metadata": found.metadata,
    })
}

/// Every file under `root`, relative and sorted, as the recorder lists it.
fn files(root: &Path) -> Vec<String> {
    fn walk(base: &Path, directory: &Path, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(directory).expect("dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                walk(base, &path, out);
            } else {
                out.push(
                    path.strip_prefix(base)
                        .expect("inside")
                        .to_string_lossy()
                        .into_owned(),
                );
            }
        }
    }
    let mut out: Vec<String> = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

async fn read(
    store: &SubjectObjectStorage,
    subject: impl Display,
    max_bytes: Option<u64>,
) -> Value {
    outcome(
        store
            .read(
                subject,
                "exports/2026.zip",
                SubjectReadOptions { max_bytes },
            )
            .await
            .map(|data| digest(&data)),
    )
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one recorded sequence of steps, compared in the fixture's order"
)]
async fn the_steps_on_a_local_store_match_python() {
    let recorded: Value = fixtures();
    let scratch: Scratch = Scratch::new("privacy");
    let client: LocalObjectStorageClient = LocalObjectStorageClient::new(
        scratch.path().join("store"),
        "https://api.example.com",
        "s3cret",
        LocalStorageOptions::default(),
    )
    .expect("client")
    .with_clock(Arc::new(|| FIXTURES_NOW));
    let store: SubjectObjectStorage = SubjectObjectStorage::new(
        Arc::new(client),
        SubjectObjectStorageOptions {
            prefix: "/tenants/acme/users/".to_owned(),
            ..SubjectObjectStorageOptions::default()
        },
    )
    .expect("store");
    let png: SubjectPutOptions = SubjectPutOptions {
        content_type: "image/png".to_owned(),
        metadata: IndexMap::from([("k".to_owned(), "v".to_owned())]),
    };
    let mut steps: Vec<Value> = Vec::new();
    let mut step = |label: &str, result: Value| {
        let mut entry: Value = json!({"step": label});
        entry
            .as_object_mut()
            .expect("entry")
            .extend(result.as_object().expect("outcome").clone());
        steps.push(entry);
    };
    step(
        "put avatar",
        outcome(store.put(1, "avatar.png", &b"PNGDATA"[..], png).await),
    );
    step(
        "put export",
        outcome(
            store
                .put(
                    1,
                    "exports/2026.zip",
                    pattern(300, 7),
                    SubjectPutOptions::default(),
                )
                .await,
        ),
    );
    step(
        "put ten",
        outcome(
            store
                .put(10, "a.txt", &b"ten"[..], SubjectPutOptions::default())
                .await,
        ),
    );
    step(
        "put two",
        outcome(
            store
                .put(2, "b.txt", &b"two"[..], SubjectPutOptions::default())
                .await,
        ),
    );
    step(
        "put bad name",
        outcome(
            store
                .put(1, "../x", &b"x"[..], SubjectPutOptions::default())
                .await,
        ),
    );
    step("names 1", outcome(store.names(1).await));
    step("names 10", outcome(store.names(10).await));
    step("names 3", outcome(store.names(3).await));
    step("names bad", outcome(store.names("a/b").await));
    step(
        "stat avatar",
        outcome(store.stat(1, "avatar.png").await.map(|found| stat(&found))),
    );
    step("read export", read(&store, 1, None).await);
    step("read 10", read(&store, 1, Some(10)).await);
    step("read 301", read(&store, 1, Some(301)).await);
    step("read 0", read(&store, 1, Some(0)).await);
    step(
        "presign",
        outcome(store.presign(1, "avatar.png", SubjectPresignOptions::default())),
    );
    step(
        "presign overrides",
        outcome(store.presign(
            1,
            "avatar.png",
            SubjectPresignOptions {
                expires: TimeDelta::minutes(5),
                filename: Some("me.png".to_owned()),
                media_type: Some("image/png".to_owned()),
                as_attachment: Some(true),
            },
        )),
    );
    step(
        "presign inline",
        outcome(store.presign(
            1,
            "avatar.png",
            SubjectPresignOptions {
                as_attachment: Some(false),
                ..SubjectPresignOptions::default()
            },
        )),
    );
    step(
        "presign bad media",
        outcome(store.presign(
            1,
            "avatar.png",
            SubjectPresignOptions {
                media_type: Some("image".to_owned()),
                ..SubjectPresignOptions::default()
            },
        )),
    );
    step(
        "presign put",
        outcome(store.presign_put(1, "upload.jpg", SubjectPresignPutOptions::default())),
    );
    step(
        "presign put 1h",
        outcome(store.presign_put(
            1,
            "upload.jpg",
            SubjectPresignPutOptions {
                expires: TimeDelta::hours(1),
            },
        )),
    );
    step(
        "presign post",
        outcome(
            store
                .presign_post(1, "upload.jpg", 1024, SubjectPresignPostOptions::default())
                .map(|policy| post(&policy)),
        ),
    );
    step(
        "presign post typed",
        outcome(
            store
                .presign_post(
                    2,
                    "doc.pdf",
                    2048,
                    SubjectPresignPostOptions {
                        content_type: Some("application/pdf".to_owned()),
                        min_bytes: 1,
                        expires: TimeDelta::minutes(30),
                    },
                )
                .map(|policy| post(&policy)),
        ),
    );
    step(
        "presign post inverted",
        outcome(
            store
                .presign_post(
                    1,
                    "x",
                    1,
                    SubjectPresignPostOptions {
                        min_bytes: 5,
                        ..SubjectPresignPostOptions::default()
                    },
                )
                .map(|policy| post(&policy)),
        ),
    );
    step(
        "delete avatar",
        outcome(store.delete(1, "avatar.png").await.map(|()| Value::Null)),
    );
    step(
        "delete missing",
        outcome(store.delete(1, "avatar.png").await.map(|()| Value::Null)),
    );
    step("names 1 after delete", outcome(store.names(1).await));
    step("delete_all 1", outcome(store.delete_all(1).await));
    step("delete_all 1 again", outcome(store.delete_all(1).await));
    step("names 10 after", outcome(store.names(10).await));
    step("delete_all 10", outcome(store.delete_all(10).await));
    let python: &Value = &recorded["storage"];
    let expected: &Vec<Value> = python["steps"].as_array().expect("steps");
    assert_eq!(steps.len(), expected.len());
    for (actual, wanted) in steps.iter().zip(expected) {
        assert_eq!(actual, wanted);
    }
    assert_eq!(json!(files(&scratch.path().join("store"))), python["files"]);
}

#[tokio::test]
async fn a_refused_key_is_an_erasure_error_as_python() {
    let recorded: Value = fixtures();
    let python: &Value = &recorded["storage"]["erasure_error"];
    let error: StorageError = storage("users")
        .expect("storage")
        .delete_all(7)
        .await
        .expect_err("refused");
    assert_eq!(
        error.to_string(),
        python["message"].as_str().expect("message")
    );
    let StorageError::SubjectErasure(erasure) = error else {
        panic!("not an erasure error");
    };
    assert_eq!(
        erasure.subject_id,
        python["subject_id"].as_str().expect("id")
    );
    let errors: Vec<Value> = erasure
        .errors
        .iter()
        .map(|error| json!({"key": error.key, "code": error.code, "message": error.message}))
        .collect();
    assert_eq!(json!(errors), python["errors"]);
}
