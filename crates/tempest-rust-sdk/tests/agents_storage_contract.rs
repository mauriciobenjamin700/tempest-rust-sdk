//! Contract tests: the memory, the stores and the router of the agents
//! match Python v1.0.0.
//!
//! `tests/fixtures/agents_storage.json` is recorded by
//! `scripts/python_agents_storage_fixtures.py`. The tests at the end cover
//! what Python v1.0.0 does not do.
#![cfg(all(
    feature = "api",
    feature = "sse",
    feature = "sqlite",
    feature = "cache"
))]

mod agents_support;
mod redis_support;

use std::collections::BTreeMap;
use std::sync::Arc;

use agents_support::{Script, artifact_values, list, object, says, text, tool};
use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::http::request::Parts;
use axum::http::{HeaderMap, Request, StatusCode};
use fancy_regex::Regex;
use sea_orm::entity::prelude::*;
use sea_orm::{ConnectionTrait, DbBackend, IntoActiveModel, QueryOrder, Schema, Set};
use serde_json::{Value, json};
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::agents::{
    Agent, AgentArtifact, AgentContext, AgentFactory, AgentOptions, AgentOwner, AgentRouterOptions,
    AgentRunSink, AgentTool, AgentToolOptions, DEFAULT_FACT_PREFIX, DbAgentRunSink, DbFactStore,
    Fact, FactStore, FactToolsOptions, InMemoryAgentRunSink, InMemoryFactStore,
    RecallPromptOptions, RedisFactStore, SupportsMemorySearch, ToolError, ToolResult, agent_tool,
    fact_indexes, fact_tools, facts_prompt, make_agent_router, recall_prompt, scratchpad,
    scratchpad_tools,
};
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::cache::{AsyncRedisManager, redis};
use tempest_rust_sdk::db::{AsyncDatabaseManager, DatabaseOptions};
use tempest_rust_sdk::exceptions::UnauthorizedException;
use tempest_rust_sdk::genai::{ChatBackend, GenAiError, GenAiFuture};
use tower::ServiceExt;

const FACTS_DB: u8 = 8;

mod fact {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "FactModel", agent_fact)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "agent_facts")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod run {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "AgentRunModel", agent_run)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "agent_runs")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

fn fixtures() -> Value {
    serde_json::from_str(include_str!("fixtures/agents_storage.json")).expect("fixture")
}

async fn database() -> DatabaseConnection {
    let manager: AsyncDatabaseManager =
        AsyncDatabaseManager::new("sqlite+aiosqlite:///:memory:", DatabaseOptions::default());
    manager.connect().await.expect("connects");
    let db: DatabaseConnection = manager.connection().expect("connection");
    let schema: Schema = Schema::new(DbBackend::Sqlite);
    db.execute(&schema.create_table_from_entity(fact::Entity))
        .await
        .expect("facts");
    db.execute(&schema.create_table_from_entity(run::Entity))
        .await
        .expect("runs");
    db
}

async fn outcome(tools: &[AgentTool], call: &Value, context: &AgentContext) -> Value {
    let tool: &AgentTool = tools
        .iter()
        .find(|tool| tool.name == text(&call[0]))
        .expect("a known tool");
    let result: Result<ToolResult, ToolError> =
        tool.invoke(object(&call[1]), context.clone()).await;
    match result {
        Ok(result) => json!({
            "text": result.text,
            "artifacts": artifact_values(&result.artifacts),
        }),
        Err(error) => json!({"error": [error.kind(), error.message()]}),
    }
}

fn specs(tools: &[AgentTool]) -> Value {
    tools.iter().map(AgentTool::to_spec).collect()
}

#[tokio::test]
async fn memory_tools_match_python() {
    let expected: Value = fixtures()["tools"].take();
    let context: AgentContext = AgentContext::default();
    let notes: Vec<AgentTool> = scratchpad_tools("note");
    let store: Arc<InMemoryFactStore> = Arc::new(InMemoryFactStore::default());
    let facts: Vec<AgentTool> = fact_tools(
        Arc::<InMemoryFactStore>::clone(&store),
        Some("ana"),
        FactToolsOptions::default(),
    );
    assert_eq!(specs(&notes), expected["note_specs"]);
    assert_eq!(specs(&facts), expected["fact_specs"]);
    for call in list(&expected["note_calls"]) {
        assert_eq!(outcome(&notes, call, &context).await, call[2], "{call}");
    }
    assert_eq!(json!(scratchpad(&context)), {
        let notes: BTreeMap<String, Value> = object(&expected["notes"]).into_iter().collect();
        json!(notes)
    });
    for call in list(&expected["fact_calls"]) {
        assert_eq!(outcome(&facts, call, &context).await, call[2], "{call}");
    }
    let read_only: Vec<String> = fact_tools(
        store,
        None,
        FactToolsOptions {
            prefix: "fato".to_owned(),
            allow_forget: false,
            ..FactToolsOptions::default()
        },
    )
    .into_iter()
    .map(|tool| tool.name)
    .collect();
    assert_eq!(json!(read_only), expected["read_only"]);
}

