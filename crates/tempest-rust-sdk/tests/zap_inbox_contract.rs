//! Contract of the zap-api inbox and its two routers with the Python SDK,
//! recorded by `scripts/python_zap_inbox_fixtures.py`.
#![cfg(all(feature = "http", feature = "api", feature = "sqlite"))]

#[path = "http/fake_http.rs"]
mod fake_http;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::http::Request;
use sea_orm::sea_query::Index;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait,
    Iterable, QueryFilter, QueryOrder, Schema, Set,
};
use serde_json::{Value, json};
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::db::{
    AsyncDatabaseManager, BaseRepository, DatabaseOptions, RepositorySignalEnum, SignalInstance,
    WhereOptions, connect,
};
use tempest_rust_sdk::exceptions::ZapSendFailedException;
use tempest_rust_sdk::integrations::messaging::zap::*;
use tempest_rust_sdk::{AppError, ConflictException, ValidateError};
use tower::ServiceExt;
use uuid::Uuid;

use fake_http::FakeHttp;

mod message {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ZapMessageModel", zap_inbound_message)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "contract_zap_messages")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod delivery {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ZapDeliveryModel", zap_delivery)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "contract_zap_deliveries")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

type Inbox = ZapInbox<'static, message::Entity, delivery::Entity>;

fn fixtures() -> Value {
    serde_json::from_str(include_str!("fixtures/zap_inbox.json")).expect("fixture")
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().expect(key)
}

fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value[key].as_array().expect(key)
}

