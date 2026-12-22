//! Contract tests: `PgVectorStore` and `PgChatMemory` leave the same rows and
//! indexes, and answer the same searches, as Python v1.0.0.
//!
//! `tests/fixtures/genai_rag_pg.json` is recorded by
//! `scripts/python_genai_rag_pg_fixtures.py` against the disposable pgvector
//! of `scripts/with_pgvector.sh`; `make test` starts the same one and sets
//! `TEMPEST_TEST_PGVECTOR_URL`. Scores are compared to six places.

#![cfg(feature = "postgres")]

mod genai_rag_support;

use std::num::{NonZeroU32, NonZeroUsize};
use std::sync::Arc;

use chrono::{DateTime, SecondsFormat, Utc};
use genai_rag_support::{CountingEmbedder, chunks, count, dump, float, list, size, size_or, text};
use sea_orm::{
    ConnectionTrait, Database, DatabaseConnection, DbBackend, Statement, TransactionTrait,
};
use serde_json::{Value, json};
use tempest_rust_sdk::agents::{RecallPromptOptions, recall_prompt};
use tempest_rust_sdk::genai::GenAiError;
use tempest_rust_sdk::genai::rag::{
    AnnIndex, Chunk, DEFAULT_VECTOR_TABLE, MemoryHit, MemoryMessage, MemorySearch, PgChatMemory,
    PgChatMemoryOptions, PgSearchOptions, PgVectorStore, RagError, VectorStore,
};

const DIM: u32 = 12;

fn fixtures() -> Value {
    serde_json::from_str(include_str!("fixtures/genai_rag_pg.json")).expect("fixture is valid JSON")
}

/// A fresh database of its own, dropped by the next run of the same name.
async fn database(name: &str) -> DatabaseConnection {
    let url: String = std::env::var("TEMPEST_TEST_PGVECTOR_URL")
        .expect("TEMPEST_TEST_PGVECTOR_URL: run through make test (scripts/with_pgvector.sh)");
    let admin: DatabaseConnection = Database::connect(&url).await.expect("admin connects");
    let database: String = format!("trs_genai_rag_{name}");
    for sql in [
        format!("DROP DATABASE IF EXISTS {database} WITH (FORCE)"),
        format!("CREATE DATABASE {database}"),
    ] {
        admin.execute_unprepared(&sql).await.expect("database");
    }
    let base: &str = url.rsplit_once('/').expect("database in URL").0;
    let db: DatabaseConnection = Database::connect(format!("{base}/{database}"))
        .await
        .expect("connects");
    for schema in ["app", "ann", "long"] {
        db.execute_unprepared(&format!("CREATE SCHEMA {schema}"))
            .await
            .expect("schema");
    }
    db
}

/// The rows of `sql`, each as the JSON array of its columns.
async fn rows(db: &DatabaseConnection, sql: &str) -> Value {
    let wrapped: String = format!(
        "SELECT (SELECT json_agg(value) FROM json_each(to_json(q)))::text AS row FROM ({sql}) q"
    );
    db.query_all_raw(Statement::from_string(DbBackend::Postgres, wrapped))
        .await
        .expect("query")
        .iter()
        .map(|row| {
            let row: String = row.try_get("", "row").expect("row");
            serde_json::from_str::<Value>(&row).expect("JSON")
        })
        .collect()
}

async fn index_definitions(db: &DatabaseConnection, schema: &str) -> Value {
    let sql: String = format!(
        "SELECT indexname, indexdef FROM pg_indexes WHERE schemaname = '{schema}' \
         ORDER BY indexname"
    );
    rows(db, &sql).await
}

fn positive(kwargs: &Value, name: &str) -> Option<NonZeroU32> {
    NonZeroU32::new(u32::try_from(size(kwargs.get(name)?)).expect("u32"))
}

fn ann_index(kwargs: &Value) -> Option<AnnIndex> {
    match text(kwargs.get("ann_index")?) {
        "hnsw" => Some(AnnIndex::Hnsw {
            m: positive(kwargs, "m"),
            ef_construction: positive(kwargs, "ef_construction"),
        }),
        _ => Some(AnnIndex::IvfFlat {
            lists: positive(kwargs, "lists"),
        }),
    }
}

/// Assert two hits equal, the named floats to six places.
fn assert_close(mut found: Value, expected: &Value, floats: &[&str]) {
    assert_eq!(list(&found).len(), list(expected).len(), "{found}");
    for (hit, wanted) in found
        .as_array_mut()
        .expect("array")
        .iter_mut()
        .zip(list(expected))
    {
        for name in floats {
            let difference: f64 = (float(&hit[*name]) - float(&wanted[*name])).abs();
            assert!(difference < 2e-6, "{hit} {wanted}");
            hit[*name] = wanted[*name].clone();
        }
        assert_eq!(hit, wanted);
    }
}