/// Answers a search with what it was asked, or fails.
struct Memory(Option<Vec<String>>);

impl SupportsMemorySearch for Memory {
    fn search<'a>(
        &'a self,
        user_id: &'a str,
        query: &'a str,
        top_k: usize,
    ) -> GenAiFuture<'a, Vec<String>> {
        Box::pin(async move {
            let Some(hits) = &self.0 else {
                return Err(GenAiError::Failed("the index is down".into()));
            };
            let mut found: Vec<String> = vec![format!("{user_id}/{query}/{top_k}")];
            found.extend(hits.iter().cloned());
            Ok(found)
        })
    }
}

#[tokio::test]
async fn prompts_match_python() {
    let expected: Value = fixtures()["prompts"].take();
    let store: InMemoryFactStore = InMemoryFactStore::default();
    let heading: &str = "What you already know";
    for (key, value) in [("plan", "pro"), ("city", "Recife")] {
        store.put(key, value, Some("ana")).await.expect("stored");
    }
    let facts: String = facts_prompt(&store, Some("ana"), heading)
        .await
        .expect("facts");
    assert_eq!(json!(facts), expected["facts"]);
    let known: String = facts_prompt(&store, Some("ana"), "Known")
        .await
        .expect("facts");
    assert_eq!(json!(known), expected["facts_heading"]);
    let none: String = facts_prompt(&store, None, heading).await.expect("facts");
    assert_eq!(json!(none), expected["no_facts"]);
    for (memory, name) in [
        (Memory(Some(vec!["Likes red.".to_owned()])), "recall"),
        (Memory(None), "recall_down"),
    ] {
        let recalled: String =
            recall_prompt(&memory, "bikes", "ana", RecallPromptOptions::default()).await;
        assert_eq!(json!(recalled), expected[name]);
    }
}

/// The fact with the instant of the recorder.
fn dated(fact: &Fact, now: &Value) -> Value {
    assert!(fact.updated_at > 1.7e9);
    let mut fact: Value = json!(fact);
    fact["updated_at"] = now.clone();
    fact
}

async fn operate(store: &dyn FactStore, operations: &Value, now: &Value) {
    for case in list(operations) {
        let operation: &Vec<Value> = list(&case[0]);
        let subject: Option<&str> = operation.last().and_then(Value::as_str);
        let answer: Value = match text(&operation[0]) {
            "get" => json!(
                store
                    .get(text(&operation[1]), subject)
                    .await
                    .expect("answers")
                    .map(|fact| dated(&fact, now))
            ),
            "put" => dated(
                &store
                    .put(text(&operation[1]), text(&operation[2]), subject)
                    .await
                    .expect("answers"),
                now,
            ),
            "forget" => json!(
                store
                    .forget(text(&operation[1]), subject)
                    .await
                    .expect("answers")
            ),
            _ => store
                .all(subject)
                .await
                .expect("answers")
                .into_iter()
                .map(|fact| dated(&fact, now))
                .collect(),
        };
        assert_eq!(answer, case[1], "{}", case[0]);
    }
}

#[tokio::test]
async fn fact_stores_match_python() {
    let expected: Value = fixtures();
    let now: &Value = &expected["now"];
    operate(
        &InMemoryFactStore::default(),
        &expected["memory_operations"],
        now,
    )
    .await;

    let db: DatabaseConnection = database().await;
    for index in fact_indexes::<fact::Entity>() {
        db.execute(&index).await.expect("index");
    }
    operate(
        &DbFactStore::<fact::Entity>::new(db.clone()),
        &expected["database"]["operations"],
        now,
    )
    .await;
    let rows: Value = fact::Entity::find()
        .order_by_asc(fact::Column::CreatedAt)
        .all(&db)
        .await
        .expect("rows")
        .into_iter()
        .map(|row| {
            json!({
                "key": row.key,
                "value": row.value,
                "subject": row.subject,
                "written_at": now,
            })
        })
        .collect();
    assert_eq!(rows, expected["database"]["facts"]);
}

