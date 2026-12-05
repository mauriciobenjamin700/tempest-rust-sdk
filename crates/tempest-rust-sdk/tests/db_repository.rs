//! Contract tests: `BaseRepository` answers what the Python repository
//! answers.
//!
//! `tests/fixtures/db.json` holds, for every read of `REPOSITORY_CASES`
//! and every step of the write scenario in `scripts/python_fixtures.py`,
//! the SKUs, counts, cursors or error the Python `BaseRepository` produced
//! on SQLite. The same rows go into SQLite here; results, cursors (byte
//! for byte) and errors must match.
#![cfg(feature = "sqlite")]

mod common;

use common::{fixtures, product, seeded};
use sea_orm::{DatabaseConnection, IntoActiveModel, Set};
use serde_json::{Value, json};
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::db::{
    BaseRepository, CursorPaginateOptions, Filters, GetOptions, ListOptions, PaginateOptions,
    RepositoryOptions, SearchOptions, TokenMatchEnum, WhereOptions,
};
use uuid::Uuid;

type Repository<'c> = BaseRepository<'c, product::Entity>;

fn error_value(error: &AppError) -> Value {
    json!({"error": {
        "status": error.status_code,
        "code": error.code,
        "message": error.message,
        "details": error.details,
    }})
}

fn strings(args: &Value, key: &str) -> Option<Vec<String>> {
    args.get(key).and_then(Value::as_array).map(|items| {
        items
            .iter()
            .map(|item| item.as_str().expect("str").to_owned())
            .collect()
    })
}

fn repository<'c>(connection: &'c DatabaseConnection, args: &Value) -> Repository<'c> {
    BaseRepository::with_options(
        connection,
        RepositoryOptions {
            orderable_columns: strings(args, "orderable_columns"),
            searchable_columns: strings(args, "searchable_columns"),
            max_page_size: args.get("max_page_size").and_then(Value::as_i64),
            ..Default::default()
        },
    )
    .expect("valid options")
}

fn column(args: &Value) -> Option<product::Column> {
    args.get("order_by")
        .and_then(Value::as_str)
        .map(|name| name.parse().expect("column"))
}

fn skus(rows: &[product::Model]) -> Value {
    rows.iter().map(|row| row.sku.clone()).collect()
}

async fn walk_cursor(
    repo: &Repository<'_>,
    filters: &Filters,
    args: &Value,
) -> Result<Value, AppError> {
    let mut pages: Vec<Value> = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let page = repo
            .cursor_paginate(
                filters,
                CursorPaginateOptions {
                    cursor: cursor.clone(),
                    limit: args.get("limit").and_then(Value::as_i64).unwrap_or(20),
                    order_by: args
                        .get("order_by")
                        .and_then(Value::as_str)
                        .unwrap_or("created_at")
                        .to_owned(),
                    ascending: args
                        .get("ascending")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                },
            )
            .await?;
        pages.push(
            json!({"items": skus(&page.items), "next_cursor": page.next_cursor,
                          "has_more": page.has_more, "limit": page.limit}),
        );
        cursor = page.next_cursor;
        if cursor.is_none() {
            return Ok(json!({ "pages": pages }));
        }
    }
}

async fn read(connection: &DatabaseConnection, op: &str, args: &Value) -> Result<Value, AppError> {
    let repo: Repository<'_> = repository(connection, args);
    let empty: Value = json!({});
    let filters: &Filters = args
        .get("filters")
        .unwrap_or(&empty)
        .as_object()
        .expect("filters");
    let ascending: bool = args
        .get("ascending")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    Ok(match op {
        "paginate" => {
            let page = repo
                .paginate(
                    filters,
                    PaginateOptions {
                        order_by: args
                            .get("order_by")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        page: args.get("page").and_then(Value::as_i64).unwrap_or(1),
                        page_size: args.get("page_size").and_then(Value::as_i64).unwrap_or(20),
                        ascending,
                        where_: None,
                    },
                )
                .await?;
            json!({"items": skus(&page.items), "total": page.total, "page": page.page,
                   "page_size": page.page_size, "pages": page.pages})
        }
        "cursor" => walk_cursor(&repo, filters, args).await?,
        "get" => json!({"sku": repo.get(filters, GetOptions::default()).await?.sku}),
        "get_or_none" => {
            json!({"sku": repo.get_or_none(filters, GetOptions::default()).await?.map(|row| row.sku)})
        }
        "get_by_id" => {
            let id: Uuid = args["id"].as_str().expect("id").parse().expect("uuid");
            json!({"sku": repo.get_by_id(id, GetOptions::default()).await?.sku})
        }
        "exists" => json!({"value": repo.exists(filters, WhereOptions::default()).await?}),
        "count" => json!({"value": repo.count(filters, WhereOptions::default()).await?}),
        "first" | "list" => {
            let options = ListOptions {
                order_by: column(args),
                ascending,
                where_: None,
            };
            if op == "first" {
                json!({"sku": repo.first(filters, options).await?.map(|row| row.sku)})
            } else {
                json!({"items": skus(&repo.list(filters, options).await?)})
            }
        }
        "search" => {
            let fields: Vec<String> = strings(args, "fields").expect("fields");
            let fields: Vec<&str> = fields.iter().map(String::as_str).collect();
            let token_match: TokenMatchEnum =
                serde_json::from_value(args.get("token_match").cloned().unwrap_or(json!("all")))
                    .expect("token match");
            let rows = repo
                .search(
                    args["term"].as_str().expect("term"),
                    &fields,
                    SearchOptions {
                        token_match,
                        order_by: Some(product::Column::Sku),
                        ..Default::default()
                    },
                )
                .await?;
            json!({ "items": skus(&rows) })
        }
        other => panic!("no Rust op for {other}"),
    })
}

