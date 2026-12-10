//! Contract test: a tenant-scoped repository reads, writes and refuses
//! what Python's `TenantScopedRepository` does.
//!
//! `tests/fixtures/tenant.json` is recorded by
//! `scripts/python_tenant_fixtures.py`: two rows of tenant `A`, one of
//! tenant `B`, and steps through a repository bound to `A`, each with its
//! result and the table after it. Here the same steps run through a
//! `BaseRepository::for_tenant`.
#![cfg(feature = "sqlite")]

use sea_orm::{
    ActiveModelTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, IntoActiveModel,
    QueryOrder, Schema, Set,
};
use serde_json::{Map, Value, json};
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::db::{
    AsyncDatabaseManager, BaseRepository, CursorPaginateOptions, DatabaseOptions, GetOptions,
    ListOptions, PaginateOptions, SearchOptions, TenantScopedRepository, UpsertConflict, Values,
    WhereOptions,
};
use uuid::Uuid;

const FIXTURES: &str = include_str!("fixtures/tenant.json");

mod item {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "TnItem")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "tn_items")]
    pub struct Model {
        pub tenant_id: Uuid,
        #[sea_orm(unique, column_type = "String(StringLen::N(20))")]
        pub sku: String,
        #[sea_orm(column_type = "String(StringLen::N(40))")]
        pub name: String,
        #[sea_orm(default_value = 0)]
        pub stock: i32,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod plain {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "TnPlain")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "tn_plain")]
    pub struct Model {
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

type Scoped = TenantScopedRepository<'static, item::Entity>;
type Plain = BaseRepository<'static, item::Entity>;

const TENANT_A: Uuid = Uuid::from_u128(0xA);
const TENANT_B: Uuid = Uuid::from_u128(0xB);

fn letter(tenant: Uuid) -> String {
    match tenant {
        TENANT_A => "A".to_owned(),
        TENANT_B => "B".to_owned(),
        other => other.to_string(),
    }
}

fn skus(rows: &[item::Model]) -> Value {
    json!(rows.iter().map(|row| row.sku.clone()).collect::<Vec<_>>())
}

fn object(value: &Value) -> Map<String, Value> {
    value.as_object().expect("object").clone()
}

async fn seeded() -> DatabaseConnection {
    let manager =
        AsyncDatabaseManager::new("sqlite+aiosqlite:///:memory:", DatabaseOptions::default());
    manager.connect().await.expect("connects");
    let db: DatabaseConnection = manager.connection().expect("connected");
    let schema = Schema::new(DbBackend::Sqlite);
    db.execute(&schema.create_table_from_entity(item::Entity))
        .await
        .expect("table");
    db.execute(&schema.create_table_from_entity(plain::Entity))
        .await
        .expect("table");
    for (index, tenant, sku, name) in [
        (1, TENANT_A, "a1", "Alfa"),
        (2, TENANT_A, "a2", "Beta"),
        (3, TENANT_B, "b1", "Bravo"),
    ] {
        tempest_rust_sdk::db::stamp::<item::Entity, _>(
            item::ActiveModel {
                id: Set(Uuid::from_u128(index)),
                tenant_id: Set(tenant),
                sku: Set(sku.to_owned()),
                name: Set(name.to_owned()),
                stock: Set(0),
                ..Default::default()
            },
            true,
        )
        .insert(&db)
        .await
        .expect("seed");
    }
    db
}

async fn table(db: &DatabaseConnection) -> Value {
    let rows: Vec<item::Model> = item::Entity::find()
        .order_by_asc(item::Column::Sku)
        .all(db)
        .await
        .expect("rows");
    json!(
        rows.iter()
            .map(|row| json!([row.sku, letter(row.tenant_id), row.name, row.stock]))
            .collect::<Vec<_>>()
    )
}

fn new_item(sku: &str, name: &str) -> item::ActiveModel {
    item::ActiveModel {
        tenant_id: Set(TENANT_B),
        sku: Set(sku.to_owned()),
        name: Set(name.to_owned()),
        stock: Set(0),
        ..Default::default()
    }
}

async fn reads(repo: &Scoped, step: &str) -> Result<Value, AppError> {
    let by_sku = || ListOptions::<item::Entity> {
        order_by: Some(item::Column::Sku),
        ..Default::default()
    };
    Ok(match step {
        "list" => skus(&repo.list(&Map::new(), by_sku()).await?),
        "list_other_tenant_filter" => skus(
            &repo
                .list(
                    &object(&json!({"tenant_id": TENANT_B.to_string()})),
                    by_sku(),
                )
                .await?,
        ),
        "count" => json!(repo.count(&Map::new(), WhereOptions::default()).await?),
        "exists_other" => json!(
            repo.exists(&object(&json!({"sku": "b1"})), WhereOptions::default())
                .await?
        ),
        "get_by_id_other" => json!(
            repo.get_by_id(Uuid::from_u128(3), GetOptions::default())
                .await?
                .sku
        ),
        "get_other" => json!(
            repo.get(&object(&json!({"sku": "b1"})), GetOptions::default())
                .await?
                .sku
        ),
        "first_desc" => {
            let options = ListOptions::<item::Entity> {
                order_by: Some(item::Column::Sku),
                ascending: false,
                ..Default::default()
            };
            json!(repo.first(&Map::new(), options).await?.map(|row| row.sku))
        }
        "paginate" => {
            let options = PaginateOptions {
                order_by: Some("sku".to_owned()),
                page_size: 10,
                ..Default::default()
            };
            let page = repo.paginate(&Map::new(), options).await?;
            json!({"items": skus(&page.items), "total": page.total})
        }
        "cursor_paginate" => {
            let options = CursorPaginateOptions {
                order_by: "sku".to_owned(),
                ascending: true,
                limit: 10,
                ..Default::default()
            };
            skus(&repo.cursor_paginate(&Map::new(), options).await?.items)
        }
        "search" => {
            let mut rows = repo
                .search("a", &["name"], SearchOptions::default())
                .await?;
            rows.sort_by(|left, right| left.sku.cmp(&right.sku));
            skus(&rows)
        }
        other => panic!("unknown read {other}"),
    })
}

async fn updates(repo: &Scoped, plain: &Plain, step: &str) -> Result<Value, AppError> {
    let mine = |id: u128| repo.get_by_id(Uuid::from_u128(id), GetOptions::default());
    Ok(match step {
        "update_own" => {
            let mut row: item::ActiveModel = mine(1).await?.into_active_model();
            row.name = Set("Alfa 2".to_owned());
            json!(repo.update(row).await?.name)
        }
        "update_other" => {
            let mut row: item::ActiveModel = plain
                .get_by_id(Uuid::from_u128(3), GetOptions::default())
                .await?
                .into_active_model();
            row.name = Set("Hacked".to_owned());
            json!(repo.update(row).await?.name)
        }
        "update_move" => {
            let mut row: item::ActiveModel = mine(1).await?.into_active_model();
            row.tenant_id = Set(TENANT_B);
            json!(repo.update(row).await?.name)
        }
        "update_many_own" => {
            let mut first: item::ActiveModel = mine(1).await?.into_active_model();
            let mut second: item::ActiveModel = mine(2).await?.into_active_model();
            first.stock = Set(3);
            second.stock = Set(4);
            let rows = repo.update_many(vec![first, second]).await?;
            json!(rows.iter().map(|row| row.stock).collect::<Vec<_>>())
        }
        "bulk_update" => json!(
            repo.bulk_update(
                &object(&json!({"sku__in": ["a1", "b1"]})),
                &Values::from(object(&json!({"stock": 9}))),
            )
            .await?
        ),
        "bulk_update_move" => json!(
            repo.bulk_update(
                &object(&json!({"sku": "a1"})),
                &Values::from(object(&json!({"tenant_id": TENANT_B.to_string()}))),
            )
            .await?
        ),
        "update_returning" => json!(
            repo.update_returning(
                &object(&json!({"stock__gte": 0})),
                &Values::from(object(&json!({"name": "Novo"}))),
                &["sku"],
                None,
            )
            .await?
        ),
        other => panic!("unknown update {other}"),
    })
}

async fn writes(repo: &Scoped, plain: &Plain, step: &str) -> Result<Value, AppError> {
    Ok(match step {
        "add_stamps" => json!(letter(repo.add(new_item("a3", "Gama")).await?.tenant_id)),
        "add_all_stamps" => {
            let rows = repo.add_all(vec![new_item("a4", "Delta")]).await?;
            json!(
                rows.iter()
                    .map(|row| letter(row.tenant_id))
                    .collect::<Vec<_>>()
            )
        }
        "bulk_create_values_stamps" => json!(
            repo.bulk_create_values(&[object(
                &json!({"sku": "a5", "name": "Eco", "tenant_id": TENANT_B.to_string()})
            )])
            .await?
        ),
        "upsert_other_conflict" => skus(
            &repo
                .bulk_upsert(
                    &[object(&json!({"sku": "b1", "name": "Taken", "stock": 1}))],
                    &["sku"],
                    &UpsertConflict::UpdateAll,
                )
                .await?,
        ),
        "upsert_own_conflict" => {
            let rows = repo
                .bulk_upsert(
                    &[object(&json!({"sku": "a2", "name": "Beta 2", "stock": 2}))],
                    &["sku"],
                    &UpsertConflict::UpdateAll,
                )
                .await?;
            json!(
                rows.iter()
                    .map(|row| json!([row.sku, row.name, row.stock]))
                    .collect::<Vec<_>>()
            )
        }
        "soft_delete_other" => json!(repo.soft_delete(Uuid::from_u128(3)).await?.is_active),
        "delete_other" => {
            repo.delete(Uuid::from_u128(3)).await?;
            Value::Null
        }
        "delete_batch" => json!(
            repo.delete_batch([Uuid::from_u128(2), Uuid::from_u128(3)])
                .await?
        ),
        "delete_many" => json!(
            repo.delete_many(&Map::new(), WhereOptions::default())
                .await?
        ),
        other => updates(repo, plain, other).await?,
    })
}

#[tokio::test]
async fn every_step_matches_python() {
    let db: DatabaseConnection = seeded().await;
    let fixtures: Value = serde_json::from_str(FIXTURES).expect("fixture is valid JSON");
    let steps = fixtures["steps"].as_array().expect("steps");
    assert_eq!(steps.len(), 27);
    for (index, expected) in steps.iter().enumerate() {
        let name: &str = expected["step"].as_str().expect("step");
        let repo: Scoped = BaseRepository::owned(db.clone())
            .for_tenant(TENANT_A)
            .expect("tenant column");
        let plain: Plain = BaseRepository::owned(db.clone());
        if name == "no_tenant_column" {
            let refused: bool = BaseRepository::<'static, plain::Entity>::owned(db.clone())
                .for_tenant(TENANT_A)
                .is_err();
            assert!(refused, "step {name}");
            assert_eq!(expected["error"], json!("AttributeError"), "step {name}");
            assert_eq!(expected["table"], table(&db).await, "step {name}");
            continue;
        }
        let outcome: Result<Value, AppError> = if index < 10 {
            reads(&repo, name).await
        } else {
            writes(&repo, &plain, name).await
        };
        let mut got: Map<String, Value> = Map::new();
        got.insert("step".into(), json!(name));
        match outcome {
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
        got.insert("table".into(), table(&db).await);
        assert_eq!(Value::Object(got), *expected, "step {name}");
    }
}