#[tokio::test]
async fn targets_and_defaults_match() {
    let defaults: Value =
        serde_json::from_str(include_str!("fixtures/genai_rag.json")).expect("fixture");
    let functions: &Value = &defaults["defaults"]["functions"];
    assert_eq!(
        functions["pg_store"],
        json!({"table": DEFAULT_VECTOR_TABLE})
    );
    let search: PgSearchOptions = PgSearchOptions::default();
    assert_eq!(
        functions["pg_store_search"],
        json!({"top_k": search.top_k, "ef_search": search.ef_search, "probes": search.probes})
    );
    let memory: PgChatMemoryOptions = PgChatMemoryOptions::default();
    assert_eq!(
        functions["pg_memory"],
        json!({
            "table": memory.table,
            "top_k": memory.top_k,
            "min_similarity": memory.min_similarity,
            "recency_halflife_days": memory.recency_halflife_days,
            "recency_weight": memory.recency_weight,
            "max_entries_per_user": memory.max_entries_per_user,
            "min_content_chars": memory.min_content_chars,
            "candidate_multiplier": memory.candidate_multiplier,
            "ef_search": memory.ef_search,
            "probes": memory.probes,
        })
    );
    let db: DatabaseConnection = database("targets").await;
    for case in list(&fixtures()["targets"]) {
        let dim: u32 = u32::try_from(size(&case["dim"])).expect("u32");
        match PgVectorStore::new(db.clone(), dim, text(&case["table"])) {
            Ok(store) => assert_eq!(store.ann_index_name(), case["ann_index_name"]),
            Err(error) => assert_eq!(error.to_string(), case["error"], "{case}"),
        }
    }
}

#[tokio::test]
async fn the_store_matches() {
    let fixture: Value = fixtures();
    let db: DatabaseConnection = database("store").await;
    let store: PgVectorStore = PgVectorStore::new(db.clone(), DIM, "app.docs").expect("store");
    for step in list(&fixture["store"]) {
        let batch: Vec<Chunk> = chunks(&step["batch"]);
        let vectors: Vec<Vec<f64>> = batch.iter().map(|chunk| count(&chunk.text)).collect();
        store.add(&batch, &vectors).await.expect("add");
        let stored: Value = rows(
            &db,
            "SELECT text, source, chunk_index, page FROM app.docs ORDER BY source, chunk_index",
        )
        .await;
        assert_eq!(stored, step["rows"]);
        for search in list(&step["searches"]) {
            let kwargs: &Value = &search["kwargs"];
            let options: PgSearchOptions = PgSearchOptions {
                top_k: size_or(kwargs, "top_k", 5),
                ef_search: positive(kwargs, "ef_search"),
                probes: positive(kwargs, "probes"),
            };
            let hits: Vec<Chunk> = store
                .search(&count(text(&search["query"])), options)
                .await
                .expect("search");
            assert_close(dump(&hits), &search["hits"], &["score"]);
        }
    }
    assert_eq!(
        index_definitions(&db, "app").await,
        fixture["store_indexes"]
    );
}

#[tokio::test]
async fn a_failed_add_keeps_the_old_rows_and_large_batches_fit() {
    let db: DatabaseConnection = database("atomic").await;
    let store: PgVectorStore = PgVectorStore::new(db.clone(), 2, "docs").expect("store");
    let old: [Chunk; 1] = [Chunk::new("old", "kb", 0)];
    store.add(&old, &[vec![1.0, 0.0]]).await.expect("add");
    let new: [Chunk; 1] = [Chunk::new("new", "kb", 0)];
    store.add(&new, &[vec![1.0]]).await.expect_err("dimension");
    let error: RagError = store.add(&new, &[]).await.expect_err("counts");
    assert!(matches!(error, RagError::Invalid(_)));
    let dynamic: &dyn VectorStore = &store;
    let crossed: GenAiError = dynamic
        .add(&new, &[vec![1.0]])
        .await
        .expect_err("dimension");
    assert!(
        matches!(RagError::from(crossed), RagError::Database(_)),
        "the database error survives the trait"
    );
    let far: [Chunk; 1] = [Chunk::new("far", "kb", i64::MAX)];
    let error: RagError = store.add(&far, &[vec![1.0, 0.0]]).await.expect_err("index");
    assert!(matches!(error, RagError::Invalid(_)));
    assert_eq!(rows(&db, "SELECT text FROM docs").await, json!([["old"]]));

    let many: Vec<Chunk> = (0..1201)
        .map(|index| Chunk::new("x", &format!("s{index}"), index))
        .collect();
    let vectors: Vec<Vec<f64>> = vec![vec![0.0, 1.0]; many.len()];
    dynamic.add(&many, &vectors).await.expect("add");
    dynamic.add(&many, &vectors).await.expect("replace");
    assert_eq!(
        rows(&db, "SELECT count(*) FROM docs").await,
        json!([[1202]])
    );
    assert_eq!(
        dynamic.search(&[0.0, 1.0], 7).await.expect("search").len(),
        7
    );
}

