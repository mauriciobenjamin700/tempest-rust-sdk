//! Shared helpers of the S3 contract tests: the recorded fixture, the
//! client of a recorded spec, and outcomes in the recorder's shape.

#![allow(dead_code)]

use std::sync::Arc;

use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use serde_json::{Value, json};
use tempest_rust_sdk::storage::{AsyncS3Client, S3Credential, S3Options, StorageError};

const FIXTURES: &str = include_str!("../fixtures/storage_s3.json");

/// The recorded fixture document.
pub fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("valid JSON")
}

/// The instant the recorder froze: 2026-01-02T03:04:05.678901Z.
pub fn now() -> DateTime<Utc> {
    DateTime::from_timestamp(1_767_323_045, 678_901_000).expect("instant")
}

fn text(spec: &Value, name: &str) -> Option<String> {
    spec.get(name)
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
}

/// The client a recorded spec builds (`bucket_credentials` as
/// `[access_key, secret_key]` pairs), dating signatures with [`now`].
pub fn build(spec: &Value) -> Result<AsyncS3Client, StorageError> {
    let defaults: S3Options = S3Options::default();
    let credentials: IndexMap<String, S3Credential> = spec
        .get("bucket_credentials")
        .and_then(Value::as_object)
        .map(|routes| {
            routes
                .iter()
                .map(|(bucket, pair)| {
                    (
                        bucket.clone(),
                        S3Credential::new(
                            pair[0].as_str().expect("key"),
                            pair[1].as_str().expect("secret"),
                        ),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    let options: S3Options = S3Options {
        default_bucket: text(spec, "default_bucket").unwrap_or(defaults.default_bucket),
        secure: spec.get("secure").and_then(Value::as_bool).unwrap_or(false),
        region: text(spec, "region").unwrap_or(defaults.region),
        session_token: text(spec, "session_token"),
        public_endpoint: text(spec, "public_endpoint"),
        public_secure: spec.get("public_secure").and_then(Value::as_bool),
        accel_redirect: spec
            .get("accel_redirect")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        accel_prefix: text(spec, "accel_prefix").unwrap_or(defaults.accel_prefix),
        enabled: spec.get("enabled").and_then(Value::as_bool).unwrap_or(true),
        bucket_credentials: credentials,
    };
    Ok(AsyncS3Client::new(
        spec["endpoint"].as_str().expect("endpoint"),
        spec["access_key"].as_str().expect("access_key"),
        spec["secret_key"].as_str().expect("secret_key"),
        options,
    )?
    .with_clock(Arc::new(now)))
}

/// The recorder's `failure`: the Python type name and `str(exc)`.
pub fn failure(error: &StorageError) -> Value {
    let kind: &str = match error {
        StorageError::Invalid(_) => "ValueError",
        StorageError::Disabled(_) => "IntegrationDisabledException",
        StorageError::Refused(_) => "StorageException",
        StorageError::Unavailable(_) => "StorageUnavailableException",
        StorageError::ObjectNotFound(_) => "StorageObjectNotFoundException",
        _ => "OSError",
    };
    json!({"error": kind, "message": error.to_string()})
}

/// The recorder's `outcome`.
pub fn outcome<T: Into<Value>>(result: Result<T, StorageError>) -> Value {
    match result {
        Ok(value) => json!({"ok": value.into()}),
        Err(error) => failure(&error),
    }
}
