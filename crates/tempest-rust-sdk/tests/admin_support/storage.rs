//! The `storage`, `storage_read_only` and `storage_denied` scenarios: the
//! storage browser over a local store in a fresh directory, seeded with the
//! fixture's objects, as `scripts/python_admin_storage_fixtures.py`
//! declares them.

use std::path::PathBuf;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use serde_json::Value;
use tempest_rust_sdk::admin::{
    AdminRouterOptions, AdminStorageClient, AdminSurface, StorageBrowserOptions,
    StorageBrowserService, UserModelAuthBackend,
};
use tempest_rust_sdk::core::BoxFuture;
use tempest_rust_sdk::storage::{
    DownloadableStore, LocalObjectStorageClient, LocalStorageOptions, ObjectStat, ObjectStream,
    PutObjectOptions, StorageError, StreamOptions,
};
use uuid::Uuid;

use super::models::users;
use super::{User, parse_now};

/// Python's `PinnedStore`: the local store with every stat reporting the
/// fixture's `written` instant, since the local store reads the file's
/// mtime.
struct PinnedStore {
    inner: LocalObjectStorageClient,
    written: DateTime<Utc>,
}

impl DownloadableStore for PinnedStore {
    fn stat_object<'a>(
        &'a self,
        key: &'a str,
        bucket: Option<&'a str>,
    ) -> BoxFuture<'a, Result<ObjectStat, StorageError>> {
        Box::pin(async move {
            let mut stat: ObjectStat = self.inner.stat_object(key, bucket).await?;
            stat.last_modified = Some(self.written);
            Ok(stat)
        })
    }

    fn stream_object<'a>(
        &'a self,
        key: &'a str,
        options: StreamOptions,
    ) -> BoxFuture<'a, Result<ObjectStream, StorageError>> {
        Box::pin(self.inner.stream_object(key, options))
    }
}

impl AdminStorageClient for PinnedStore {
    fn list_objects<'a>(
        &'a self,
        prefix: &'a str,
        bucket: Option<&'a str>,
        recursive: bool,
    ) -> BoxFuture<'a, Result<Vec<String>, StorageError>> {
        Box::pin(self.inner.list_objects(prefix, bucket, recursive))
    }

    fn put_object<'a>(
        &'a self,
        key: &'a str,
        data: Vec<u8>,
        options: PutObjectOptions,
    ) -> BoxFuture<'a, Result<String, StorageError>> {
        Box::pin(self.inner.put_object(key, data, options))
    }

    fn remove_object<'a>(
        &'a self,
        key: &'a str,
        bucket: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(self.inner.remove_object(key, bucket))
    }
}

/// The bytes of a seeded object.
fn payload(item: &Value) -> Vec<u8> {
    item.get("base64").and_then(Value::as_str).map_or_else(
        || {
            item["content"]
                .as_str()
                .expect("content")
                .as_bytes()
                .to_vec()
        },
        super::import::decode_base64,
    )
}

/// A fresh local store holding the scenario's objects.
async fn store(scenario: &Value) -> PinnedStore {
    let directory: PathBuf = std::env::temp_dir().join(format!(
        "tempest-admin-storage-{}-{}",
        std::process::id(),
        Uuid::new_v4().simple()
    ));
    let inner: LocalObjectStorageClient = LocalObjectStorageClient::new(
        &directory,
        "http://testserver",
        "contract-signing-secret-of-32-bytes!",
        LocalStorageOptions::default(),
    )
    .expect("store");
    for item in scenario["objects"].as_array().expect("objects") {
        let metadata: IndexMap<String, String> = item["metadata"]
            .as_object()
            .expect("metadata")
            .iter()
            .map(|(name, value)| (name.clone(), value.as_str().expect("value").to_owned()))
            .collect();
        let options: PutObjectOptions = PutObjectOptions {
            content_type: item["content_type"].as_str().expect("type").to_owned(),
            metadata,
            ..PutObjectOptions::default()
        };
        inner
            .put_object(item["key"].as_str().expect("key"), payload(item), options)
            .await
            .expect("seeds");
    }
    PinnedStore {
        inner,
        written: parse_now(&scenario["written"]),
    }
}

/// Python's `StorageBrowserService(**BROWSERS[name])`.
fn browser_options(browser: &Value) -> StorageBrowserOptions {
    let defaults: StorageBrowserOptions = StorageBrowserOptions::default();
    StorageBrowserOptions {
        label: browser["label"].as_str().map(ToOwned::to_owned),
        read_only: browser["read_only"].as_bool().unwrap_or(false),
        page_size: browser["page_size"]
            .as_u64()
            .map_or(defaults.page_size, |size| {
                usize::try_from(size).expect("size")
            }),
        max_upload_bytes: browser["max_upload_bytes"]
            .as_u64()
            .unwrap_or(defaults.max_upload_bytes),
        max_text_bytes: browser["max_text_bytes"]
            .as_u64()
            .unwrap_or(defaults.max_text_bytes),
        ..defaults
    }
}

/// The storage browser and surface policy of the three scenarios; nothing
/// for any other scenario.
pub async fn storage_options(
    scenario: &Value,
    options: &mut AdminRouterOptions<UserModelAuthBackend<User>>,
) {
    let name: &str = scenario["name"].as_str().expect("name");
    if !matches!(name, "storage" | "storage_read_only" | "storage_denied") {
        return;
    }
    let store: PinnedStore = store(scenario).await;
    options.storage = Some(
        StorageBrowserService::new(Arc::new(store), browser_options(&scenario["browser"]))
            .expect("browser"),
    );
    if name == "storage_denied" {
        options.show_logs = true;
        options.surface_policy = Some(Arc::new(
            |_principal: &users::Model, surface: AdminSurface| surface == AdminSurface::Logs,
        ));
    }
}