#[tokio::test]
async fn redis_facts_match_python() {
    let expected: Value = fixtures();
    let now: &Value = &expected["now"];
    redis_support::flush(FACTS_DB).await;
    let manager: AsyncRedisManager = AsyncRedisManager::new(redis_support::redis_url(FACTS_DB));
    manager.connect().await.expect("connects");
    let store: RedisFactStore = RedisFactStore::new(manager.client_proxy(), DEFAULT_FACT_PREFIX);
    operate(&store, &expected["redis"]["operations"], now).await;

    let mut connection = redis_support::raw(FACTS_DB).await;
    let keys: Vec<String> = redis::cmd("KEYS")
        .arg("*")
        .query_async(&mut connection)
        .await
        .expect("KEYS");
    let mut hashes: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    for key in keys {
        let mut hash: BTreeMap<String, String> = redis::cmd("HGETALL")
            .arg(&key)
            .query_async(&mut connection)
            .await
            .expect("HGETALL");
        for stored in hash.values_mut() {
            let parsed: Value = serde_json::from_str(stored).expect("JSON");
            let updated_at: f64 = parsed["updated_at"].as_f64().expect("a number");
            *stored = stored.replace(&format!("{updated_at:?}"), &now.to_string());
        }
        hashes.insert(key, hash);
    }
    assert_eq!(json!(hashes), expected["redis"]["hashes"]);

    redis::cmd("HSET")
        .arg("agent:facts:eve")
        .arg("plan")
        .arg("{}")
        .query_async::<()>(&mut connection)
        .await
        .expect("HSET");
    let broken = store.get("plan", Some("eve")).await.expect_err("no value");
    assert_eq!(broken.to_string(), "the fact store failed");
}