#[tokio::test]
async fn reads_answer_what_python_answers() {
    let fixture: Value = fixtures();
    let (_manager, connection) = seeded(fixture["rows"].as_array().expect("rows")).await;
    for case in fixture["repository"].as_array().expect("cases") {
        let op: &str = case["op"].as_str().expect("op");
        let actual: Value = read(&connection, op, &case["args"])
            .await
            .unwrap_or_else(|error| error_value(&error));
        assert_eq!(actual, case["result"], "{op} {}", case["args"]);
    }
}

fn row(found: &product::Model) -> Value {
    json!({"sku": found.sku, "name": found.name, "is_active": found.is_active})
}

fn new_product(sku: &str, name: &str) -> product::ActiveModel {
    product::ActiveModel {
        sku: Set(sku.to_owned()),
        name: Set(name.to_owned()),
        ..Default::default()
    }
}

fn id(last: u8) -> Uuid {
    format!("00000000-0000-4000-8000-0000000000{last:02x}")
        .parse()
        .expect("uuid")
}

async fn write(repo: &Repository<'_>, step: &str) -> Result<Value, AppError> {
    let by_sku = |sku: &str| json!({ "sku": sku }).as_object().expect("object").clone();
    Ok(match step {
        "add_new" => {
            let mut model = new_product("D1", "Régua");
            model.price = Set(Some(12));
            row(&repo.add(model).await?)
        }
        "add_duplicate" => row(&repo.add(new_product("A1", "Outro")).await?),
        "add_all_duplicate" | "add_all" => {
            let second: &str = if step == "add_all" { "E2" } else { "A2" };
            let rows = repo
                .add_all(vec![new_product("E1", "Um"), new_product(second, "Dois")])
                .await?;
            rows.iter().map(row).collect()
        }
        "update_name" | "update_conflict" => {
            let found = repo.get(&by_sku("C1"), GetOptions::default()).await?;
            let mut changed: product::ActiveModel = found.into_active_model();
            if step == "update_name" {
                changed.name = Set("Café especial".to_owned());
            } else {
                changed.sku = Set("A1".to_owned());
            }
            row(&repo.update(changed).await?)
        }
        "soft_delete" => row(&repo.soft_delete(id(1)).await?),
        "restore" => row(&repo.restore(id(1)).await?),
        "soft_delete_missing" => row(&repo.soft_delete(id(0xff)).await?),
        "delete" | "delete_missing" => {
            repo.delete(id(4)).await?;
            Value::Null
        }
        "delete_many" => json!(
            repo.delete_many(
                &json!({"category": "eletronicos"})
                    .as_object()
                    .expect("object")
                    .clone(),
                WhereOptions::default()
            )
            .await?
        ),
        "delete_many_unknown" => json!(
            repo.delete_many(
                &json!({"usr_id": 1}).as_object().expect("object").clone(),
                WhereOptions::default()
            )
            .await?
        ),
        "remaining" => {
            let mut found: Vec<String> = repo
                .list(&Filters::new(), ListOptions::default())
                .await?
                .into_iter()
                .map(|row| row.sku)
                .collect();
            found.sort();
            json!(found)
        }
        other => panic!("no Rust step for {other}"),
    })
}

