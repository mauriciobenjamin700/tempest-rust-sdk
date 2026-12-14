//! The `upload` scenario: `up_docs` with a required PDF receipt and an
//! optional photo over an in-memory storage, as
//! `scripts/python_admin_upload_fixtures.py` declares it.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use chrono::TimeDelta;
use indexmap::IndexMap;
use tempest_rust_sdk::admin::{AdminModel, AdminModelOptions, UploadResult, UploadStorage};
use tempest_rust_sdk::core::{BoxError, BoxFuture};

use super::strings;

pub mod up_docs {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "UpDoc")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "up_docs")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(40))")]
        pub title: String,
        #[sea_orm(column_type = "String(StringLen::N(255))")]
        pub receipt: String,
        #[sea_orm(column_type = "String(StringLen::N(255))", nullable)]
        pub photo: Option<String>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

/// Python's `MemoryUploadStorage`: every object in a map, and the fixed
/// fake URL `https://files.example/<key>` as the presigned link.
#[derive(Debug, Default)]
pub struct MemoryUploadStorage {
    objects: Mutex<BTreeMap<String, Vec<u8>>>,
}

impl UploadStorage for MemoryUploadStorage {
    fn write_stream<'a>(
        &'a self,
        key: &'a str,
        data: Vec<u8>,
        _content_type: &'a str,
    ) -> BoxFuture<'a, Result<UploadResult, BoxError>> {
        Box::pin(async move {
            let size: u64 = data.len() as u64;
            self.objects
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(key.to_owned(), data);
            Ok(UploadResult {
                key: key.to_owned(),
                size,
                path: None,
                url: None,
            })
        })
    }

    fn delete<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<bool, BoxError>> {
        Box::pin(async move {
            Ok(self
                .objects
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(key)
                .is_some())
        })
    }

    fn exists<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<bool, BoxError>> {
        Box::pin(async move {
            Ok(self
                .objects
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains_key(key))
        })
    }

    fn presigned_url<'a>(
        &'a self,
        key: &'a str,
        _expires: TimeDelta,
    ) -> BoxFuture<'a, Result<Option<String>, BoxError>> {
        Box::pin(async move { Ok(Some(format!("https://files.example/{key}"))) })
    }
}

pub fn upload_models() -> Vec<AdminModel> {
    vec![
        AdminModel::new::<up_docs::Entity>(AdminModelOptions {
            list_display: Some(strings(&["title", "receipt", "photo"])),
            upload_fields: strings(&["receipt", "photo"]),
            upload_storage: Some(Arc::new(MemoryUploadStorage::default())),
            upload_accept: IndexMap::from([("receipt".to_owned(), strings(&["application/pdf"]))]),
            ..AdminModelOptions::default()
        })
        .expect("up_docs"),
    ]
}

#[test]
fn upload_options_are_checked() {
    let no_storage = AdminModel::new::<up_docs::Entity>(AdminModelOptions {
        upload_fields: vec!["receipt".to_owned()],
        ..AdminModelOptions::default()
    })
    .expect_err("refused");
    assert_eq!(
        no_storage.to_string(),
        "AdminModel `upload_fields` requires an `upload_storage` (e.g. LocalUploadStorage / S3UploadStorage)."
    );
    let storage: Arc<dyn UploadStorage> = Arc::new(
        tempest_rust_sdk::admin::LocalUploadStorage::new(std::env::temp_dir()).expect("temp dir"),
    );
    let stray = AdminModel::new::<up_docs::Entity>(AdminModelOptions {
        upload_fields: vec!["receipt".to_owned()],
        upload_storage: Some(storage),
        upload_accept: [
            ("title".to_owned(), vec!["text/plain".to_owned()]),
            ("photo".to_owned(), vec!["image/png".to_owned()]),
        ]
        .into_iter()
        .collect(),
        ..AdminModelOptions::default()
    })
    .expect_err("refused");
    assert_eq!(
        stray.to_string(),
        "AdminModel `upload_accept` names fields that are not `upload_fields`: photo, title"
    );
}