async fn setup_db() -> DatabaseConnection {
    let dir = std::env::temp_dir().join(format!("tempest-zap-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let url: String = format!(
        "sqlite+aiosqlite:///{}",
        dir.join("zap.db").to_string_lossy()
    );
    let manager = AsyncDatabaseManager::new(&url, DatabaseOptions::default());
    manager.connect().await.expect("connects");
    let db: DatabaseConnection = manager.connection().expect("connection");
    let schema: Schema = Schema::new(DbBackend::Sqlite);
    db.execute(&schema.create_table_from_entity(message::Entity))
        .await
        .expect("messages");
    db.execute(&schema.create_table_from_entity(delivery::Entity))
        .await
        .expect("deliveries");
    db
}

fn client_at(port: u16) -> ZapClient {
    ZapClient::new(
        zap_http_client(
            &format!("http://127.0.0.1:{port}"),
            "fixture-api-key",
            ZapHttpClientOptions::default(),
        )
        .expect("client"),
    )
}

fn inbox(db: &DatabaseConnection, port: u16) -> Inbox {
    ZapInbox::new(
        BaseRepository::owned(db.clone()),
        BaseRepository::owned(db.clone()),
        client_at(port),
    )
}

/// Both tables as the response schemas write them, without the columns that
/// differ on every run.
async fn rows(db: &DatabaseConnection) -> Value {
    let strip = |value: Value| -> Value {
        let mut value: Value = value;
        let row = value.as_object_mut().expect("row");
        for key in ["id", "created_at", "updated_at"] {
            assert!(row.remove(key).is_some(), "{key}");
        }
        value
    };
    let messages: Vec<message::Model> = message::Entity::find()
        .order_by_asc(message::Column::MessageId)
        .all(db)
        .await
        .expect("messages");
    let deliveries: Vec<delivery::Model> = delivery::Entity::find()
        .order_by_asc(delivery::Column::OutboundId)
        .all(db)
        .await
        .expect("deliveries");
    json!({
        "messages": messages
            .iter()
            .map(|row| {
                let schema = ZapInboundMessageResponseSchema::from_model::<message::Entity>(row);
                strip(json!(schema.expect("schema")))
            })
            .collect::<Vec<Value>>(),
        "deliveries": deliveries
            .iter()
            .map(|row| {
                let schema = ZapDeliveryResponseSchema::from_model::<delivery::Entity>(row);
                strip(json!(schema.expect("schema")))
            })
            .collect::<Vec<Value>>(),
    })
}

fn client_outcome(error: ZapClientError) -> Value {
    match error {
        ZapClientError::Status(response) => json!({ "status": response.status }),
        ZapClientError::InvalidBody(ValidateError::Fields(errors)) => json!({
            "invalid": errors.iter().map(|error| error.error_type.clone()).collect::<Vec<_>>()
        }),
        other => panic!("unexpected {other:?}"),
    }
}

fn outcome(result: Result<Value, ZapInboxError>) -> Value {
    match result {
        Ok(value) => json!({ "ok": value }),
        Err(ZapInboxError::Invalid(message)) => json!({ "value_error": message }),
        Err(ZapInboxError::Client(error)) => client_outcome(error),
        Err(ZapInboxError::App(error)) => json!({
            "app_error": {
                "status": error.status_code,
                "code": error.code,
                "message": error.message,
                "details": error.details,
            }
        }),
        Err(other) => panic!("unexpected {other:?}"),
    }
}

async fn run_step(inbox: &Inbox, step: &Value) -> Value {
    match text(step, "op") {
        "claim" => {
            let body: ZapInboundMessage =
                serde_json::from_value(step["body"].clone()).expect("message");
            outcome(Ok(json!(inbox.claim(&body).await.expect("claims"))))
        }
        "track" => {
            let body: ZapStatusCallback =
                serde_json::from_value(step["body"].clone()).expect("callback");
            outcome(Ok(json!(inbox.track(&body).await.expect("tracks"))))
        }
        "send_text" => outcome(
            inbox
                .send_text(
                    text(step, "to"),
                    text(step, "text"),
                    text(step, "key"),
                    ZapSendTextOptions::default(),
                )
                .await
                .map(|accepted| json!(accepted)),
        ),
        "send_reply" => outcome(
            inbox
                .send_reply(
                    text(step, "chat_key"),
                    text(step, "message_id"),
                    text(step, "text"),
                    step["key_prefix"]
                        .as_str()
                        .unwrap_or(DEFAULT_REPLY_KEY_PREFIX),
                )
                .await
                .map(|accepted| json!(accepted)),
        ),
        _ => outcome(
            inbox
                .get_message_media(text(step, "message_id"))
                .await
                .map(|bytes| json!({ "bytes": String::from_utf8_lossy(&bytes) }))
                .map_err(ZapInboxError::Client),
        ),
    }
}

#[tokio::test]
async fn the_inbox_matches_python_step_by_step() {
    let db: DatabaseConnection = setup_db().await;
    for step in list(&fixtures(), "inbox") {
        let path: String = match step["message_id"].as_str() {
            Some(id) if text(step, "op") == "get_message_media" => format!("/message/{id}/media"),
            _ => "/message/send-text".to_owned(),
        };
        let script: Value = match step.get("reply") {
            Some(reply) => json!({ path: [reply] }),
            None => json!({}),
        };
        let server: FakeHttp = FakeHttp::start(&script).await;
        assert_eq!(
            run_step(&inbox(&db, server.port), step).await,
            step["outcome"],
            "{step}"
        );
        assert_eq!(server.requests(), step["requests"], "{step}");
        assert_eq!(rows(&db).await, step["rows"], "{step}");
    }
}

#[test]
fn the_tables_have_the_python_columns() {
    fn columns<E: EntityTrait>(base: &[&str]) -> Vec<Value> {
        let schema: Schema = Schema::new(DbBackend::Sqlite);
        let indexed: Vec<String> = schema
            .create_index_from_entity(E::default())
            .iter()
            .map(|index| index.to_string(sea_orm::sea_query::SqliteQueryBuilder))
            .collect();
        E::Column::iter()
            .filter(|column| !base.contains(&sea_orm::IdenStatic::as_str(column)))
            .map(|column| {
                let name: &str = sea_orm::IdenStatic::as_str(&column);
                let def = column.def();
                let kind: String = match def.get_column_type() {
                    sea_orm::ColumnType::String(sea_orm::sea_query::StringLen::N(size)) => {
                        format!("VARCHAR({size})")
                    }
                    sea_orm::ColumnType::Text => "TEXT".to_owned(),
                    other => panic!("unexpected {other:?}"),
                };
                json!({
                    "name": name,
                    "type": kind,
                    "nullable": def.is_null(),
                    "unique": def.is_unique(),
                    "index": indexed.iter().any(|sql| sql.contains(&format!("(\"{name}\")"))),
                })
            })
            .collect()
    }
    let base: [&str; 4] = ["id", "is_active", "created_at", "updated_at"];
    let data: Value = fixtures();
    let by_name = |columns: &[Value]| -> Vec<Value> {
        let mut sorted: Vec<Value> = columns.to_vec();
        sorted.sort_by_key(|column| text(column, "name").to_owned());
        sorted
    };
    assert_eq!(
        by_name(&columns::<message::Entity>(&base)),
        by_name(list(&data["columns"], "_ZapMessageModel"))
    );
    assert_eq!(
        by_name(&columns::<delivery::Entity>(&base)),
        by_name(list(&data["columns"], "_ZapDeliveryModel"))
    );
}

type Calls = Arc<Mutex<Vec<String>>>;

fn webhook_options(calls: &Calls) -> ZapWebhookRouterOptions {
    let inbound: Calls = Arc::clone(calls);
    let status: Calls = Arc::clone(calls);
    ZapWebhookRouterOptions {
        on_inbound: Some(Arc::new(move |message: ZapInboundMessage| {
            let calls: Calls = Arc::clone(&inbound);
            Box::pin(async move {
                calls
                    .lock()
                    .expect("lock")
                    .push(format!("inbound {}", message.message_id));
                match message.text.as_deref() {
                    Some("explode") => Err(AppError::default()),
                    Some("conflito") => Err(ConflictException {
                        message: Some("já respondida".to_owned()),
                        ..ConflictException::default()
                    }
                    .into()),
                    _ => Ok(()),
                }
            })
        })),
        on_status: Some(Arc::new(move |callback: ZapStatusCallback| {
            let calls: Calls = Arc::clone(&status);
            Box::pin(async move {
                calls
                    .lock()
                    .expect("lock")
                    .push(format!("status {} {}", callback.id, callback.status));
                Ok(())
            })
        })),
        ..ZapWebhookRouterOptions::default()
    }
}

fn reply_handler(calls: &Calls) -> ZapInboxReplyHandler<message::Entity, delivery::Entity> {
    let calls: Calls = Arc::clone(calls);
    Arc::new(move |message: ZapInboundMessage, inbox: Inbox| {
        let calls: Calls = Arc::clone(&calls);
        Box::pin(async move {
            let filters = json!({ "message_id": message.message_id });
            let stored: bool = inbox
                .messages
                .exists(
                    filters.as_object().expect("filters"),
                    WhereOptions::default(),
                )
                .await?;
            let stored: &str = if stored { "True" } else { "False" };
            calls
                .lock()
                .expect("lock")
                .push(format!("reply {} {stored}", message.message_id));
            if message.text.as_deref() == Some("explode") {
                return Err(AppError::default());
            }
            Ok(())
        })
    })
}

async fn wait_for(calls: &Calls, count: usize) -> Vec<String> {
    for _ in 0..200 {
        if calls.lock().expect("lock").len() >= count {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    std::mem::take(&mut calls.lock().expect("lock"))
}

#[tokio::test]
async fn both_routers_match_python() {
    let data: Value = fixtures();
    let db: DatabaseConnection = setup_db().await;
    let calls: Calls = Calls::default();
    let verification = || ZapWebhookVerification::new(text(&data, "secret")).expect("secret");
    let app: Router = register_exception_handlers(
        Router::new()
            .merge(make_zap_webhook_router(
                verification(),
                webhook_options(&calls),
            ))
            .merge(make_zap_webhook_router(
                verification(),
                ZapWebhookRouterOptions {
                    path: "/webhooks/idle".to_owned(),
                    ..ZapWebhookRouterOptions::default()
                },
            ))
            .merge(make_zap_inbox_router(
                db,
                client_at(9),
                verification(),
                ZapInboxRouterOptions {
                    on_reply: Some(reply_handler(&calls)),
                    path: "/webhooks/inbox".to_owned(),
                    ..ZapInboxRouterOptions::default()
                },
            )),
        ExceptionHandlerOptions::default(),
    );
    for case in list(&data, "routers") {
        let mut request = Request::post(text(case, "path"));
        for (name, value) in case["headers"].as_object().expect("headers") {
            request = request.header(name, value.as_str().expect("header"));
        }
        let response = app
            .clone()
            .oneshot(
                request
                    .body(Body::from(text(case, "body").to_owned()))
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(json!(response.status().as_u16()), case["status"], "{case}");
        let bytes: Bytes = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        assert_eq!(
            String::from_utf8_lossy(&bytes),
            text(case, "response"),
            "{case}"
        );
        let expected: &[Value] = list(case, "calls");
        assert_eq!(
            json!(wait_for(&calls, expected.len()).await),
            case["calls"],
            "{case}"
        );
    }
}

fn callback(id: &str, status: AcceptedResponseStatus, error: Option<&str>) -> ZapStatusCallback {
    serde_json::from_value(json!({
        "event": format!("message.{status}"),
        "id": id,
        "consumer": "svc",
        "to": "5583999990000",
        "kind": "text",
        "status": status,
        "error": error,
        "timestamp": "2026-01-02T03:04:05Z",
    }))
    .expect("callback")
}

async fn stored(db: &DatabaseConnection, id: &str) -> delivery::Model {
    delivery::Entity::find()
        .filter(delivery::Column::OutboundId.eq(id))
        .one(db)
        .await
        .expect("query")
        .expect("row")
}

/// A `read` lands between the read and the write of a `delivered`: the
/// handler of the `delivered`'s `pre_save` moves the row, once.
#[tokio::test]
async fn a_status_that_loses_the_race_never_steps_back() {
    let db: DatabaseConnection = setup_db().await;
    let inbox: Inbox = inbox(&db, 9);
    inbox
        .track(&callback("race", AcceptedResponseStatus::Sent, None))
        .await
        .expect("sent");
    let other: DatabaseConnection = db.clone();
    connect::<delivery::Entity>(
        RepositorySignalEnum::PreSave,
        Arc::new(move |instance: SignalInstance<delivery::Entity>| {
            let other: DatabaseConnection = other.clone();
            Box::pin(async move {
                if let SignalInstance::Unsaved(active) = instance
                    && active.outbound_id.as_ref() == "race"
                    && active.status.as_ref() == "delivered"
                {
                    delivery::ActiveModel {
                        id: active.id.clone(),
                        status: Set("read".to_owned()),
                        ..<delivery::ActiveModel as Default>::default()
                    }
                    .update(&other)
                    .await?;
                }
                Ok(())
            })
        }),
    );
    let outcome: ZapStatusOutcomeEnum = inbox
        .track(&callback("race", AcceptedResponseStatus::Delivered, None))
        .await
        .expect("delivered");
    assert_eq!(outcome, ZapStatusOutcomeEnum::Stale);
    assert_eq!(stored(&db, "race").await.status, "read");
}

#[tokio::test]
async fn an_advance_touches_updated_at_and_keeps_the_rest() {
    let db: DatabaseConnection = setup_db().await;
    let inbox: Inbox = inbox(&db, 9);
    let sent = callback("touch", AcceptedResponseStatus::Sent, None);
    inbox.track(&sent).await.expect("sent");
    let before: delivery::Model = stored(&db, "touch").await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    let failed = callback("touch", AcceptedResponseStatus::Failed, Some("offline"));
    inbox.track(&failed).await.expect("failed");
    let after: delivery::Model = stored(&db, "touch").await;
    assert!(after.updated_at > before.updated_at);
    assert_eq!(after.error.as_deref(), Some("offline"));
    assert_eq!(
        (after.id, after.created_at, after.chat_key),
        (before.id, before.created_at, before.chat_key)
    );
}

#[tokio::test]
async fn an_unknown_stored_status_is_a_500() {
    let db: DatabaseConnection = setup_db().await;
    delivery::ActiveModel {
        outbound_id: Set("odd".to_owned()),
        chat_key: Set("1".to_owned()),
        status: Set("teleported".to_owned()),
        ..<delivery::ActiveModel as Default>::default()
    }
    .insert(&db)
    .await
    .expect("row");
    let error: AppError = inbox(&db, 9)
        .track(&callback("odd", AcceptedResponseStatus::Read, None))
        .await
        .expect_err("refused");
    assert_eq!(error.status_code, 500);
}

/// A conflict on a constraint that is not the claim is not a duplicate.
#[tokio::test]
async fn a_conflict_that_is_not_the_claim_propagates() {
    let db: DatabaseConnection = setup_db().await;
    let unique = Index::create()
        .name("uq_push_name")
        .table(message::Entity)
        .col(message::Column::PushName)
        .unique()
        .to_owned();
    db.execute(&unique).await.expect("index");
    let inbox: Inbox = inbox(&db, 9);
    let body = |id: &str| -> ZapInboundMessage {
        serde_json::from_value(json!({
            "event": "message.received",
            "messageId": id,
            "from": "5583999990000@s.whatsapp.net",
            "pushName": "Ana",
            "timestamp": "2026-01-02T03:04:05Z",
        }))
        .expect("message")
    };
    let first: ZapInboundOutcomeEnum = inbox.claim(&body("a")).await.expect("stored");
    assert_eq!(first, ZapInboundOutcomeEnum::Stored);
    let error: AppError = inbox.claim(&body("b")).await.expect_err("conflict");
    assert_eq!(error.status_code, 409);
}

#[tokio::test]
async fn accepted_servers_decide_what_is_stored() {
    let db: DatabaseConnection = setup_db().await;
    let inbox: Inbox = inbox(&db, 9).with_accepted_servers(vec![ZapJidServerEnum::Group]);
    let claim = async |from: &str| {
        let body: ZapInboundMessage = serde_json::from_value(json!({
            "event": "message.received",
            "messageId": from,
            "from": from,
            "timestamp": "2026-01-02T03:04:05Z",
        }))
        .expect("message");
        inbox.claim(&body).await.expect("claims")
    };
    assert_eq!(claim("1-2@g.us").await, ZapInboundOutcomeEnum::Stored);
    assert_eq!(claim("1@lid").await, ZapInboundOutcomeEnum::Skipped);
}

#[test]
fn inbox_errors_become_envelopes() {
    let refused: AppError = ZapInboxError::from(AppError::from(ZapSendFailedException {
        idempotency_key: "k".to_owned(),
    }))
    .into();
    assert_eq!(
        (refused.status_code, refused.code.as_str()),
        (502, "ZAP_SEND_FAILED")
    );
    let hidden: AppError = ZapInboxError::Invalid("detail".to_owned()).into();
    assert_eq!(hidden, AppError::default());
}
