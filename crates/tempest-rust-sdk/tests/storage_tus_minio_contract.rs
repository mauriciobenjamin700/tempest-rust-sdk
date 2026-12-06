//! Contract tests: `S3TusStore` answers and stores as Python's against the
//! disposable MinIO of `scripts/with_minio.sh` (D38).
//!
//! `tests/fixtures/storage_tus.json` (`s3`) is recorded by
//! `scripts/python_storage_tus_fixtures.py`: `make_tus_router` over an
//! `S3TusStore` (prefix `tus`, 8-byte minimum chunk) on a fresh bucket, and
//! after every step each object of the bucket with its content and type.
//! Run through `make test`: without `TEMPEST_TEST_MINIO_ENDPOINT` the test
//! fails.

#![cfg(feature = "minio")]

mod tus_support;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use serde_json::{Value, json};
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::storage::{
    AsyncMinioClient, MinioOptions, ObjectStat, S3TusStore, S3TusStoreOptions, TusObjectClient,
    TusRouterOptions, TusStore, make_tus_router,
};
use tus_support::{
    Calls, Script, ScriptClock, current_user_id, fixtures, latin1_text, on_complete, replay,
};

const BUCKET: &str = "tus-contract";

fn client() -> AsyncMinioClient {
    let variable = |name: &str| {
        std::env::var(name).unwrap_or_else(|_| panic!("{name} is unset: run through `make test`"))
    };
    AsyncMinioClient::new(
        &variable("TEMPEST_TEST_MINIO_ENDPOINT"),
        &variable("TEMPEST_TEST_MINIO_ACCESS_KEY"),
        &variable("TEMPEST_TEST_MINIO_SECRET_KEY"),
        MinioOptions {
            default_bucket: BUCKET.to_owned(),
            ..MinioOptions::default()
        },
    )
    .expect("client")
}

async fn objects(client: &AsyncMinioClient) -> Value {
    let mut found: BTreeMap<String, Value> = BTreeMap::new();
    for key in client.list_objects("", None, true).await.expect("list") {
        let stat: ObjectStat = client.stat_object(&key, None).await.expect("stat");
        let data: Vec<u8> = client.get_object_bytes(&key, None).await.expect("get");
        found.insert(
            key,
            json!({"content": latin1_text(&data), "content_type": stat.content_type}),
        );
    }
    json!(found)
}

async fn empty_bucket(client: &AsyncMinioClient) {
    if client.bucket_exists(None).await.expect("exists") {
        for key in client.list_objects("", None, true).await.expect("list") {
            client.remove_object(&key, None).await.expect("remove");
        }
        client.remove_bucket(None).await.expect("remove bucket");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn every_request_and_stored_object_matches_fastapi() {
    let minio: AsyncMinioClient = client();
    empty_bucket(&minio).await;
    minio.ensure_bucket(None).await.expect("bucket");
    let clock: ScriptClock = ScriptClock::new();
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let objects_client: Arc<dyn TusObjectClient> = Arc::new(minio.clone());
    let store: Arc<dyn TusStore> = Arc::new(S3TusStore::new(
        objects_client,
        S3TusStoreOptions {
            prefix: "tus".to_owned(),
            min_chunk_size: 8,
            ..S3TusStoreOptions::default()
        },
    ));
    let app: Router = register_exception_handlers(
        make_tus_router(
            Arc::clone(&store),
            TusRouterOptions {
                current_user_id: Some(current_user_id()),
                on_complete: Some(on_complete(Arc::clone(&calls))),
                clock: clock.wall(),
                ..TusRouterOptions::default()
            },
        ),
        ExceptionHandlerOptions::default(),
    );
    let script: Script<'_> = Script {
        app,
        clock,
        calls,
        stores: BTreeMap::from([("s3", store)]),
    };
    let steps: Vec<Value> = fixtures()["s3"]["steps"].as_array().expect("steps").clone();
    let failures: Vec<String> = replay(&script, &steps, || objects(&minio)).await;
    empty_bucket(&minio).await;
    assert!(
        failures.is_empty(),
        "{} of {} steps differ:\n{}",
        failures.len(),
        steps.len(),
        failures.join("\n")
    );
}
