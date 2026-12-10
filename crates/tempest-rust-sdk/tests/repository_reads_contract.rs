//! Contract tests: `resolve`, `exists_excluding`, `changes_since` and
//! `full_text_search` answer what the Python repository answers.
//!
//! `tests/fixtures/repository_reads.json` is recorded by
//! `scripts/python_repository_reads_fixtures.py` over SQLite, where the
//! full-text search falls back to the `LIKE` search, plus the full-text SQL
//! SQLAlchemy compiles for PostgreSQL. Here the same steps run through
//! `SeaORM`, and the PostgreSQL SQL is compared after dropping identifier
//! quotes and case.
#![cfg(feature = "sqlite")]

use chrono::{DateTime, TimeDelta, Utc};
use sea_orm::sea_query::{PostgresQueryBuilder, Query};
use sea_orm::{ActiveModelTrait, ConnectionTrait, DatabaseConnection, DbBackend, Schema, Set};
use serde_json::{Map, Value, json};
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::db::{
    AsyncDatabaseManager, BaseRepository, ChangesSinceOptions, DEFAULT_SYNC_WATERMARK_LAG,
    DatabaseOptions, FullTextOptions, FullTextSearchOptions, GetOptions, ModelRef,
    TextSearchLanguageEnum, TextSearchWeightEnum, TokenMatchEnum, full_text_condition,
    full_text_rank,
};
use tempest_rust_sdk::schemas::SyncPaginationSchema;
use uuid::Uuid;

const FIXTURES: &str = include_str!("fixtures/repository_reads.json");

mod doc {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "RdDoc", soft_delete)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "rd_docs")]
    pub struct Model {
        #[sea_orm(unique, column_type = "String(StringLen::N(20))")]
        pub sku: String,
        #[sea_orm(column_type = "String(StringLen::N(80))")]
        pub title: String,
        #[sea_orm(column_type = "String(StringLen::N(200))", nullable)]
        pub body: Option<String>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

type Repo = BaseRepository<'static, doc::Entity>;

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

fn id(index: u128) -> Uuid {
    Uuid::from_u128(index + 1)
}

fn base() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-01-01T12:00:00+00:00")
        .expect("instant")
        .with_timezone(&Utc)
}

async fn seeded() -> DatabaseConnection {
    let manager =
        AsyncDatabaseManager::new("sqlite+aiosqlite:///:memory:", DatabaseOptions::default());
    manager.connect().await.expect("connects");
    let connection: DatabaseConnection = manager.connection().expect("connected");
    connection
        .execute(&Schema::new(DbBackend::Sqlite).create_table_from_entity(doc::Entity))
        .await
        .expect("table");
    let fixtures: Value = fixtures();
    for (index, row) in fixtures["rows"]
        .as_array()
        .expect("rows")
        .iter()
        .enumerate()
    {
        let stamp: DateTime<Utc> =
            base() + TimeDelta::minutes(i64::try_from(index).expect("index"));
        let index: u128 = u128::try_from(index).expect("index");
        assert_eq!(row["id"], json!(id(index).to_string()));
        doc::ActiveModel {
            id: Set(id(index)),
            is_active: Set(true),
            created_at: Set(stamp),
            updated_at: Set(stamp),
            deleted_at: Set(row["deleted"].as_bool().expect("deleted").then_some(stamp)),
            sku: Set(row["sku"].as_str().expect("sku").to_owned()),
            title: Set(row["title"].as_str().expect("title").to_owned()),
            body: Set(row["body"].as_str().map(ToOwned::to_owned)),
        }
        .insert(&connection)
        .await
        .expect("row");
    }
    connection
}

fn skus(rows: &[doc::Model]) -> Value {
    json!(rows.iter().map(|row| row.sku.clone()).collect::<Vec<_>>())
}

fn sync(page: &SyncPaginationSchema<doc::Model>) -> Value {
    json!({
        "items": skus(&page.items),
        "next_cursor": page.next_cursor,
        "has_more": page.has_more,
        "limit": page.limit,
    })
}

fn filters(value: &Value) -> Map<String, Value> {
    value.as_object().expect("filters").clone()
}

