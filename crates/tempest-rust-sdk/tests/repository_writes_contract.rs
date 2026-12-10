//! Contract test: the repository's signals and set-based writes against
//! `tests/fixtures/repository_writes.json`, which
//! `scripts/python_repository_writes_fixtures.py` records from the Python
//! SDK.
//!
//! The same steps run in order over SQLite on both sides; each one must
//! give the same result or error, fire the same signals and leave the same
//! table. Python's `ValueError` is the `500` an unhandled one answers.

#![cfg(feature = "sqlite")]

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use sea_orm::{
    ActiveValue, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, IntoActiveModel,
    QueryOrder, Schema, Set,
};
use serde_json::{Map, Value, json};
use tempest_rust_sdk::db::{
    AsyncDatabaseManager, BaseRepository, DatabaseOptions, F, Filters, GetOptions,
    RepositorySignalEnum, SignalHandler, SignalInstance, UpsertConflict, Values, clear_signals,
    connect, disconnect,
};
use tempest_rust_sdk::exceptions::{AppError, ConflictException};
use uuid::Uuid;

mod product {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "WrProduct")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "wr_products")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(20))", unique)]
        pub sku: String,
        #[sea_orm(column_type = "String(StringLen::N(60))")]
        pub name: String,
        #[sea_orm(default_value = 0)]
        pub stock: i32,
        #[sea_orm(default_value = 0.0)]
        pub price: f64,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

use product::{ActiveModel, Entity};

const FIXTURES: &str = include_str!("fixtures/repository_writes.json");

type Repo = BaseRepository<'static, Entity>;
type Log = Arc<Mutex<Vec<Value>>>;

fn text(value: &ActiveValue<String>) -> Option<String> {
    match value {
        ActiveValue::Set(text) | ActiveValue::Unchanged(text) => Some(text.clone()),
        ActiveValue::NotSet => None,
    }
}

fn entry(signal: &str, instance: &SignalInstance<Entity>) -> Value {
    match instance {
        SignalInstance::Unsaved(active) => json!([signal, text(&active.sku), text(&active.name)]),
        SignalInstance::Stored(model) => json!([signal, model.sku, model.name]),
    }
}

fn recorder(log: &Log, signal: RepositorySignalEnum) -> SignalHandler<Entity> {
    let log: Log = Arc::clone(log);
    Arc::new(move |instance: SignalInstance<Entity>| {
        let record: Value = entry(signal.value(), &instance);
        let veto: bool = record[2] == "veto";
        log.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(record);
        Box::pin(async move {
            if veto {
                return Err(ConflictException {
                    message: Some("vetoed".to_owned()),
                    ..ConflictException::default()
                }
                .into());
            }
            Ok(())
        })
    })
}

fn product(sku: &str, name: &str, stock: Option<i32>, price: Option<f64>) -> ActiveModel {
    let mut active: ActiveModel = ActiveModel {
        sku: Set(sku.to_owned()),
        name: Set(name.to_owned()),
        ..Default::default()
    };
    if let Some(stock) = stock {
        active.stock = Set(stock);
    }
    if let Some(price) = price {
        active.price = Set(price);
    }
    active
}

fn object(value: Value) -> Map<String, Value> {
    let Value::Object(map) = value else {
        panic!("an object");
    };
    map
}

fn filters(value: Value) -> Filters {
    object(value)
}

fn triples(rows: Vec<product::Model>) -> Value {
    let mut rows: Vec<Value> = rows
        .into_iter()
        .map(|row| json!([row.sku, row.name, row.stock]))
        .collect();
    rows.sort_by_key(ToString::to_string);
    Value::Array(rows)
}

async fn table(connection: &DatabaseConnection) -> Value {
    Entity::find()
        .order_by_asc(product::Column::Sku)
        .all(connection)
        .await
        .expect("rows")
        .into_iter()
        .map(|row| json!([row.sku, row.name, row.stock, row.price, row.is_active]))
        .collect()
}