#[tokio::test]
async fn approximate_indexes_match() {
    let fixture: Value = fixtures()["indexes"].take();
    let db: DatabaseConnection = database("ann").await;
    for call in list(&fixture["calls"]) {
        let store: PgVectorStore =
            PgVectorStore::new(db.clone(), DIM, text(&call["table"])).expect("store");
        let error: Option<String> = store
            .ensure_schema(ann_index(&call["kwargs"]))
            .await
            .err()
            .map(|error| error.to_string());
        assert_eq!(json!(error), call["error"], "{call}");
    }
    let options: PgChatMemoryOptions = PgChatMemoryOptions {
        table: "ann.chat".to_owned(),
        ..PgChatMemoryOptions::default()
    };
    let chat: PgChatMemory =
        PgChatMemory::new(CountingEmbedder::new(false), db.clone(), DIM, options).expect("memory");
    chat.ensure_schema(Some(AnnIndex::Hnsw {
        m: NonZeroU32::new(4),
        ef_construction: None,
    }))
    .await
    .expect("schema");
    assert_eq!(index_definitions(&db, "ann").await, fixture["definitions"]);
}

#[tokio::test]
async fn a_long_table_name_keeps_its_source_index() {
    let bugs: Value = fixtures()["bugs"].take();
    assert_eq!(list(&bugs["source_index_of_a_63_byte_table"]).len(), 1);
    let db: DatabaseConnection = database("long").await;
    let table: String = format!("long.{}", "t".repeat(63));
    let store: PgVectorStore = PgVectorStore::new(db.clone(), 2, &table).expect("store");
    store.ensure_schema(None).await.expect("schema");
    let names: Value = index_definitions(&db, "long").await;
    assert_eq!(list(&names).len(), 2);
    assert!(text(&names[0][0]).ends_with("_source_idx"), "{names}");
}

#[tokio::test]
async fn processes_that_start_together_create_the_schema_once() {
    let db: DatabaseConnection = database("race").await;
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let store: PgVectorStore = PgVectorStore::new(db.clone(), 2, "docs").expect("store");
        tasks.spawn(async move { store.ensure_schema(None).await });
    }
    while let Some(outcome) = tasks.join_next().await {
        outcome.expect("joins").expect("schema");
    }
}

#[tokio::test]
async fn search_tuning_does_not_outlive_the_search() {
    let db: DatabaseConnection = database("tuning").await;
    let transaction = db.begin().await.expect("begin");
    transaction
        .execute_unprepared("CREATE EXTENSION vector")
        .await
        .expect("extension");
    transaction.commit().await.expect("commit");
    let url: String = std::env::var("TEMPEST_TEST_PGVECTOR_URL").expect("URL");
    let base: &str = url.rsplit_once('/').expect("database in URL").0;
    let mut single: sea_orm::ConnectOptions =
        sea_orm::ConnectOptions::new(format!("{base}/trs_genai_rag_tuning"));
    single.max_connections(1);
    let db: DatabaseConnection = Database::connect(single).await.expect("connects");
    let store: PgVectorStore = PgVectorStore::new(db.clone(), 2, "docs").expect("store");
    let options: PgSearchOptions = PgSearchOptions {
        ef_search: NonZeroU32::new(77),
        probes: NonZeroU32::new(5),
        ..PgSearchOptions::default()
    };
    store.search(&[1.0, 0.0], options).await.expect("search");
    let settings: Value = rows(
        &db,
        "SELECT current_setting('hnsw.ef_search'), current_setting('ivfflat.probes') AS probes",
    )
    .await;
    assert_eq!(settings, json!([["40", "1"]]));
}

fn memory(db: &DatabaseConnection, embedder: &Arc<CountingEmbedder>, dim: u32) -> PgChatMemory {
    let options: PgChatMemoryOptions = PgChatMemoryOptions {
        table: "app.memory".to_owned(),
        recency_weight: 0.0,
        max_entries_per_user: 3,
        ..PgChatMemoryOptions::default()
    };
    PgChatMemory::new(
        Arc::<CountingEmbedder>::clone(embedder),
        db.clone(),
        dim,
        options,
    )
    .expect("memory")
}

async fn memory_rows(db: &DatabaseConnection) -> Value {
    let mut stored: Value = rows(
        db,
        "SELECT message_id, user_id, chat_id, role, content, created_at FROM app.memory \
         ORDER BY message_id",
    )
    .await;
    for row in stored.as_array_mut().expect("array") {
        let instant: DateTime<Utc> = text(&row[5]).parse().expect("instant");
        row[5] = json!(instant.to_rfc3339_opts(SecondsFormat::Secs, false));
    }
    stored
}

