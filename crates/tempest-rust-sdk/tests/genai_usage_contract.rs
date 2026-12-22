//! Contract tests: the usage store and the metrics of `genai` match Python
//! v1.0.0.
//!
//! `tests/fixtures/genai_usage.json` is recorded by
//! `scripts/python_genai_usage_fixtures.py`. What Python cannot show (a
//! `PostgreSQL` in another time zone, a dropped call, the calls the
//! hosted generator records) has Rust tests of its own.
#![cfg(all(
    feature = "sqlite",
    feature = "postgres",
    feature = "prometheus",
    feature = "genai-hosted",
    feature = "genai-ollama"
))]

#[path = "http/scripted_server.rs"]
#[allow(dead_code)]
mod scripted_server;

use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ColumnType, ConnectionTrait, Database, DatabaseConnection,
    DbBackend, EntityTrait, Iterable, Schema, Set,
};
use serde_json::{Map, Value, json};
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::Schema as InputSchema;
use tempest_rust_sdk::api::{CollectorRegistry, make_prometheus_registry};
use tempest_rust_sdk::db::{AsyncDatabaseManager, DatabaseOptions};
use tempest_rust_sdk::genai::ollama::{
    OllamaEmbedder, OllamaEmbedderOptions, OllamaGenerator, OllamaGeneratorOptions,
};
use tempest_rust_sdk::genai::{
    AiUsageError, AiUsageStore, AiUsageStoreOptions, ChatBackend, ChatMessage,
    CompleteStructuredOptions, GenAiCallStatus, GenAiError, GenAiMetrics, GenAiMetricsOptions,
    GenAiRecordOptions, GenerationOptions, InMemoryGenerationCache, OpenAiCompatGenerator,
    OpenAiCompatGeneratorOptions, PerDayOptions, RecordDuration, RecordUsage,
    StructuredCompletionBackend, StructuredTextBackend, SupportsEmbed, SupportsGenerate,
    TokenUsage, ToolCallingBackend, TopSubjectsOptions, UsageSince, UsageWindow,
};
use tempest_rust_sdk::retry::RetryPolicy;
use uuid::Uuid;

use scripted_server::{Act, Server};