async fn call(
    repo: &Repo,
    step: &str,
    ids: &mut HashMap<String, Uuid>,
    handlers: &[(RepositorySignalEnum, SignalHandler<Entity>)],
) -> Result<Value, AppError> {
    let by_id = |sku: &str| ids[sku];
    Ok(match step {
        "add_a" => {
            let row = repo.add(product("a", "Alfa", Some(5), Some(10.0))).await?;
            ids.insert("a".into(), row.id);
            json!(row.sku)
        }
        "add_all_b_c" => {
            let rows = repo
                .add_all(vec![
                    product("b", "Beta", Some(2), None),
                    product("c", "Gama", Some(1), None),
                ])
                .await?;
            for row in &rows {
                ids.insert(row.sku.clone(), row.id);
            }
            json!(rows.iter().map(|row| row.sku.clone()).collect::<Vec<_>>())
        }
        "update_a" => {
            let mut row = repo
                .get_by_id(by_id("a"), GetOptions::default())
                .await?
                .into_active_model();
            row.name = Set("Alfa 2".into());
            json!(repo.update(row).await?.name)
        }
        "update_many_a_b" => {
            let mut first = repo
                .get_by_id(by_id("a"), GetOptions::default())
                .await?
                .into_active_model();
            let mut second = repo
                .get_by_id(by_id("b"), GetOptions::default())
                .await?
                .into_active_model();
            first.stock = Set(7);
            second.stock = Set(3);
            json!(
                repo.update_many(vec![first, second])
                    .await?
                    .iter()
                    .map(|row| row.stock)
                    .collect::<Vec<_>>()
            )
        }
        "soft_delete_c" => json!(repo.soft_delete(by_id("c")).await?.is_active),
        "restore_c" => json!(repo.restore(by_id("c")).await?.is_active),
        "delete_b" | "delete_missing" => {
            repo.delete(by_id("b")).await?;
            Value::Null
        }
        "add_veto" => json!(repo.add(product("v", "veto", None, None)).await?.sku),
        "add_duplicate" => json!(repo.add(product("a", "Outro", None, None)).await?.sku),
        "disconnect_add_d" => {
            for (signal, handler) in handlers {
                if matches!(
                    signal,
                    RepositorySignalEnum::PreSave | RepositorySignalEnum::PostSave
                ) {
                    disconnect::<Entity>(*signal, handler);
                }
            }
            let row = repo.add(product("d", "Delta", Some(4), Some(2.5))).await?;
            ids.insert("d".into(), row.id);
            json!(row.sku)
        }
        _ => set_based(repo, step, ids).await?,
    })
}

/// Run one set-based step.
async fn set_based(
    repo: &Repo,
    step: &str,
    ids: &HashMap<String, Uuid>,
) -> Result<Value, AppError> {
    let by_id = |sku: &str| ids[sku];
    Ok(match step {
        "bulk_update_stock" => json!(
            repo.bulk_update(
                &filters(json!({"sku": "a"})),
                &Values::new().set("stock", F::new("stock") - 1)
            )
            .await?
        ),
        "bulk_update_arithmetic" => json!(
            repo.bulk_update(
                &filters(json!({"stock__gte": 1})),
                &Values::new()
                    .set("price", F::new("price") * 2 + 1)
                    .set("stock", 10 - F::new("stock")),
            )
            .await?
        ),
        "bulk_update_empty" => json!(
            repo.bulk_update(&Filters::new(), &Values::new().set("stock", 0))
                .await?
        ),
        "bulk_update_conflict" => json!(
            repo.bulk_update(
                &filters(json!({"sku": "d"})),
                &Values::new().set("sku", "a")
            )
            .await?
        ),
        "update_returning" => json!(
            repo.update_returning(
                &filters(json!({"sku__in": ["a", "d"]})),
                &Values::new().set("name", "Novo"),
                &["sku", "name", "stock"],
                None,
            )
            .await?
        ),
        "update_returning_no_filter" => json!(
            repo.update_returning(
                &Filters::new(),
                &Values::new().set("name", "Novo"),
                &["sku"],
                None
            )
            .await?
        ),
        "bulk_create_values" => json!(
            repo.bulk_create_values(&[
                object(json!({"sku": "e", "name": "Eco", "stock": 1})),
                object(json!({"sku": "f", "name": "Foxtrot", "price": 3.5})),
            ])
            .await?
        ),
        "bulk_create_values_conflict" => json!(
            repo.bulk_create_values(&[
                object(json!({"sku": "g", "name": "Golf"})),
                object(json!({"sku": "e", "name": "Eco 2"})),
            ])
            .await?
        ),
        "bulk_create_values_empty" => json!(repo.bulk_create_values(&[]).await?),
        step if step.starts_with("upsert_") => upsert(repo, step).await?,
        "delete_batch" => json!(
            repo.delete_batch([by_id("a"), by_id("d"), by_id("b")])
                .await?
        ),
        other => panic!("unknown step {other}"),
    })
}