#[tokio::test]
async fn the_chat_memory_matches() {
    let fixture: Value = fixtures()["memory"].take();
    let db: DatabaseConnection = database("memory").await;
    let embedder: Arc<CountingEmbedder> = CountingEmbedder::new(false);
    let chat: PgChatMemory = memory(&db, &embedder, DIM);
    for case in list(&fixture["messages"]) {
        let message: MemoryMessage<'_> = MemoryMessage {
            user_id: text(&case["user_id"]),
            chat_id: text(&case["chat_id"]),
            message_id: text(&case["message_id"]),
            role: text(&case["role"]),
            content: text(&case["content"]),
            created_at: text(&case["created_at"]).parse().expect("instant"),
        };
        match chat.index(message).await {
            Ok(indexed) => assert_eq!(json!(indexed), case["indexed"], "{case}"),
            Err(error) => assert_eq!(error.to_string(), case["error"], "{case}"),
        }
        assert_eq!(memory_rows(&db).await, case["rows"], "{case}");
    }
    for case in list(&fixture["searches"]) {
        let search: MemorySearch<'_> = MemorySearch {
            exclude_chat_id: case.get("exclude_chat_id").map(text),
            top_k: case.get("top_k").map(size),
            min_similarity: case.get("min_similarity").map(float),
            ..MemorySearch::new(text(&case["user_id"]), text(&case["query"]))
        };
        let hits: Vec<MemoryHit> = chat.search(search).await.expect("search");
        assert_close(dump(&hits), &case["hits"], &["similarity", "score"]);
    }
    for case in list(&fixture["recalled"]) {
        let recalled: String = recall_prompt(
            &chat,
            text(&case[1]),
            text(&case[0]),
            RecallPromptOptions {
                top_k: size(&case[2]),
                ..RecallPromptOptions::default()
            },
        )
        .await;
        assert_eq!(recalled, text(&case[3]), "{case}");
    }
    chat.delete_for_chat("ana", "c4").await.expect("delete");
    assert_eq!(memory_rows(&db).await, fixture["after_chat"]);

    let transaction = db.begin().await.expect("begin");
    chat.delete_for_user_in(&transaction, "ana")
        .await
        .expect("delete");
    transaction.rollback().await.expect("rollback");
    assert_eq!(memory_rows(&db).await, fixture["after_chat"]);
    chat.delete_for_user("ana").await.expect("delete");
    assert_eq!(memory_rows(&db).await, fixture["after_user"]);

    let wrong: PgChatMemory = memory(&db, &embedder, 3);
    let error: RagError = wrong
        .index(MemoryMessage {
            user_id: "u",
            chat_id: "c",
            message_id: "m",
            role: "user",
            content: "long enough",
            created_at: DateTime::UNIX_EPOCH,
        })
        .await
        .expect_err("dimension");
    assert_eq!(error.to_string(), fixture["wrong_dimension"]);
    assert_eq!(embedder.calls(), fixture["embedder_calls"]);
}

#[tokio::test]
async fn a_user_with_few_rows_is_found_through_an_approximate_index() {
    let db: DatabaseConnection = database("filtered").await;
    let options: PgChatMemoryOptions = PgChatMemoryOptions {
        min_similarity: 0.0,
        max_entries_per_user: 0,
        candidate_multiplier: NonZeroUsize::MIN,
        ef_search: NonZeroU32::new(1),
        ..PgChatMemoryOptions::default()
    };
    let chat: PgChatMemory =
        PgChatMemory::new(CountingEmbedder::new(false), db.clone(), DIM, options).expect("memory");
    chat.ensure_schema(Some(AnnIndex::Hnsw {
        m: None,
        ef_construction: None,
    }))
    .await
    .expect("schema");
    db.execute_unprepared(
        "INSERT INTO chat_memory SELECT 'b' || n, 'busy', 'c', 'user', 'noise', now(), \
         ('[' || (SELECT string_agg((1 + (n * k) % 7)::text, ',') FROM generate_series(1, 12) k) \
         || ']')::vector FROM generate_series(1, 3000) n; ANALYZE chat_memory",
    )
    .await
    .expect("noise");
    for index in 0..4 {
        chat.index(MemoryMessage {
            user_id: "quiet",
            chat_id: "c",
            message_id: &format!("q{index}"),
            role: "user",
            content: &format!("mensagem rara {index}"),
            created_at: Utc::now(),
        })
        .await
        .expect("index");
    }
    let hits: Vec<MemoryHit> = chat
        .search(MemorySearch::new("quiet", "mensagem rara"))
        .await
        .expect("search");
    assert_eq!(hits.len(), 4);
}