/// `text` with every duration as `0`.
fn still(text: &str) -> String {
    Regex::new(r#""seconds":( ?)[0-9.e+-]+"#)
        .expect("a pattern")
        .replace_all(text, r#""seconds":${1}0"#)
        .into_owned()
}

fn artist(script: &Value, sink: Arc<dyn AgentRunSink>) -> Agent {
    Agent::new(
        Script::new(script),
        AgentOptions {
            tools: vec![tool("draw"), tool("echo")],
            run_sink: Some(sink),
            name: "artist".to_owned(),
            ..AgentOptions::default()
        },
    )
}

#[tokio::test]
async fn run_rows_match_python_and_know_their_owner() {
    let expected: Value = fixtures()["database"]["runs"].take();
    let db: DatabaseConnection = database().await;
    let sink: DbAgentRunSink<run::Entity> = DbAgentRunSink::new(db.clone());
    let agent: Agent = artist(
        &json!([
            says(
                "Desenhando.",
                &[("draw", json!({})), ("echo", json!({"text": "olá"}))]
            ),
            says("Pronto.", &[]),
            says("", &[]),
        ]),
        Arc::new(sink.clone()),
    );
    let first = agent
        .run(" Desenhe. ", AgentContext::for_owner("ana"))
        .await;
    agent.run(" Desenhe. ", AgentContext::default()).await;
    let rows: Vec<run::Model> = run::Entity::find()
        .order_by_asc(run::Column::CreatedAt)
        .all(&db)
        .await
        .expect("rows");
    let shown: Value = rows
        .iter()
        .map(|row| {
            json!({
                "agent": row.agent,
                "goal": row.goal,
                "output": row.output,
                "stop_reason": row.stop_reason,
                "seconds": row.seconds,
                "step_count": row.step_count,
                "steps": row.steps,
                "artifact_names": row.artifact_names,
            })
        })
        .collect();
    let shown: Value = serde_json::from_str(&still(&shown.to_string())).expect("JSON");
    assert_eq!(shown, expected);
    let mine: Vec<run::Model> = sink.recent_of(Some("ana"), 10).await.expect("rows");
    assert_eq!(mine.len(), 1);
    assert_eq!(mine[0].run_id.as_deref(), Some(first.run_id.as_str()));
    assert_eq!(sink.recent_of(None, 10).await.expect("rows").len(), 1);
    assert!(
        sink.recent_of(Some("bia"), 10)
            .await
            .expect("rows")
            .is_empty()
    );
}

fn page() -> AgentTool {
    AgentTool::new(
        "page",
        "Write files.",
        json!({"type": "object", "properties": {}}),
        |_arguments, _context| async move {
            let result: ToolResult = [
                ("page.html", "text/html"),
                ("notes.txt", "text/plain"),
                ("data.csv", "text/csv; charset=latin-1"),
            ]
            .into_iter()
            .fold(ToolResult::new("Wrote."), |result, (name, media_type)| {
                result.with_artifact(AgentArtifact::new(name, media_type, "<b>"))
            });
            Ok(result)
        },
    )
}

fn user_of(parts: &Parts) -> Result<String, AppError> {
    parts
        .headers
        .get("x-user")
        .and_then(|user| user.to_str().ok())
        .map(str::to_owned)
        .ok_or_else(|| UnauthorizedException::default().into())
}

fn owner() -> AgentOwner {
    Arc::new(|parts: &Parts| Box::pin(std::future::ready(user_of(parts))))
}

fn app(http: &Value, prompted: &Arc<Script>) -> Router {
    let store: Arc<InMemoryAgentRunSink> = Arc::new(InMemoryAgentRunSink::default());
    let helper: Agent = Agent::new(
        Script::new(&http["helper_script"]),
        AgentOptions {
            tools: vec![tool("draw")],
            name: "helper".to_owned(),
            ..AgentOptions::default()
        },
    );
    let agent: Agent = Agent::new(
        Script::new(&http["script"]),
        AgentOptions {
            tools: vec![
                tool("draw"),
                page(),
                tool("echo"),
                agent_tool(helper, AgentToolOptions::default()),
            ],
            run_sink: Some(Arc::<InMemoryAgentRunSink>::clone(&store)),
            ..AgentOptions::default()
        },
    );
    let backend: Arc<dyn ChatBackend> = Arc::<Script>::clone(prompted);
    let factory: AgentFactory = Arc::new(move |parts: &Parts| {
        let agent: Result<Agent, AppError> = user_of(parts).map(|user| {
            Agent::new(
                Arc::clone(&backend),
                AgentOptions {
                    system_prompt: format!("You serve {user}."),
                    ..AgentOptions::default()
                },
            )
        });
        Box::pin(std::future::ready(agent))
    });
    let router: Router = make_agent_router(
        agent,
        AgentRouterOptions {
            run_store: Some(store),
            owner: Some(owner()),
            ..AgentRouterOptions::default()
        },
    )
    .merge(make_agent_router(
        factory,
        AgentRouterOptions {
            prefix: "/factory".to_owned(),
            ..AgentRouterOptions::default()
        },
    ));
    register_exception_handlers(router, ExceptionHandlerOptions::default())
}

async fn send(app: &Router, case: &Value, path: &str) -> (StatusCode, HeaderMap, Bytes) {
    let mut request = Request::builder().method(text(&case["method"])).uri(path);
    if let Some(user) = case["user"].as_str() {
        request = request.header("x-user", user);
    }
    let body: Body = match case.get("body") {
        None => Body::empty(),
        Some(body) => {
            request = request.header("content-type", "application/json");
            Body::from(body.to_string())
        }
    };
    let response = app
        .clone()
        .oneshot(request.body(body).expect("a request"))
        .await
        .expect("an answer");
    let (parts, body) = response.into_parts();
    let body: Bytes = to_bytes(body, usize::MAX).await.expect("a body");
    (parts.status, parts.headers, body)
}

#[tokio::test]
async fn http_answers_match_python() {
    let http: Value = fixtures()["http"].take();
    let prompted: Arc<Script> = Script::new(&json!([says("Hello.", &[])]));
    let app: Router = app(&http, &prompted);
    let run_id: Regex = Regex::new(r#""run_id": ?"([^"]+)""#).expect("a pattern");
    let mut runs: Vec<String> = Vec::new();
    for case in list(&http["requests"]) {
        let mut path: String = text(&case["path"]).to_owned();
        for (index, id) in runs.iter().enumerate() {
            path = path.replace(&format!("<run {index}>"), id);
        }
        let (status, headers, body) = send(&app, case, &path).await;
        let mut answer: String = still(&agents_support::latin1(&body));
        if text(&case["method"]) == "POST" && status == StatusCode::OK {
            let id: String = run_id
                .captures_iter(&answer)
                .filter_map(Result::ok)
                .last()
                .and_then(|found| found.get(1))
                .expect("a run id")
                .as_str()
                .to_owned();
            runs.push(id);
        }
        for (index, id) in runs.iter().enumerate() {
            answer = answer.replace(id.as_str(), &format!("<run {index}>"));
        }
        assert_eq!(json!(status.as_u16()), case["status"], "{case}");
        assert_eq!(answer, text(&case["text"]), "{case}");
        assert_eq!(headers["content-type"], text(&case["type"]), "{case}");
        if path.contains("/artifacts/") && status == StatusCode::OK {
            let active: bool = path.contains("page.html") || path.contains("data.csv");
            assert_eq!(headers["x-content-type-options"], "nosniff");
            assert_eq!(headers.contains_key("content-disposition"), active);
            assert_eq!(headers.contains_key("content-security-policy"), active);
        }
    }
    assert_eq!(prompted.seen()["messages"], http["prompted"]);
}

#[tokio::test]
async fn a_media_type_that_is_no_header_is_a_download() {
    let store: Arc<InMemoryAgentRunSink> = Arc::new(InMemoryAgentRunSink::default());
    let mut run = tempest_rust_sdk::agents::AgentRun::new("Draw.", "agent");
    for (name, media_type) in [
        ("a", "image/png\r\nset-cookie: a=b"),
        ("b.svg", "image/svg+xml"),
        ("c", ""),
    ] {
        run.artifacts
            .push(AgentArtifact::new(name, media_type, "x"));
    }
    store.record(&run).await.expect("kept");
    let app: Router = make_agent_router(
        Agent::new(Script::new(&json!([])), AgentOptions::default()),
        AgentRouterOptions {
            run_store: Some(store),
            ..AgentRouterOptions::default()
        },
    );
    for name in ["a", "b.svg", "c"] {
        let path: String = format!("/api/agent/runs/{}/artifacts/{name}", run.run_id);
        let (status, headers, _) = send(&app, &json!({"method": "GET"}), &path).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["content-disposition"], "attachment", "{name}");
        assert!(!headers.contains_key("set-cookie"));
    }
}

/// The table Python v1.0.0 leaves without `UNIQUE (subject, key)` ends with
/// two rows after two writes at once, and its store then raises for ever.
#[tokio::test]
async fn a_fact_written_twice_is_still_one_fact() {
    let db: DatabaseConnection = database().await;
    let store: DbFactStore<fact::Entity> = DbFactStore::new(db.clone());
    for subject in [None, Some("ana")] {
        store.put("plan", "pro", subject).await.expect("stored");
        let first: fact::Model = fact::Entity::find()
            .order_by_desc(fact::Column::CreatedAt)
            .one(&db)
            .await
            .expect("reads")
            .expect("a row");
        let mut copy: fact::ActiveModel = first.into_active_model().reset_all();
        copy.id = Set(Uuid::new_v4());
        copy.value = Set("old".to_owned());
        copy.written_at = Set(1.0);
        copy.insert(&db).await.expect("stored");
        let read = store.get("plan", subject).await.expect("reads");
        assert_eq!(read.expect("a fact").value, "pro");
        assert_eq!(store.all(subject).await.expect("reads").len(), 1);
        store.put("plan", "free", subject).await.expect("stored");
        let read = store.all(subject).await.expect("reads");
        assert_eq!(read[0].value, "free");
        assert!(store.forget("plan", subject).await.expect("deletes"));
        assert!(store.get("plan", subject).await.expect("reads").is_none());
    }
}

#[tokio::test]
async fn writes_at_once_leave_one_row_under_the_index() {
    let db: DatabaseConnection = database().await;
    for index in fact_indexes::<fact::Entity>() {
        db.execute(&index).await.expect("index");
    }
    let store: DbFactStore<fact::Entity> = DbFactStore::new(db.clone());
    let writes = (0..8).map(|number| {
        let store: DbFactStore<fact::Entity> = store.clone();
        tokio::spawn(async move { store.put("plan", &number.to_string(), Some("ana")).await })
    });
    for write in writes.collect::<Vec<_>>() {
        write.await.expect("joins").expect("stored");
    }
    assert_eq!(fact::Entity::find().count(&db).await.expect("counts"), 1);
}

#[tokio::test]
async fn a_database_failure_says_nothing_to_the_model() {
    let manager: AsyncDatabaseManager =
        AsyncDatabaseManager::new("sqlite+aiosqlite:///:memory:", DatabaseOptions::default());
    manager.connect().await.expect("connects");
    let db: DatabaseConnection = manager.connection().expect("connection");
    let store: Arc<DbFactStore<fact::Entity>> = Arc::new(DbFactStore::new(db));
    let script: Arc<Script> = Script::new(&json!([
        says("", &[("fact_list", json!({}))]),
        says("ok", &[]),
    ]));
    let agent: Agent = Agent::new(
        Arc::<Script>::clone(&script),
        AgentOptions {
            tools: fact_tools(store, Some("ana"), FactToolsOptions::default()),
            ..AgentOptions::default()
        },
    );
    agent.run("Go.", AgentContext::default()).await;
    assert_eq!(
        script.seen()["messages"][1][3]["content"],
        "tool failed: FactStoreError"
    );
}
