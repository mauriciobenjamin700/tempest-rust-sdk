//! Contract test: `make_chat_router` against
//! `tests/fixtures/chat_router.json`, which
//! `scripts/python_chat_router_fixtures.py` records from the Python SDK.
//!
//! Every request runs in order over SQLite on both sides and must answer
//! the same status and body; the stream's two frame filters must give the
//! same result for the same frame. The live stream (closing on removal,
//! the re-check, the history window) is checked against a broker here,
//! where the Python fixture has no client that holds an SSE stream open.
//! Generated ids become `<id:N>` and timestamps `<ts:SHAPE>` on both sides.

#![cfg(all(feature = "sqlite", feature = "sse"))]

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::{Request, StatusCode};
use chrono::{DateTime, Utc};
use fancy_regex::{Captures, Regex};
use futures_util::StreamExt;
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Schema};
use serde_json::{Value, json};
use tempest_rust_sdk::UnauthorizedException;
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::chat::{
    ChatRouterOptions, ChatService, attachment_indexes, conversation_indexes, make_chat_router,
    message_indexes, participant_indexes, reaction_indexes, removed_user_id, scope_frame,
};
use tempest_rust_sdk::db::repository::BaseRepository;
use tempest_rust_sdk::db::{AsyncDatabaseManager, DatabaseOptions};
use tempest_rust_sdk::schemas::parse_utc;
use tempest_rust_sdk::sse::{SseBroker, SseBrokerOptions};
use tower::ServiceExt;
use uuid::Uuid;

mod conversation {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ConversationModel", conversation)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "ch_conversations")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod participant {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ConversationParticipantModel", conversation_participant)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "ch_participants")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod message {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "MessageModel", message)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "ch_messages")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod attachment {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "MessageAttachmentModel", message_attachment)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "ch_attachments")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod reaction {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "MessageReactionModel", message_reaction)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "ch_reactions")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

type Service = ChatService<
    'static,
    conversation::Entity,
    participant::Entity,
    message::Entity,
    attachment::Entity,
    reaction::Entity,
>;

const FIXTURES: &str = include_str!("fixtures/chat_router.json");

/// The `ctx.error` of a body that is not JSON comes from `serde_json`, not
/// from Python's `json` module (D11); position, type and shape are the same.
const SERDE_REASON: &str = "expected ident";
const PYTHON_REASON: &str = "Expecting value";

const ANA: &str = "00000000-0000-4000-8000-0000000000a1";
const BIA: &str = "00000000-0000-4000-8000-0000000000b2";
const CAIO: &str = "00000000-0000-4000-8000-0000000000c3";
const DUDA: &str = "00000000-0000-4000-8000-0000000000d4";

const KNOWN: [&str; 6] = [
    ANA,
    BIA,
    CAIO,
    DUDA,
    "00000000-0000-4000-8000-0000000000e5",
    "00000000-0000-4000-8000-0000000000ff",
];

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

/// The Python marker: generated ids numbered by first appearance,
/// timestamps reduced to their shape.
struct Marker {
    ids: HashMap<String, String>,
    uuid: Regex,
    timestamp: Regex,
    digit: Regex,
}

impl Marker {
    fn new() -> Self {
        Self {
            ids: HashMap::new(),
            uuid: Regex::new(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
                .expect("regex"),
            timestamp: Regex::new(
                r"\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})?",
            )
            .expect("regex"),
            digit: Regex::new(r"\d").expect("regex"),
        }
    }

    fn mark(&mut self, text: &str) -> String {
        let ids: &mut HashMap<String, String> = &mut self.ids;
        let marked: String = self
            .uuid
            .replace_all(text, |captures: &Captures<'_, str>| {
                let value: &str = &captures[0];
                if KNOWN.contains(&value) {
                    return value.to_owned();
                }
                let next: String = format!("<id:{}>", ids.len() + 1);
                ids.entry(value.to_owned()).or_insert(next).clone()
            })
            .into_owned();
        let digit: &Regex = &self.digit;
        self.timestamp
            .replace_all(&marked, |captures: &Captures<'_, str>| {
                format!("<ts:{}>", digit.replace_all(&captures[0], "9"))
            })
            .into_owned()
    }
}