#[tokio::test]
async fn writes_answer_what_python_answers() {
    let fixture: Value = fixtures();
    let (_manager, connection) = seeded(fixture["rows"].as_array().expect("rows")).await;
    let repo: Repository<'_> = BaseRepository::new(&connection);
    for case in fixture["writes"].as_array().expect("steps") {
        let step: &str = case["step"].as_str().expect("step");
        let actual: Value = match write(&repo, step).await {
            Ok(result) => json!({ "step": step, "result": result }),
            Err(error) => {
                let mut value: Value = error_value(&error);
                value["step"] = json!(step);
                value
            }
        };
        assert_eq!(&actual, case, "step {step}");
    }
}

#[tokio::test]
async fn soft_delete_moves_updated_at_and_keeps_created_at() {
    let fixture: Value = fixtures();
    let (_manager, connection) = seeded(fixture["rows"].as_array().expect("rows")).await;
    let repo: Repository<'_> = BaseRepository::new(&connection);
    let before = repo
        .get_by_id(id(1), GetOptions::default())
        .await
        .expect("found");
    let after = repo.soft_delete(id(1)).await.expect("soft deleted");
    assert!(!after.is_active);
    assert_eq!(after.created_at, before.created_at);
    assert!(after.updated_at > before.updated_at);
}

#[tokio::test]
async fn a_transaction_commits_or_rolls_back_as_a_unit() {
    let fixture: Value = fixtures();
    let (_manager, connection) = seeded(fixture["rows"].as_array().expect("rows")).await;
    let outer: Repository<'_> = BaseRepository::new(&connection);

    let transaction = outer.transaction().await.expect("begins");
    {
        let inner = BaseRepository::<product::Entity, _>::new(&transaction);
        inner.add(new_product("T1", "Dentro")).await.expect("adds");
        let savepoint = inner.savepoint().await.expect("savepoint");
        BaseRepository::<product::Entity, _>::new(&savepoint)
            .add(new_product("T2", "Desfeito"))
            .await
            .expect("adds");
        savepoint
            .rollback()
            .await
            .expect("rolls back the savepoint");
    }
    transaction.commit().await.expect("commits");
    let skus = |sku: &str| json!({ "sku": sku }).as_object().expect("object").clone();
    assert!(
        outer
            .exists(&skus("T1"), WhereOptions::default())
            .await
            .expect("exists")
    );
    assert!(
        !outer
            .exists(&skus("T2"), WhereOptions::default())
            .await
            .expect("exists")
    );

    let dropped = outer.transaction().await.expect("begins");
    BaseRepository::<product::Entity, _>::new(&dropped)
        .add(new_product("T3", "Nunca"))
        .await
        .expect("adds");
    dropped.rollback().await.expect("rolls back");
    assert!(
        !outer
            .exists(&skus("T3"), WhereOptions::default())
            .await
            .expect("exists")
    );
}

#[test]
fn options_naming_a_missing_column_are_refused() {
    let connection = sea_orm::DatabaseConnection::default();
    let error = BaseRepository::<product::Entity>::with_options(
        &connection,
        RepositoryOptions {
            orderable_columns: Some(vec!["nmae".to_owned()]),
            ..Default::default()
        },
    )
    .expect_err("typo refused");
    assert_eq!(
        error.to_string(),
        r#"orderable_columns names columns 'ProductModel' does not map: ["nmae"]"#
    );
    assert!(
        BaseRepository::<product::Entity>::with_options(
            &connection,
            RepositoryOptions {
                max_page_size: Some(0),
                ..Default::default()
            },
        )
        .is_err()
    );
}

#[tokio::test]
async fn a_broken_cursor_is_a_422() {
    let fixture: Value = fixtures();
    let (_manager, connection) = seeded(fixture["rows"].as_array().expect("rows")).await;
    let repo: Repository<'_> = BaseRepository::new(&connection);
    for cursor in ["!!!", "eyJ2YWx1ZSI6Im5vdC1hLWRhdGUiLCJpZCI6IngifQ"] {
        let error = repo
            .cursor_paginate(
                &Filters::new(),
                CursorPaginateOptions {
                    cursor: Some(cursor.to_owned()),
                    ..Default::default()
                },
            )
            .await
            .expect_err("refused");
        assert_eq!(
            (error.status_code, error.code.as_str()),
            (422, "VALIDATION_ERROR"),
            "D11: {cursor}"
        );
        assert_eq!(error.message, "Invalid cursor");
    }
}