/// Run one upsert step.
async fn upsert(repo: &Repo, step: &str) -> Result<Value, AppError> {
    Ok(match step {
        "upsert_update_all" => triples(
            repo.bulk_upsert(
                &[
                    object(json!({"sku": "e", "name": "Eco 3", "stock": 9})),
                    object(json!({"sku": "h", "name": "Hotel"})),
                ],
                &["sku"],
                &UpsertConflict::UpdateAll,
            )
            .await?,
        ),
        "upsert_update_columns" => triples(
            repo.bulk_upsert(
                &[object(json!({"sku": "f", "name": "Ignorado", "stock": 6}))],
                &["sku"],
                &UpsertConflict::Update(vec!["stock".into()]),
            )
            .await?,
        ),
        "upsert_set" => triples(
            repo.bulk_upsert(
                &[object(json!({"sku": "f", "name": "x", "stock": 4}))],
                &["sku"],
                &UpsertConflict::Set(
                    Values::new().set("stock", F::new("stock") + F::excluded("stock")),
                ),
            )
            .await?,
        ),
        "upsert_nothing" => triples(
            repo.bulk_upsert(
                &[
                    object(json!({"sku": "f", "name": "x"})),
                    object(json!({"sku": "i", "name": "India"})),
                ],
                &["sku"],
                &UpsertConflict::Nothing,
            )
            .await?,
        ),
        "upsert_empty" => triples(
            repo.bulk_upsert(&[], &["sku"], &UpsertConflict::UpdateAll)
                .await?,
        ),
        other => panic!("unknown step {other}"),
    })
}

#[tokio::test]
async fn every_write_matches_python() {
    let manager =
        AsyncDatabaseManager::new("sqlite+aiosqlite:///:memory:", DatabaseOptions::default());
    manager.connect().await.expect("connects");
    let connection: DatabaseConnection = manager.connection().expect("connected");
    connection
        .execute(&Schema::new(DbBackend::Sqlite).create_table_from_entity(Entity))
        .await
        .expect("table");
    let repo: Repo = BaseRepository::owned(connection.clone());
    let log: Log = Arc::new(Mutex::new(Vec::new()));
    clear_signals();
    let handlers: Vec<(RepositorySignalEnum, SignalHandler<Entity>)> =
        RepositorySignalEnum::MEMBERS
            .into_iter()
            .map(|signal| (signal, recorder(&log, signal)))
            .collect();
    for (signal, handler) in &handlers {
        connect::<Entity>(*signal, Arc::clone(handler));
        connect::<Entity>(*signal, Arc::clone(handler));
    }
    let fixture: Value = serde_json::from_str(FIXTURES).expect("fixture");
    let steps: &Vec<Value> = fixture["steps"].as_array().expect("steps");
    assert_eq!(steps.len(), 26);
    let mut ids: HashMap<String, Uuid> = HashMap::new();
    for expected in steps {
        let step: &str = expected["step"].as_str().expect("step");
        log.lock().unwrap_or_else(PoisonError::into_inner).clear();
        let mut got: Map<String, Value> = Map::new();
        got.insert("step".into(), json!(step));
        match call(&repo, step, &mut ids, &handlers).await {
            Ok(value) => {
                got.insert("ok".into(), value);
            }
            Err(error) if error.status_code == 500 => {
                got.insert("error".into(), json!("ValueError"));
            }
            Err(error) => {
                got.insert("error".into(), json!(error.code));
                got.insert("status".into(), json!(error.status_code));
                got.insert("message".into(), json!(error.message));
            }
        }
        got.insert(
            "signals".into(),
            Value::Array(log.lock().unwrap_or_else(PoisonError::into_inner).clone()),
        );
        got.insert("table".into(), table(&connection).await);
        assert_eq!(Value::Object(got), *expected, "{step}");
    }
    clear_signals();
}