async fn database() -> (AsyncDatabaseManager, DatabaseConnection) {
    let manager =
        AsyncDatabaseManager::new("sqlite+aiosqlite:///:memory:", DatabaseOptions::default());
    manager.connect().await.expect("connects");
    let connection: DatabaseConnection = manager.connection().expect("connected");
    let schema: Schema = Schema::new(DbBackend::Sqlite);
    for statement in [
        schema.create_table_from_entity(conversation::Entity),
        schema.create_table_from_entity(participant::Entity),
        schema.create_table_from_entity(message::Entity),
        schema.create_table_from_entity(attachment::Entity),
        schema.create_table_from_entity(reaction::Entity),
    ] {
        connection.execute(&statement).await.expect("table");
    }
    for index in [
        conversation_indexes::<conversation::Entity>(),
        participant_indexes::<participant::Entity>(),
        message_indexes::<message::Entity>(),
        attachment_indexes::<attachment::Entity>(),
        reaction_indexes::<reaction::Entity>(),
    ]
    .concat()
    {
        connection.execute(&index).await.expect("index");
    }
    (manager, connection)
}

fn service(connection: &DatabaseConnection, broker: Option<&SseBroker>) -> Service {
    let service: Service = ChatService::new(
        BaseRepository::owned(connection.clone()),
        BaseRepository::owned(connection.clone()),
        BaseRepository::owned(connection.clone()),
    )
    .with_attachments(BaseRepository::owned(connection.clone()))
    .with_reactions(BaseRepository::owned(connection.clone()));
    match broker {
        Some(broker) => service.with_broker(broker.clone()),
        None => service,
    }
}

fn app(
    connection: &DatabaseConnection,
    broker: Option<SseBroker>,
    options: &ChatRouterOptions,
) -> Router {
    let connection: DatabaseConnection = connection.clone();
    let routes: Router = make_chat_router::<_, _, _, _, _, ()>(
        Arc::new(move || service(&connection, broker.as_ref())),
        Arc::new(|parts| {
            let user: Option<Result<Uuid, uuid::Error>> = parts
                .headers
                .get("x-user")
                .map(|value| value.to_str().unwrap_or_default().parse());
            Box::pin(async move {
                match user {
                    None => Err(UnauthorizedException::default().into()),
                    Some(parsed) => Ok(parsed.expect("the steps send valid ids")),
                }
            })
        }),
        options,
    );
    register_exception_handlers(routes, ExceptionHandlerOptions::default())
}

/// `text` with every `$name` replaced by the id saved under it.
fn resolve(text: &str, saved: &HashMap<String, String>) -> String {
    let mut names: Vec<&String> = saved.keys().collect();
    names.sort_by_key(|name| std::cmp::Reverse(name.len()));
    names.into_iter().fold(text.to_owned(), |text, name| {
        text.replace(&format!("${name}"), &saved[name])
    })
}

fn request(step: &Value, saved: &HashMap<String, String>) -> Request<Body> {
    let path: String = resolve(step["path"].as_str().expect("path"), saved);
    let mut builder = Request::builder()
        .method(step["method"].as_str().expect("method"))
        .uri(path);
    if let Some(user) = step["user"].as_str() {
        builder = builder.header("x-user", user);
    }
    let body: Body = if let Some(json) = step.get("json") {
        builder = builder.header("content-type", "application/json");
        Body::from(resolve(&json.to_string(), saved))
    } else if let Some(raw) = step["raw"].as_str() {
        builder = builder.header("content-type", "application/json");
        Body::from(raw.to_owned())
    } else {
        Body::empty()
    };
    builder.body(body).expect("request")
}

#[tokio::test]
async fn every_request_answers_as_python() {
    let (_manager, connection) = database().await;
    let app: Router = app(&connection, None, &ChatRouterOptions::default());
    let mut marker: Marker = Marker::new();
    let mut saved: HashMap<String, String> = HashMap::new();
    let steps: Vec<Value> = fixtures()["requests"].as_array().expect("requests").clone();
    assert_eq!(steps.len(), 64);
    for step in &steps {
        let response = app
            .clone()
            .oneshot(request(step, &saved))
            .await
            .expect("infallible");
        let status: StatusCode = response.status();
        let bytes: Bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        let text: &str = std::str::from_utf8(&bytes).expect("utf-8");
        if let Some(name) = step["save"].as_str() {
            let value: Value = serde_json::from_str(text).expect("JSON");
            saved.insert(
                name.to_owned(),
                value["id"].as_str().expect("id").to_owned(),
            );
        }
        let mut body: String = marker.mark(text);
        if step.get("raw").is_some() {
            body = body.replace(SERDE_REASON, PYTHON_REASON);
        }
        let expected: u64 = step["status"].as_u64().expect("status");
        assert_eq!(u64::from(status.as_u16()), expected, "{step}");
        assert_eq!(body, step["body"].as_str().expect("body"), "{step}");
    }
}