async fn changes(
    repo: &Repo,
    since: Option<DateTime<Utc>>,
    options: ChangesSinceOptions,
) -> Result<Value, AppError> {
    let page = repo.changes_since(since, options).await?;
    let now: DateTime<Utc> = Utc::now();
    assert!(page.server_time <= now - DEFAULT_SYNC_WATERMARK_LAG + TimeDelta::seconds(1));
    assert!(page.server_time >= now - DEFAULT_SYNC_WATERMARK_LAG - TimeDelta::seconds(5));
    Ok(sync(&page))
}

async fn sync_step(
    repo: &Repo,
    step: &str,
    cursor: &mut Option<String>,
) -> Result<Value, AppError> {
    let since_b: Option<DateTime<Utc>> = Some(base() + TimeDelta::minutes(1));
    Ok(match step {
        "changes_all_page_1" => {
            let page = repo
                .changes_since(
                    None,
                    ChangesSinceOptions {
                        limit: 3,
                        ..Default::default()
                    },
                )
                .await?;
            cursor.clone_from(&page.next_cursor);
            sync(&page)
        }
        "changes_all_page_2" => {
            let options = ChangesSinceOptions {
                limit: 3,
                cursor: cursor.clone(),
                ..Default::default()
            };
            changes(repo, None, options).await?
        }
        "changes_since_b" => changes(repo, since_b, ChangesSinceOptions::default()).await?,
        "changes_since_b_no_deleted" => {
            let options = ChangesSinceOptions {
                include_deleted: false,
                ..Default::default()
            };
            changes(repo, since_b, options).await?
        }
        "changes_filtered" => {
            let options = ChangesSinceOptions {
                filters: filters(&json!({"title__icontains": "café"})),
                ..Default::default()
            };
            changes(repo, None, options).await?
        }
        "changes_negative_lag" => {
            let options = ChangesSinceOptions {
                watermark_lag: TimeDelta::seconds(-1),
                ..Default::default()
            };
            changes(repo, None, options).await?
        }
        "changes_bad_order" => {
            let options = ChangesSinceOptions {
                order_by: "nope".to_owned(),
                ..Default::default()
            };
            changes(repo, None, options).await?
        }
        other => panic!("unknown step {other}"),
    })
}

async fn search_step(repo: &Repo, step: &str) -> Result<Value, AppError> {
    let both: [&str; 2] = ["title", "body"];
    let options = FullTextSearchOptions::<doc::Entity>::default;
    Ok(match step {
        "fts_cafe" => skus(&repo.full_text_search("café", &both, options()).await?),
        "fts_two_words" => skus(
            &repo
                .full_text_search("bebida limão", &both, options())
                .await?,
        ),
        "fts_any" => {
            let mut rows = repo
                .full_text_search(
                    "pão chá",
                    &["title"],
                    FullTextSearchOptions {
                        token_match: TokenMatchEnum::Any,
                        ..options()
                    },
                )
                .await?;
            rows.sort_by(|left, right| left.sku.cmp(&right.sku));
            skus(&rows)
        }
        "fts_blank" => {
            let mut rows = repo.full_text_search("   ", &["title"], options()).await?;
            rows.sort_by(|left, right| left.sku.cmp(&right.sku));
            skus(&rows)
        }
        "fts_order_limit" => skus(
            &repo
                .full_text_search(
                    "bebida",
                    &["body"],
                    FullTextSearchOptions {
                        order_by: Some(doc::Column::Sku),
                        ascending: false,
                        limit: Some(1),
                        ..options()
                    },
                )
                .await?,
        ),
        "fts_filters" => skus(
            &repo
                .full_text_search(
                    "café",
                    &both,
                    FullTextSearchOptions {
                        filters: filters(&json!({"sku": "d"})),
                        ..options()
                    },
                )
                .await?,
        ),
        "fts_no_fields" => skus(&repo.full_text_search("café", &[], options()).await?),
        "fts_secret_field" => skus(
            &repo
                .full_text_search("café", &["hashed_password"], options())
                .await?,
        ),
        other => panic!("unknown step {other}"),
    })
}

