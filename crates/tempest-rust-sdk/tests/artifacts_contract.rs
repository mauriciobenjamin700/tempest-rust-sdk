//! Contract tests: the artifact registry, the manifest builder and the
//! file digest answer what the Python SDK answers.
//!
//! `tests/fixtures/artifacts.json` is recorded by
//! `scripts/python_artifacts_fixtures.py`: the `ArtifactRegistry` calls on
//! SQLite with the rows they returned and every row's `is_current` after
//! each, the manifest of the final state, `file_digest` around the 1 MiB
//! chunk boundary and the mixin's columns.
#![cfg(feature = "sqlite")]

use std::collections::BTreeMap;
use std::fmt::Write;

use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait,
    IdenStatic, Iterable, Schema, Set,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempest_rust_sdk::artifacts::{
    ArtifactManifestEntry, ArtifactRegistry, build_manifest_entries, file_digest,
};
use tempest_rust_sdk::core::BoxError;
use tempest_rust_sdk::db::{AsyncDatabaseManager, BaseRepository, DatabaseOptions};
use uuid::Uuid;

mod artifact {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ArtifactModel", artifact_version)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "af_model_versions")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

const FIXTURES: &str = include_str!("fixtures/artifacts.json");

const ROWS: [(&str, &str, &str, &str); 3] = [
    (
        "00000000-0000-4000-8000-0000000000a1",
        "detect",
        "1.0.0",
        "models/detect/1.0.0.onnx",
    ),
    (
        "00000000-0000-4000-8000-0000000000a2",
        "detect",
        "1.1.0",
        "models/detect/1.1.0.onnx",
    ),
    (
        "00000000-0000-4000-8000-0000000000b1",
        "classify",
        "",
        "models/classify/x.onnx",
    ),
];

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

async fn database() -> (AsyncDatabaseManager, DatabaseConnection) {
    let manager =
        AsyncDatabaseManager::new("sqlite+aiosqlite:///:memory:", DatabaseOptions::default());
    manager.connect().await.expect("connects");
    let connection: DatabaseConnection = manager.connection().expect("connected");
    connection
        .execute(&Schema::new(DbBackend::Sqlite).create_table_from_entity(artifact::Entity))
        .await
        .expect("table");
    for (id, name, version, file_key) in ROWS {
        artifact::ActiveModel {
            id: Set(id.parse().expect("uuid")),
            name: Set(name.to_owned()),
            version: Set(version.to_owned()),
            file_key: Set(file_key.to_owned()),
            is_current: Set(false),
            ..Default::default()
        }
        .insert(&connection)
        .await
        .expect("row");
    }
    (manager, connection)
}

fn row(model: &artifact::Model) -> Value {
    json!({
        "id": model.id.to_string(),
        "name": model.name,
        "version": model.version,
        "file_key": model.file_key,
        "is_current": model.is_current,
    })
}

async fn flags(connection: &DatabaseConnection) -> Value {
    let rows: Vec<artifact::Model> = artifact::Entity::find()
        .all(connection)
        .await
        .expect("rows");
    let flags: BTreeMap<String, bool> = rows
        .iter()
        .map(|model| (model.id.to_string(), model.is_current))
        .collect();
    json!(flags)
}

#[tokio::test]
async fn the_registry_answers_as_python() {
    let (_manager, connection) = database().await;
    for step in fixtures()["calls"].as_array().expect("calls") {
        let registry = ArtifactRegistry::new(BaseRepository::<artifact::Entity>::new(&connection));
        let mut ours: Value = json!({"call": step["call"]});
        if let Some(arg) = step.get("arg") {
            ours["arg"] = arg.clone();
        }
        let arg: &str = step["arg"].as_str().unwrap_or_default();
        match step["call"].as_str().expect("call") {
            "current" => {
                let found = registry.current(arg).await.expect("current");
                ours["row"] = found.as_ref().map_or(Value::Null, row);
            }
            "list_current" => {
                let mut rows: Vec<Value> = registry
                    .list_current()
                    .await
                    .expect("list")
                    .iter()
                    .map(row)
                    .collect();
                rows.sort_by_key(|value| value["name"].as_str().unwrap_or_default().to_owned());
                ours["rows"] = Value::Array(rows);
            }
            _ => match registry.activate(arg.parse::<Uuid>().expect("uuid")).await {
                Ok(model) => ours["row"] = row(&model),
                Err(error) => {
                    ours["error"] = json!({
                        "status": error.status_code,
                        "code": error.code,
                        "message": error.message,
                    });
                }
            },
        }
        ours["flags"] = flags(&connection).await;
        assert_eq!(&ours, step, "{step}");
    }
    let registry = ArtifactRegistry::new(BaseRepository::<artifact::Entity>::new(&connection));
    let mut manifest: Vec<ArtifactManifestEntry> =
        build_manifest_entries(&registry, |model: &artifact::Model| {
            let data: Vec<u8> = model.file_key.clone().into_bytes();
            async move {
                let sha256: String =
                    Sha256::digest(&data)
                        .iter()
                        .fold(String::new(), |mut out, byte| {
                            let _ = write!(out, "{byte:02x}");
                            out
                        });
                Ok::<(String, u64), BoxError>((sha256, data.len() as u64))
            }
        })
        .await
        .expect("manifest");
    manifest.sort_by(|left, right| left.name.cmp(&right.name));
    assert_eq!(
        serde_json::to_value(&manifest).expect("json"),
        fixtures()["manifest"]
    );
}

#[tokio::test]
async fn file_digest_is_the_python_digest() {
    let folder = std::env::temp_dir().join(format!("tempest-artifacts-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&folder).expect("folder");
    for case in fixtures()["digests"].as_array().expect("digests") {
        let size: usize = usize::try_from(case["size"].as_u64().expect("size")).expect("fits");
        let path = folder.join(format!("{size}.bin"));
        let content: Vec<u8> = (0..size)
            .map(|index| u8::try_from(index % 251).expect("fits"))
            .collect();
        std::fs::write(&path, content).expect("write");
        let (sha256, reported) = file_digest(&path).await.expect("digest");
        assert_eq!(sha256, case["sha256"].as_str().expect("sha256"), "{case}");
        assert_eq!(
            reported,
            case["reported"].as_u64().expect("reported"),
            "{case}"
        );
        std::fs::write(&path, b"changed").expect("rewrite");
        assert_eq!(file_digest(&path).await.expect("memoized").0, sha256);
    }
    std::fs::remove_dir_all(&folder).expect("cleanup");
}

#[test]
fn the_mixin_adds_the_python_columns() {
    let recorded: Value = fixtures();
    for column in recorded["columns"].as_array().expect("columns") {
        let name: &str = column["name"].as_str().expect("name");
        let ours = artifact::Column::iter()
            .find(|candidate| candidate.as_str() == name)
            .expect("column exists");
        assert_eq!(
            ours.def().is_null(),
            column["nullable"].as_bool().expect("nullable"),
            "{name}"
        );
    }
    let indexed: Vec<String> = Schema::new(DbBackend::Sqlite)
        .create_index_from_entity(artifact::Entity)
        .iter()
        .flat_map(|index| index.get_index_spec().get_column_names())
        .filter(|column| ["name", "version", "file_key", "is_current"].contains(&column.as_str()))
        .collect();
    assert_eq!(indexed, vec!["name".to_owned()]);
}