#[test]
fn the_frame_filters_match_python() {
    let recorded: Value = fixtures();
    let history_from: DateTime<Utc> =
        parse_utc(recorded["history_from"].as_str().expect("history_from")).expect("instant");
    let frames: &Vec<Value> = recorded["frames"].as_array().expect("frames");
    assert_eq!(frames.len(), 30);
    for case in frames {
        let frame: &str = case["frame"].as_str().expect("frame");
        assert_eq!(
            removed_user_id(frame).map_or(Value::Null, Value::String),
            case["removed"],
            "{frame}"
        );
        assert_eq!(
            scope_frame(frame, history_from).map_or(Value::Null, Value::String),
            case["scoped"],
            "{frame}"
        );
    }
}

/// One live stream: the next frame, or `None` once it ended.
struct Live {
    frames: axum::body::BodyDataStream,
}

impl Live {
    async fn open(app: &Router, conversation: &str, user: &str) -> Self {
        let response = app
            .clone()
            .oneshot(
                Request::get(format!("/api/chat/conversations/{conversation}/stream"))
                    .header("x-user", user)
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("infallible");
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()["content-type"],
            "text/event-stream; charset=utf-8"
        );
        Self {
            frames: response.into_body().into_data_stream(),
        }
    }

    async fn next(&mut self) -> Option<String> {
        tokio::time::timeout(Duration::from_secs(5), self.frames.next())
            .await
            .expect("a frame or the end in time")
            .map(|frame| String::from_utf8(frame.expect("frame").to_vec()).expect("utf-8"))
    }
}

/// The JSON payload of an SSE frame.
fn data(frame: &str) -> Value {
    let payload: String = frame
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .collect::<Vec<&str>>()
        .join("\n");
    serde_json::from_str(&payload).expect("JSON payload")
}

fn event(frame: &str) -> &str {
    frame
        .lines()
        .find_map(|line| line.strip_prefix("event: "))
        .expect("event line")
}

async fn call(app: &Router, method: &str, path: &str, user: &str, body: &Value) -> Value {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(format!("/api/chat{path}"))
                .header("x-user", user)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .expect("request"),
        )
        .await
        .expect("infallible");
    assert!(response.status().is_success(), "{method} {path}");
    let bytes: Bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    serde_json::from_slice(&bytes).expect("JSON")
}

fn quiet_broker() -> SseBroker {
    SseBroker::new(SseBrokerOptions {
        heartbeat_seconds: None,
        ..SseBrokerOptions::default()
    })
}

async fn group(app: &Router) -> String {
    let created: Value = call(
        app,
        "POST",
        "/conversations",
        ANA,
        &json!({"participant_ids": [BIA, CAIO], "title": "Equipe"}),
    )
    .await;
    created["id"].as_str().expect("id").to_owned()
}