async fn step(repo: &Repo, step: &str, cursor: &mut Option<String>) -> Result<Value, AppError> {
    Ok(match step {
        "resolve_id" => json!(
            repo.resolve(ModelRef::Id(id(1).into()), GetOptions::default())
                .await?
                .sku
        ),
        "resolve_missing" => {
            let missing = ModelRef::Id(Uuid::from_u128(999).into());
            json!(repo.resolve(missing, GetOptions::default()).await?.sku)
        }
        "resolve_model" => {
            let loaded: doc::Model = repo.get_by_id(id(3), GetOptions::default()).await?;
            json!(
                repo.resolve(ModelRef::Model(loaded), GetOptions::default())
                    .await?
                    .sku
            )
        }
        "exists_excluding_self" => json!(
            repo.exists_excluding(
                &filters(&json!({"sku": "a"})),
                Some(json!(id(0).to_string()))
            )
            .await?
        ),
        "exists_excluding_other" => json!(
            repo.exists_excluding(
                &filters(&json!({"sku": "a"})),
                Some(json!(id(1).to_string()))
            )
            .await?
        ),
        "exists_excluding_none" => {
            json!(
                repo.exists_excluding(&filters(&json!({"sku": "a"})), None)
                    .await?
            )
        }
        name if name.starts_with("changes_") => sync_step(repo, name, cursor).await?,
        name => search_step(repo, name).await?,
    })
}

#[tokio::test]
async fn every_read_matches_python() {
    let repo: Repo = BaseRepository::owned(seeded().await);
    let fixtures: Value = fixtures();
    let steps = fixtures["steps"].as_array().expect("steps");
    assert_eq!(steps.len(), 21);
    let mut cursor: Option<String> = None;
    for expected in steps {
        let name: &str = expected["step"].as_str().expect("step");
        let mut got: Map<String, Value> = Map::new();
        got.insert("step".into(), json!(name));
        match step(&repo, name, &mut cursor).await {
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
        assert_eq!(Value::Object(got), *expected, "step {name}");
    }
}

fn normalized(sql: &str) -> String {
    sql.replace('"', "").to_lowercase()
}

fn language(value: &str) -> TextSearchLanguageEnum {
    serde_json::from_value(json!(value)).expect("language")
}

#[test]
fn postgres_full_text_sql_matches_sqlalchemy() {
    let fixtures: Value = fixtures();
    let cases = fixtures["postgres"].as_object().expect("postgres");
    assert_eq!(cases.len(), 3);
    for (name, case) in cases {
        let term: &str = case["term"].as_str().expect("term");
        let fields: Vec<&str> = case["fields"]
            .as_array()
            .expect("fields")
            .iter()
            .map(|field| field.as_str().expect("field"))
            .collect();
        let weights: Vec<(String, TextSearchWeightEnum)> = case["weights"]
            .as_object()
            .expect("weights")
            .iter()
            .map(|(column, weight)| {
                let weight: TextSearchWeightEnum =
                    serde_json::from_value(weight.clone()).expect("weight");
                (column.clone(), weight)
            })
            .collect();
        let options = FullTextOptions {
            language: language(case["language"].as_str().expect("language")),
            weights,
        };
        let condition = full_text_condition::<doc::Entity>(
            term,
            &fields,
            &options,
            DbBackend::Postgres,
            TokenMatchEnum::All,
            None,
        )
        .expect("condition")
        .expect("not blank");
        let rank =
            full_text_rank::<doc::Entity>(term, &fields, &options, DbBackend::Postgres, None)
                .expect("rank")
                .expect("not blank");
        let where_sql: String = Query::select()
            .cond_where(condition)
            .to_string(PostgresQueryBuilder);
        let rank_sql: String = Query::select().expr(rank).to_string(PostgresQueryBuilder);
        let expected_condition: String = normalized(case["condition"].as_str().expect("sql"));
        let expected_rank: String = normalized(case["rank"].as_str().expect("sql"));
        assert_eq!(
            normalized(&where_sql),
            format!("select  where {expected_condition}"),
            "condition {name}"
        );
        assert_eq!(
            normalized(&rank_sql),
            format!("select {expected_rank}"),
            "rank {name}"
        );
    }
}

#[tokio::test]
async fn sqlite_does_not_support_full_text() {
    let repo: Repo = BaseRepository::owned(seeded().await);
    assert!(!repo.supports_full_text());
}