mod usage {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ContractUsageModel", ai_usage)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "contract_ai_usage")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

type Store = AiUsageStore<usage::Entity>;

fn fixtures() -> Value {
    serde_json::from_str(include_str!("fixtures/genai_usage.json")).expect("fixture")
}

fn list(value: &Value) -> &Vec<Value> {
    value.as_array().expect("array")
}

fn optional(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

fn id(value: &Value) -> Option<Uuid> {
    value.as_str().map(|text| text.parse().expect("uuid"))
}

fn small(value: &Value) -> Option<i32> {
    value
        .as_i64()
        .map(|count| i32::try_from(count).expect("i32"))
}

async fn create_table(db: &DatabaseConnection, backend: DbBackend) {
    let schema: Schema = Schema::new(backend);
    db.execute(&schema.create_table_from_entity(usage::Entity))
        .await
        .expect("table");
}

async fn sqlite() -> DatabaseConnection {
    let dir = std::env::temp_dir().join(format!("tempest-usage-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let url: String = format!("sqlite+aiosqlite:///{}", dir.join("usage.db").display());
    let manager: AsyncDatabaseManager = AsyncDatabaseManager::new(&url, DatabaseOptions::default());
    manager.connect().await.expect("connects");
    let db: DatabaseConnection = manager.connection().expect("connection");
    create_table(&db, DbBackend::Sqlite).await;
    db
}

fn prices(value: &Value) -> AiUsageStoreOptions {
    AiUsageStoreOptions {
        price_input_per_1k: value["price_input_per_1k"].as_f64().unwrap_or(0.0),
        price_output_per_1k: value["price_output_per_1k"].as_f64().unwrap_or(0.0),
        price_cache_hit_per_1k: value["price_cache_hit_per_1k"].as_f64(),
    }
}

fn store(db: &DatabaseConnection, options: AiUsageStoreOptions) -> Store {
    Store::new(db.clone(), options).expect("store")
}

#[test]
fn the_table_has_the_python_columns() {
    let data: Value = fixtures();
    let base: [&str; 4] = ["id", "is_active", "created_at", "updated_at"];
    let indexed: Vec<String> = Schema::new(DbBackend::Sqlite)
        .create_index_from_entity(usage::Entity)
        .iter()
        .map(|index| index.to_string(sea_orm::sea_query::SqliteQueryBuilder))
        .collect();
    let columns: Vec<Value> = usage::Column::iter()
        .filter(|column| !base.contains(&sea_orm::IdenStatic::as_str(column)))
        .map(|column| {
            let name: &str = sea_orm::IdenStatic::as_str(&column);
            let def = column.def();
            let kind: String = match def.get_column_type() {
                ColumnType::String(sea_orm::sea_query::StringLen::N(size)) => {
                    format!("VARCHAR({size})")
                }
                ColumnType::Uuid => "CHAR(32)".to_owned(),
                ColumnType::Integer => "INTEGER".to_owned(),
                ColumnType::Double => "FLOAT".to_owned(),
                other => panic!("unexpected {other:?}"),
            };
            json!({
                "name": name,
                "type": kind,
                "nullable": def.is_null(),
                "index": indexed.iter().any(|sql| sql.contains(&format!("(\"{name}\")"))),
            })
        })
        .collect();
    assert_eq!(Value::from(columns), data["columns"]);
}

#[tokio::test]
async fn costs_are_python_floats() {
    let data: Value = fixtures();
    let db: DatabaseConnection = sqlite().await;
    for case in list(&data["refused"]) {
        let refused: AiUsageError =
            Store::new(db.clone(), prices(&case["prices"])).expect_err("negative");
        assert_eq!(Value::from(refused.to_string()), case["error"]);
    }
    for (input, output, cached) in [
        (f64::NAN, 0.0, None),
        (0.0, f64::NAN, None),
        (0.0, 0.0, Some(f64::NAN)),
    ] {
        let refused: AiUsageError = Store::new(
            db.clone(),
            AiUsageStoreOptions {
                price_input_per_1k: input,
                price_output_per_1k: output,
                price_cache_hit_per_1k: cached,
            },
        )
        .expect_err("not a number");
        assert_eq!(refused.to_string(), "prices must be numbers");
    }
    for case in list(&data["estimates"]) {
        let store: Store = store(&db, prices(&case["prices"]));
        let costs: Vec<Option<f64>> = list(&data["counts"])
            .iter()
            .map(|counts| {
                let count = |index: usize| counts[index].as_i64().expect("count");
                store.estimate_cost(count(0), count(1), count(2))
            })
            .collect();
        assert_eq!(json!(costs), case["costs"], "{}", case["prices"]);
    }
}

fn stored(row: Option<usage::Model>) -> Value {
    row.map_or(Value::Null, |row| {
        json!({
            "subject_id": row.subject_id,
            "service": row.service,
            "model": row.model,
            "input_tokens": row.input_tokens,
            "output_tokens": row.output_tokens,
            "total_tokens": row.total_tokens,
            "duration_seconds": row.duration_seconds,
            "cache_hit_tokens": row.cache_hit_tokens,
        })
    })
}

fn token_usage(value: &Value) -> Option<TokenUsage> {
    let counts: &Vec<Value> = value.as_array()?;
    let count = |index: usize| counts[index].as_u64().expect("count");
    Some(TokenUsage {
        input_tokens: count(0),
        output_tokens: count(1),
        total_tokens: count(2),
        cache_hit_tokens: count(3),
        cache_write_tokens: 0,
    })
}

#[tokio::test]
async fn a_call_is_stored_as_python_stores_it() {
    let data: Value = fixtures();
    let db: DatabaseConnection = sqlite().await;
    let store: Store = store(&db, AiUsageStoreOptions::default());
    for case in list(&data["recorded"]) {
        let call: &Value = &case["call"];
        let subject_id: Option<Uuid> = id(&call["subject_id"]);
        let model: Option<String> = optional(&call["model"]);
        let row: Option<usage::Model> = if let Some(seconds) = call["seconds"].as_f64() {
            let row = store.record_duration(RecordDuration {
                subject_id,
                seconds,
                model,
            });
            Some(row.await.expect("stored"))
        } else {
            store
                .record(RecordUsage {
                    subject_id,
                    service: optional(&call["service"]).expect("service"),
                    usage: token_usage(&call["usage"]),
                    model,
                })
                .await
                .expect("stored")
        };
        assert_eq!(stored(row), case["row"], "{call}");
    }
    let rows: Vec<usage::Model> = usage::Entity::find().all(&db).await.expect("rows");
    let kept: usize = list(&data["recorded"])
        .iter()
        .filter(|case| !case["row"].is_null())
        .count();
    assert_eq!(rows.len(), kept);
}

#[tokio::test]
async fn a_count_the_column_cannot_hold_is_refused() {
    let db: DatabaseConnection = sqlite().await;
    let refused: AiUsageError = store(&db, AiUsageStoreOptions::default())
        .record(RecordUsage {
            subject_id: None,
            service: "summary".to_owned(),
            usage: Some(TokenUsage {
                total_tokens: 3_000_000_000,
                ..TokenUsage::default()
            }),
            model: None,
        })
        .await
        .expect_err("too many");
    assert_eq!(
        refused.to_string(),
        "3000000000 tokens do not fit in the usage table"
    );
    let rows: Vec<usage::Model> = usage::Entity::find().all(&db).await.expect("rows");
    assert_eq!(rows, []);
}

async fn insert_rows(db: &DatabaseConnection, rows: &Value) {
    for row in list(rows) {
        let created_at: DateTime<Utc> = row[0].as_str().expect("instant").parse().expect("UTC");
        usage::ActiveModel {
            created_at: Set(created_at),
            subject_id: Set(id(&row[1])),
            service: Set(optional(&row[2])),
            model: Set(optional(&row[3])),
            input_tokens: Set(small(&row[4]).expect("input")),
            output_tokens: Set(small(&row[5]).expect("output")),
            total_tokens: Set(small(&row[6]).expect("total")),
            duration_seconds: Set(row[7].as_f64()),
            cache_hit_tokens: Set(small(&row[8])),
            ..Default::default()
        }
        .insert(db)
        .await
        .expect("row");
    }
}

fn since(value: &Value) -> Option<UsageSince> {
    match value {
        Value::Null => None,
        Value::Number(seconds) => {
            Some(TimeDelta::seconds(seconds.as_i64().expect("seconds")).into())
        }
        instant => {
            let instant: DateTime<Utc> =
                instant.as_str().expect("instant").parse().expect("instant");
            Some(instant.into())
        }
    }
}

/// Every aggregate answers what Python's does on `SQLite`.
async fn aggregates_match(db: &DatabaseConnection) {
    let data: Value = fixtures();
    insert_rows(db, &data["rows"]).await;
    let store: Store = store(db, prices(&data["estimates"][2]["prices"]));
    for query in list(&data["queries"]) {
        let start: Option<UsageSince> = since(&query["since"]);
        let mut window: UsageWindow =
            id(&query["subject_id"]).map_or(UsageWindow::everyone(), UsageWindow::subject);
        if let Some(start) = start {
            window = window.since(start);
        }
        let mut found: Value = json!({
            "since": query["since"],
            "subject_id": query["subject_id"],
            "totals": store.totals(window).await.expect("totals"),
            "by_service": store.by_service(window).await.expect("services"),
            "per_day": store.per_day(window, PerDayOptions::default()).await.expect("days"),
            "per_day_whole": store
                .per_day(window, PerDayOptions { by_service: false })
                .await
                .expect("days"),
        });
        if query["subject_id"].is_null() {
            let mut heaviest: Map<String, Value> = Map::new();
            for limit in [1, 20] {
                let top = store.top_subjects(TopSubjectsOptions {
                    since: start,
                    limit: NonZeroU64::new(limit).expect("limit"),
                });
                heaviest.insert(limit.to_string(), json!(top.await.expect("subjects")));
            }
            found["top_subjects"] = heaviest.into();
        }
        assert_eq!(&found, query, "{} {}", query["since"], query["subject_id"]);
    }
}

#[tokio::test]
async fn aggregates_match_python() {
    aggregates_match(&sqlite().await).await;
}

/// The days are UTC on a server that is not, where Python's follow the
/// server, and the sums of `INTEGER` columns, `bigint` there, read back.
#[tokio::test]
async fn aggregates_match_on_a_postgres_in_another_time_zone() {
    let url: String = std::env::var("TEMPEST_TEST_POSTGRES_URL")
        .expect("TEMPEST_TEST_POSTGRES_URL: run through make test (scripts/with_postgres.sh)");
    let database: String = format!("trs_ai_usage_{}", std::process::id());
    let admin: DatabaseConnection = Database::connect(&url).await.expect("admin connects");
    for statement in [
        format!("DROP DATABASE IF EXISTS {database}"),
        format!("CREATE DATABASE {database}"),
        format!("ALTER DATABASE {database} SET timezone TO 'America/Sao_Paulo'"),
    ] {
        admin.execute_unprepared(&statement).await.expect("setup");
    }
    let base: &str = url.rsplit_once('/').expect("database in URL").0;
    let db: DatabaseConnection = Database::connect(format!("{base}/{database}"))
        .await
        .expect("connects");
    let zone = db
        .query_one_raw(sea_orm::Statement::from_string(
            DbBackend::Postgres,
            "SELECT current_setting('timezone') AS zone",
        ))
        .await
        .expect("query")
        .expect("row");
    let zone: String = zone.try_get("", "zone").expect("zone");
    assert_eq!(zone, "UTC");
    create_table(&db, DbBackend::Postgres).await;
    aggregates_match(&db).await;
    db.close().await.expect("closes");
    admin
        .execute_unprepared(&format!("DROP DATABASE {database} WITH (FORCE)"))
        .await
        .expect("drop");
}

#[tokio::test]
async fn a_window_before_the_calendar_is_refused() {
    let store: Store = store(&sqlite().await, AiUsageStoreOptions::default());
    let refused: AiUsageError = store
        .totals(UsageWindow::everyone().since(TimeDelta::MAX))
        .await
        .expect_err("no such day");
    assert_eq!(refused.to_string(), "date value out of range");
    let answered: AppError = refused.into();
    assert_eq!(answered.status().as_u16(), 500);
}

fn scripted_registry() -> CollectorRegistry {
    let calls: AtomicU32 = AtomicU32::new(0);
    CollectorRegistry::with_clock(Arc::new(move || {
        1_765_065_600.0 + 0.25 * f64::from(calls.fetch_add(1, Ordering::SeqCst))
    }))
}

#[test]
fn metrics_expose_as_python() {
    let data: Value = fixtures();
    let expositions: &Map<String, Value> =
        data["metrics"]["expositions"].as_object().expect("object");
    assert_eq!(expositions.len(), 2);
    for (namespace, exposition) in expositions {
        let registry: CollectorRegistry = scripted_registry();
        let metrics: GenAiMetrics = GenAiMetrics::new(
            &registry,
            GenAiMetricsOptions {
                namespace: namespace.clone(),
            },
        )
        .expect("registers");
        assert_eq!(metrics.namespace(), namespace);
        for call in list(&data["metrics"]["calls"]) {
            metrics.record(
                call[0].as_str().expect("model"),
                call[1].as_str().expect("op"),
                call[2].as_f64().expect("seconds"),
                GenAiRecordOptions {
                    tokens_in: call[3].as_u64(),
                    tokens_out: call[4].as_u64(),
                    status: if call[5] == "ok" {
                        GenAiCallStatus::Ok
                    } else {
                        GenAiCallStatus::Error
                    },
                },
            );
        }
        metrics.record_tokens("m-2", Some(8), Some(9));
        assert_eq!(Value::from(registry.generate_latest()), *exposition);
        assert!(GenAiMetrics::new(&registry, metrics_options(namespace)).is_err());
    }
}

fn metrics_options(namespace: &str) -> GenAiMetricsOptions {
    GenAiMetricsOptions {
        namespace: namespace.to_owned(),
    }
}

/// The samples that count requests or tokens.
fn counted(registry: &CollectorRegistry) -> Vec<String> {
    registry
        .generate_latest()
        .lines()
        .filter(|line| !line.starts_with('#') && line.contains("_total{"))
        .map(str::to_owned)
        .collect()
}

#[tokio::test]
async fn a_failed_call_and_a_dropped_one_are_errors() {
    let registry: CollectorRegistry = make_prometheus_registry();
    let metrics: GenAiMetrics =
        GenAiMetrics::new(&registry, GenAiMetricsOptions::default()).expect("registers");
    let failed: Result<(), &str> = metrics
        .track("m", "chat")
        .run(async { Err("model down") })
        .await;
    assert_eq!(failed, Err("model down"));
    let embedding = metrics.track("m", "embed");
    let hung = embedding.run(std::future::pending::<Result<(), &str>>());
    assert!(
        tokio::time::timeout(Duration::from_millis(5), hung)
            .await
            .is_err()
    );
    assert_eq!(
        counted(&registry),
        [
            "genai_requests_total{model=\"m\",op=\"chat\",status=\"error\"} 1.0",
            "genai_requests_total{model=\"m\",op=\"embed\",status=\"error\"} 1.0",
        ]
    );
}

#[derive(Debug, PartialEq, InputSchema)]
struct Reply {
    total: i64,
}

fn answer(status: u16, content: &str) -> Act {
    Act::Reply {
        reply: json!({
            "status": status,
            "headers": {"content-type": "application/json"},
            "body": json!({
                "choices": [{"message": {"role": "assistant", "content": content}}],
                "usage": {"prompt_tokens": 10, "completion_tokens": 2, "total_tokens": 12},
            })
            .to_string(),
        }),
        split: 4096,
    }
}

/// Python takes `metrics=` here and never writes to it. The port does, with
/// the operations of its Ollama generator.
#[tokio::test]
async fn the_hosted_generator_records_what_python_forgets() {
    assert_eq!(fixtures()["hosted_generator_records"], false);
    let server: Server = Server::start(vec![
        answer(200, "oi"),
        answer(200, "oi"),
        answer(200, "oi"),
        answer(200, "{\"total\": 3}"),
        answer(200, "{\"total\": 3}"),
        answer(400, "no"),
    ])
    .await;
    let registry: CollectorRegistry = make_prometheus_registry();
    let metrics: GenAiMetrics =
        GenAiMetrics::new(&registry, GenAiMetricsOptions::default()).expect("registers");
    let generator: OpenAiCompatGenerator =
        OpenAiCompatGenerator::new(OpenAiCompatGeneratorOptions {
            base_url: server.url.clone(),
            metrics: Some(metrics),
            retry_policy: Some(RetryPolicy {
                max_attempts: std::num::NonZeroU32::MIN,
                ..RetryPolicy::default()
            }),
            ..OpenAiCompatGeneratorOptions::new("m-1", "test-key")
        })
        .expect("generator");
    let options = GenerationOptions::default;
    let messages: [ChatMessage; 1] = [ChatMessage::user("segredo do cliente")];
    generator
        .generate("segredo do cliente", options())
        .await
        .expect("text");
    generator.chat(&messages, options()).await.expect("text");
    generator
        .chat_with_tools(&messages, &[], options())
        .await
        .expect("turn");
    let reply: Reply = generator
        .chat_structured(&messages, options())
        .await
        .expect("struct");
    assert_eq!(reply, Reply { total: 3 });
    generator
        .complete_structured::<Reply>(&messages, CompleteStructuredOptions::default())
        .await
        .expect("completion");
    let failed: GenAiError = generator
        .chat(&messages, options())
        .await
        .expect_err("refused by the server");
    assert!(matches!(failed, GenAiError::Hosted(_)), "{failed:?}");
    let refused: GenAiError = generator
        .chat(
            &messages,
            GenerationOptions {
                config: None,
                overrides: Map::from_iter([("model".to_owned(), json!("other"))]),
            },
        )
        .await
        .expect_err("refused before it is sent");
    assert!(matches!(refused, GenAiError::Invalid(_)), "{refused:?}");
    assert_eq!(
        counted(&registry),
        [
            "genai_requests_total{model=\"m-1\",op=\"generate\",status=\"ok\"} 1.0",
            "genai_requests_total{model=\"m-1\",op=\"chat\",status=\"ok\"} 4.0",
            "genai_requests_total{model=\"m-1\",op=\"chat\",status=\"error\"} 1.0",
            "genai_tokens_in_total{model=\"m-1\"} 50.0",
            "genai_tokens_out_total{model=\"m-1\"} 10.0",
        ]
    );
    let exposed: String = registry.generate_latest();
    assert!(
        !exposed.contains("segredo") && !exposed.contains("test-key"),
        "{exposed}"
    );
}

fn json_reply(status: &Value, body: &Value) -> Act {
    Act::Reply {
        reply: json!({
            "status": status,
            "headers": {"content-type": "application/json"},
            "body": body.to_string(),
        }),
        split: 4096,
    }
}

#[tokio::test]
async fn the_ollama_generator_counts_as_python() {
    let recorded: Value = fixtures()["ollama"].clone();
    let mut acts: Vec<Act> = list(&recorded["replies"])
        .iter()
        .map(|reply| json_reply(&reply[0], &reply[1]))
        .collect();
    acts.push(json_reply(
        &json!(200),
        &json!({"message": {"role": "assistant", "content": "{\"total\": 3}"}}),
    ));
    let server: Server = Server::start(acts).await;
    let registry: CollectorRegistry = make_prometheus_registry();
    let metrics: GenAiMetrics =
        GenAiMetrics::new(&registry, GenAiMetricsOptions::default()).expect("registers");
    let cache: Arc<InMemoryGenerationCache> = Arc::new(InMemoryGenerationCache::default());
    let generator: OllamaGenerator = OllamaGenerator::new(OllamaGeneratorOptions {
        base_url: server.url.clone(),
        metrics: Some(metrics),
        generation_cache: Some(cache),
        num_ctx: std::num::NonZeroU32::new(4096),
        ..OllamaGeneratorOptions::new("m")
    })
    .expect("generator");
    let messages: [ChatMessage; 1] = [ChatMessage::user("oi")];
    let repeated: GenerationOptions = GenerationOptions {
        config: None,
        overrides: Map::from_iter([("do_sample".to_owned(), json!(false))]),
    };
    for _ in 0..2 {
        let text: String = generator
            .generate("oi", repeated.clone())
            .await
            .expect("text");
        assert_eq!(text, "oi");
    }
    for _ in 0..2 {
        generator
            .chat(&messages, GenerationOptions::default())
            .await
            .expect("text");
    }
    assert!(
        generator
            .chat(&messages, GenerationOptions::default())
            .await
            .is_err()
    );
    assert_eq!(json!(counted(&registry)), recorded["samples"]);
    generator
        .generate_structured::<Reply>("oi", None, GenerationOptions::default())
        .await
        .expect("struct");
    assert_eq!(
        counted(&registry)[1],
        "genai_requests_total{model=\"m\",op=\"chat\",status=\"ok\"} 3.0"
    );
}

/// Python's embedder takes `metrics=` and never writes to it either.
#[tokio::test]
async fn the_ollama_embedder_records_what_python_forgets() {
    assert_eq!(fixtures()["ollama"]["embedder_records"], false);
    let server: Server = Server::start(vec![
        json_reply(&json!(200), &json!({"embeddings": [[0.5]]})),
        json_reply(&json!(200), &json!({"embeddings": [[0.25]]})),
    ])
    .await;
    let registry: CollectorRegistry = make_prometheus_registry();
    let embedder: OllamaEmbedder = OllamaEmbedder::new(OllamaEmbedderOptions {
        base_url: server.url.clone(),
        metrics: Some(
            GenAiMetrics::new(&registry, GenAiMetricsOptions::default()).expect("registers"),
        ),
        ..OllamaEmbedderOptions::new("m")
    })
    .expect("embedder");
    embedder
        .embed(&["a".to_owned(), "b".to_owned()], Some(1))
        .await
        .expect("vectors");
    assert_eq!(
        counted(&registry),
        ["genai_requests_total{model=\"m\",op=\"embed\",status=\"ok\"} 1.0"]
    );
}