#[tokio::test]
async fn the_stream_relays_until_the_member_is_removed() {
    let (_manager, connection) = database().await;
    let broker: SseBroker = quiet_broker();
    let app: Router = app(
        &connection,
        Some(broker.clone()),
        &ChatRouterOptions::default(),
    );
    let grp: String = group(&app).await;
    let mut caio: Live = Live::open(&app, &grp, CAIO).await;
    assert_eq!(broker.local_subscribers(&grp), 1);
    call(
        &app,
        "POST",
        &format!("/conversations/{grp}/messages"),
        ANA,
        &json!({"body": "oi"}),
    )
    .await;
    let frame: String = caio.next().await.expect("message");
    assert_eq!(event(&frame), "message");
    assert_eq!(data(&frame)["body"], "oi");
    let removed = app
        .clone()
        .oneshot(
            Request::delete(format!("/api/chat/conversations/{grp}/participants/{CAIO}"))
                .header("x-user", ANA)
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("infallible");
    assert_eq!(removed.status(), StatusCode::OK);
    let mut last: String = caio.next().await.expect("a frame");
    while event(&last) != "participant.removed" {
        last = caio.next().await.expect("the removal");
    }
    assert_eq!(data(&last)["user_id"], CAIO);
    assert_eq!(caio.next().await, None);
    drop(caio);
    assert_eq!(broker.local_subscribers(&grp), 0);
}

#[tokio::test]
async fn another_members_removal_keeps_the_stream_open() {
    let (_manager, connection) = database().await;
    let broker: SseBroker = quiet_broker();
    let app: Router = app(
        &connection,
        Some(broker.clone()),
        &ChatRouterOptions::default(),
    );
    let grp: String = group(&app).await;
    let mut bia: Live = Live::open(&app, &grp, BIA).await;
    service(&connection, Some(&broker))
        .remove_participant(
            grp.parse().expect("uuid"),
            ANA.parse().expect("uuid"),
            CAIO.parse().expect("uuid"),
        )
        .await
        .expect("removed");
    let mut seen: Vec<String> = Vec::new();
    call(
        &app,
        "POST",
        &format!("/conversations/{grp}/messages"),
        ANA,
        &json!({"body": "segue"}),
    )
    .await;
    loop {
        let frame: String = bia.next().await.expect("open");
        seen.push(event(&frame).to_owned());
        if event(&frame) == "message" && data(&frame)["body"] == "segue" {
            break;
        }
    }
    assert!(seen.contains(&"participant.removed".to_owned()), "{seen:?}");
}

#[tokio::test]
async fn the_recheck_closes_a_membership_ended_elsewhere() {
    let (_manager, connection) = database().await;
    let broker: SseBroker = quiet_broker();
    let options: ChatRouterOptions = ChatRouterOptions {
        membership_recheck_seconds: Some(0.0),
        ..ChatRouterOptions::default()
    };
    let app: Router = app(&connection, Some(broker.clone()), &options);
    let grp: String = group(&app).await;
    let mut caio: Live = Live::open(&app, &grp, CAIO).await;
    service(&connection, None)
        .remove_participant(
            grp.parse().expect("uuid"),
            ANA.parse().expect("uuid"),
            CAIO.parse().expect("uuid"),
        )
        .await
        .expect("removed without an event");
    call(
        &app,
        "POST",
        &format!("/conversations/{grp}/messages"),
        ANA,
        &json!({"body": "oi"}),
    )
    .await;
    assert_eq!(caio.next().await, None);
}

#[tokio::test]
async fn without_the_recheck_the_stream_stays_open() {
    let (_manager, connection) = database().await;
    let broker: SseBroker = quiet_broker();
    let options: ChatRouterOptions = ChatRouterOptions {
        membership_recheck_seconds: None,
        ..ChatRouterOptions::default()
    };
    let app: Router = app(&connection, Some(broker.clone()), &options);
    let grp: String = group(&app).await;
    let mut caio: Live = Live::open(&app, &grp, CAIO).await;
    service(&connection, None)
        .remove_participant(
            grp.parse().expect("uuid"),
            ANA.parse().expect("uuid"),
            CAIO.parse().expect("uuid"),
        )
        .await
        .expect("removed without an event");
    call(
        &app,
        "POST",
        &format!("/conversations/{grp}/messages"),
        ANA,
        &json!({"body": "oi"}),
    )
    .await;
    let frame: String = caio.next().await.expect("still open");
    assert_eq!(event(&frame), "message");
}

#[tokio::test]
async fn a_late_member_sees_only_their_history_window() {
    let (_manager, connection) = database().await;
    let broker: SseBroker = quiet_broker();
    let app: Router = app(
        &connection,
        Some(broker.clone()),
        &ChatRouterOptions::default(),
    );
    let grp: String = group(&app).await;
    let old: Value = call(
        &app,
        "POST",
        &format!("/conversations/{grp}/messages"),
        ANA,
        &json!({"body": "antiga"}),
    )
    .await;
    let old_id: &str = old["id"].as_str().expect("id");
    tokio::time::sleep(Duration::from_millis(5)).await;
    call(
        &app,
        "POST",
        &format!("/conversations/{grp}/participants"),
        ANA,
        &json!({"participant_ids": [DUDA]}),
    )
    .await;
    let mut duda: Live = Live::open(&app, &grp, DUDA).await;
    call(
        &app,
        "PATCH",
        &format!("/messages/{old_id}"),
        ANA,
        &json!({"body": "editada"}),
    )
    .await;
    call(
        &app,
        "POST",
        &format!("/conversations/{grp}/messages"),
        BIA,
        &json!({"body": "nova", "reply_to_id": old_id}),
    )
    .await;
    let frame: String = duda.next().await.expect("the reply");
    assert_eq!(event(&frame), "message");
    let payload: Value = data(&frame);
    assert_eq!(payload["body"], "nova");
    assert_eq!(payload["reply_to"]["id"], old_id);
    assert_eq!(payload["reply_to"]["excerpt"], "");
}
