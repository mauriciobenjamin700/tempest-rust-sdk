//! Contract test: `ChatService` against `tests/fixtures/chat.json`, which
//! `scripts/python_chat_fixtures.py` records from the Python SDK.
//!
//! The same calls run in order over SQLite on both sides; each one must
//! return the same JSON (or the same error) and publish the same SSE
//! events. Generated ids become `<id:N>` and timestamps `<ts:SHAPE>` on
//! both sides.

#![cfg(all(feature = "sqlite", feature = "sse"))]

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use fancy_regex::{Captures, Regex};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, IdenStatic, Iterable, Schema};
use serde::Serialize;
use serde_json::{Map, Value, json};
use tempest_rust_sdk::chat::ConversationKindEnum;
use tempest_rust_sdk::chat::{
    ChatMessageLike, ChatService, ListMessagesOptions, MessageCreateSchema, MessageKindEnum,
    NewAttachment, ParticipantPreferencesSchema, ParticipantRoleEnum, StartConversationOptions,
    attachment_indexes, conversation_indexes, message_indexes, participant_indexes,
    reaction_indexes,
};
use tempest_rust_sdk::core::{BoxError, BoxFuture};
use tempest_rust_sdk::db::repository::{BaseRepository, GetOptions};
use tempest_rust_sdk::db::{AsyncDatabaseManager, DatabaseOptions};
use tempest_rust_sdk::exceptions::AppError;
use tempest_rust_sdk::sse::{PubSubMessage, SseBroker, SseBrokerOptions, SsePubSub};
use tokio::sync::mpsc;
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

type Service<'c> = ChatService<
    'c,
    conversation::Entity,
    participant::Entity,
    message::Entity,
    attachment::Entity,
    reaction::Entity,
>;

const FIXTURES: &str = include_str!("fixtures/chat.json");

const KNOWN: [&str; 6] = [
    "00000000-0000-4000-8000-0000000000a1",
    "00000000-0000-4000-8000-0000000000b2",
    "00000000-0000-4000-8000-0000000000c3",
    "00000000-0000-4000-8000-0000000000d4",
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

    fn mark(&mut self, value: &Value) -> Value {
        let text: String = serde_json::to_string(value).expect("serializes");
        let ids: &mut HashMap<String, String> = &mut self.ids;
        let marked: String = self
            .uuid
            .replace_all(&text, |captures: &Captures<'_, str>| {
                let value: &str = &captures[0];
                if KNOWN.contains(&value) {
                    return value.to_owned();
                }
                let next: String = format!("<id:{}>", ids.len() + 1);
                ids.entry(value.to_owned()).or_insert(next).clone()
            })
            .into_owned();
        let digit: &Regex = &self.digit;
        let marked: String = self
            .timestamp
            .replace_all(&marked, |captures: &Captures<'_, str>| {
                format!("<ts:{}>", digit.replace_all(&captures[0], "9"))
            })
            .into_owned();
        serde_json::from_str(&marked).expect("marked JSON")
    }
}

/// A bus that keeps every envelope the broker publishes.
#[derive(Default)]
struct Recorder {
    published: Mutex<Vec<(String, String)>>,
}

impl SsePubSub for Recorder {
    fn publish(
        &self,
        channel: String,
        message: String,
    ) -> BoxFuture<'static, Result<(), BoxError>> {
        self.published
            .lock()
            .expect("lock")
            .push((channel, message));
        Box::pin(async { Ok(()) })
    }

    fn psubscribe(
        &self,
        _pattern: String,
    ) -> BoxFuture<'static, Result<mpsc::UnboundedReceiver<PubSubMessage>, BoxError>> {
        Box::pin(async {
            let (_sender, receiver) = mpsc::unbounded_channel();
            Ok(receiver)
        })
    }
}

impl Recorder {
    /// The events published since the last call, as Python's fake broker
    /// keeps them: `[channel, event, data]`.
    fn drain(&self, prefix: &str) -> Value {
        let published: Vec<(String, String)> =
            std::mem::take(&mut *self.published.lock().expect("lock"));
        Value::Array(
            published
                .into_iter()
                .map(|(channel, message)| {
                    let envelope: Value = serde_json::from_str(&message).expect("envelope");
                    let channel: &str = channel
                        .strip_prefix(&format!("{prefix}:"))
                        .expect("prefixed channel");
                    json!([channel, envelope["event"], envelope["data"]])
                })
                .collect(),
        )
    }
}

/// The message fields `receipt_counts` reads.
struct Sent {
    conversation_id: Uuid,
    sender_id: Uuid,
    created_at: DateTime<Utc>,
}

impl ChatMessageLike for Sent {
    fn conversation_id(&self) -> Uuid {
        self.conversation_id
    }

    fn sender_id(&self) -> Uuid {
        self.sender_id
    }

    fn created_at(&self) -> DateTime<Utc> {
        self.created_at
    }
}

async fn database() -> (AsyncDatabaseManager, DatabaseConnection) {
    let manager =
        AsyncDatabaseManager::new("sqlite+aiosqlite:///:memory:", DatabaseOptions::default());
    manager.connect().await.expect("connects");
    let connection: DatabaseConnection = manager.connection().expect("connected");
    let schema: Schema = Schema::new(DbBackend::Sqlite);
    connection
        .execute(&schema.create_table_from_entity(conversation::Entity))
        .await
        .expect("conversations");
    connection
        .execute(&schema.create_table_from_entity(participant::Entity))
        .await
        .expect("participants");
    connection
        .execute(&schema.create_table_from_entity(message::Entity))
        .await
        .expect("messages");
    connection
        .execute(&schema.create_table_from_entity(attachment::Entity))
        .await
        .expect("attachments");
    connection
        .execute(&schema.create_table_from_entity(reaction::Entity))
        .await
        .expect("reactions");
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

fn uuid(value: &Value) -> Uuid {
    Uuid::parse_str(value.as_str().expect("id text")).expect("uuid")
}

fn uuids(value: &Value) -> Vec<Uuid> {
    value.as_array().expect("ids").iter().map(uuid).collect()
}

/// `value` with each `$name` replaced by the id saved under it.
fn resolve(value: &Value, saved: &HashMap<String, String>) -> Value {
    match value {
        Value::String(text) if text.starts_with('$') => json!(saved[&text[1..]]),
        Value::Array(items) => {
            Value::Array(items.iter().map(|item| resolve(item, saved)).collect())
        }
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, item)| (key.clone(), resolve(item, saved)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn text(step: &Value, key: &str) -> Option<String> {
    step.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn to_json(value: &impl Serialize) -> Value {
    serde_json::to_value(value).expect("serializes")
}

fn message_data(data: &Value) -> MessageCreateSchema {
    MessageCreateSchema {
        body: text(data, "body").unwrap_or_default(),
        kind: text(data, "kind").map_or(MessageKindEnum::Text, |kind| {
            MessageKindEnum::from_value(&kind).expect("kind")
        }),
        client_id: text(data, "client_id"),
        reply_to_id: data.get("reply_to_id").map(uuid),
        attachment_ids: data.get("attachment_ids").map(uuids).unwrap_or_default(),
        payload: data.get("payload").and_then(Value::as_object).cloned(),
    }
}

fn attachment_data(data: &Value) -> NewAttachment {
    let mut attachment: NewAttachment = NewAttachment::new(text(data, "storage_key").expect("key"));
    let number = |key: &str| {
        data.get(key)
            .and_then(Value::as_i64)
            .map(|value| i32::try_from(value).expect("i32"))
    };
    if let Some(filename) = text(data, "filename") {
        attachment.filename = filename;
    }
    if let Some(mime_type) = text(data, "mime_type") {
        attachment.mime_type = mime_type;
    }
    attachment.size_bytes = number("size_bytes").unwrap_or(0);
    attachment.thumbnail_key = text(data, "thumbnail_key");
    attachment.width = number("width");
    attachment.height = number("height");
    attachment.duration_ms = number("duration_ms");
    attachment.waveform = data.get("waveform").map(|items| {
        items
            .as_array()
            .expect("waveform")
            .iter()
            .map(|item| item.as_i64().expect("bucket"))
            .collect()
    });
    attachment
}

/// Run one resolved step.
async fn invoke(
    service: &Service<'_>,
    connection: &DatabaseConnection,
    step: &Value,
) -> Result<Value, AppError> {
    let user = || uuid(&step["user"]);
    let conversation = || uuid(&step["conversation"]);
    let message = || uuid(&step["message"]);
    let flag = |key: &str| step.get(key).and_then(Value::as_bool);
    match step["call"].as_str().expect("call") {
        "start" => {
            let options: StartConversationOptions = StartConversationOptions {
                kind: text(step, "kind")
                    .map(|kind| ConversationKindEnum::from_value(&kind).expect("kind")),
                title: text(step, "title"),
                description: text(step, "description"),
            };
            Ok(to_json(
                &service
                    .start_conversation(user(), &uuids(&step["with"]), options)
                    .await?,
            ))
        }
        "post" => Ok(to_json(
            &service
                .post_message(conversation(), user(), message_data(&step["data"]))
                .await?,
        )),
        "attach" => Ok(to_json(
            &service
                .add_attachment(user(), attachment_data(&step["attachment"]))
                .await?,
        )),
        "edit" => Ok(to_json(
            &service
                .edit_message(message(), user(), &text(step, "body").expect("body"))
                .await?,
        )),
        "revoke" => Ok(to_json(&service.revoke_message(message(), user()).await?)),
        "react" => Ok(to_json(
            &service
                .react(message(), user(), &text(step, "emoji").expect("emoji"))
                .await?,
        )),
        "unreact" => Ok(to_json(&service.unreact(message(), user()).await?)),
        "forward" => Ok(to_json(
            &service
                .forward(message(), user(), &uuids(&step["to"]))
                .await?,
        )),
        "read" => Ok(to_json(
            &service
                .mark_read(conversation(), user(), step.get("message").map(uuid))
                .await?,
        )),
        "delivered" => Ok(to_json(
            &service.mark_delivered(conversation(), user()).await?,
        )),
        "receipts" => {
            let row: message::Model = BaseRepository::<message::Entity>::new(connection)
                .get_by_id(message(), GetOptions::default())
                .await?;
            let sent: Sent = Sent {
                conversation_id: row.conversation_id,
                sender_id: row.sender_id,
                created_at: row.created_at,
            };
            Ok(to_json(&service.receipt_counts(&sent).await?))
        }
        "messages" => {
            let defaults: ListMessagesOptions = ListMessagesOptions::default();
            let options: ListMessagesOptions = ListMessagesOptions {
                user_id: step.get("user").map(uuid),
                page: step
                    .get("page")
                    .and_then(Value::as_i64)
                    .unwrap_or(defaults.page),
                page_size: step
                    .get("page_size")
                    .and_then(Value::as_i64)
                    .unwrap_or(defaults.page_size),
                ascending: flag("ascending").unwrap_or(defaults.ascending),
                with_receipts: flag("with_receipts").unwrap_or(defaults.with_receipts),
            };
            Ok(to_json(
                &service.list_messages(conversation(), options).await?,
            ))
        }
        _ => invoke_members(service, step).await,
    }
}

/// Run one resolved step about members, roles and conversation views.
async fn invoke_members(service: &Service<'_>, step: &Value) -> Result<Value, AppError> {
    let user = || uuid(&step["user"]);
    let conversation = || uuid(&step["conversation"]);
    let flag = |key: &str| step.get(key).and_then(Value::as_bool);
    match step["call"].as_str().expect("call") {
        "add" => Ok(to_json(
            &service
                .add_participants(
                    conversation(),
                    user(),
                    &uuids(&step["users"]),
                    flag("share_history").unwrap_or(false),
                )
                .await?,
        )),
        "role" => {
            let role: ParticipantRoleEnum =
                ParticipantRoleEnum::from_value(step["role"].as_str().expect("role"))
                    .expect("role");
            Ok(to_json(
                &service
                    .set_role(conversation(), user(), uuid(&step["target"]), role)
                    .await?,
            ))
        }
        "remove" => Ok(to_json(
            &service
                .remove_participant(conversation(), user(), uuid(&step["target"]))
                .await?,
        )),
        "leave" => Ok(to_json(&service.leave(conversation(), user()).await?)),
        "update" => Ok(to_json(
            &service
                .update_conversation(
                    conversation(),
                    user(),
                    text(step, "title").as_deref(),
                    text(step, "description").as_deref(),
                )
                .await?,
        )),
        "prefs" => {
            let preferences: ParticipantPreferencesSchema = ParticipantPreferencesSchema {
                is_pinned: flag("is_pinned"),
                is_archived: flag("is_archived"),
                muted_until: text(step, "muted_until").map(|muted| {
                    DateTime::parse_from_rfc3339(&muted)
                        .expect("time")
                        .with_timezone(&Utc)
                }),
            };
            Ok(to_json(
                &service
                    .set_preferences(conversation(), user(), preferences)
                    .await?,
            ))
        }
        "conversations" => Ok(to_json(
            &service
                .list_conversations(user(), flag("include_archived").unwrap_or(false))
                .await?,
        )),
        "is_participant" => Ok(json!(service.is_participant(conversation(), user()).await?)),
        "get" => Ok(to_json(&service.get_conversation(conversation()).await?)),
        other => panic!("unknown call {other}"),
    }
}

fn error_json(error: &AppError) -> Value {
    json!({
        "status": error.status_code,
        "code": error.code,
        "message": error.message,
        "field": error.field,
        "details": Value::Object(error.details.clone().into_iter().collect::<Map<String, Value>>()),
    })
}

#[tokio::test]
async fn every_call_matches_python() {
    let recorded: Value = fixtures();
    let (_manager, connection) = database().await;
    let bus: Arc<Recorder> = Arc::new(Recorder::default());
    let options: SseBrokerOptions = SseBrokerOptions {
        pubsub: Some(bus.clone()),
        ..SseBrokerOptions::default()
    };
    let prefix: String = options.channel_prefix.clone();
    let broker: SseBroker = SseBroker::new(options);
    let mut marker: Marker = Marker::new();
    let mut saved: HashMap<String, String> = HashMap::new();
    let steps: &Vec<Value> = recorded["steps"].as_array().expect("steps");
    for (index, expected) in steps.iter().enumerate() {
        let step: Value = resolve(expected, &saved);
        let bare: bool = step.get("bare").and_then(Value::as_bool).unwrap_or(false);
        let mut service: Service<'_> = ChatService::new(
            BaseRepository::new(&connection),
            BaseRepository::new(&connection),
            BaseRepository::new(&connection),
        );
        if !bare {
            service = service
                .with_attachments(BaseRepository::new(&connection))
                .with_reactions(BaseRepository::new(&connection))
                .with_broker(broker.clone());
        }
        match invoke(&service, &connection, &step).await {
            Ok(result) => {
                if let Some(name) = expected.get("save").and_then(Value::as_str) {
                    let target: &Value = result.get(0).unwrap_or(&result);
                    let id: String = target["id"].as_str().expect("saved id").to_owned();
                    saved.insert(name.to_owned(), id);
                }
                assert_eq!(
                    marker.mark(&result),
                    expected["result"],
                    "step {index}: {step}"
                );
            }
            Err(error) => assert_eq!(
                marker.mark(&error_json(&error)),
                expected["error"],
                "step {index}: {step}"
            ),
        }
        assert_eq!(
            marker.mark(&bus.drain(&prefix)),
            expected["events"],
            "step {index} events: {step}"
        );
    }
    assert_eq!(steps.len(), 99, "every recorded step ran");
}

fn ours<E: sea_orm::EntityTrait>() -> Vec<(String, bool)> {
    use sea_orm::ColumnTrait;

    let mut columns: Vec<(String, bool)> = E::Column::iter()
        .map(|column| (column.as_str().to_owned(), column.def().is_null()))
        .collect();
    columns.sort();
    columns
}

fn indexed<E: sea_orm::EntityTrait>(entity: E) -> BTreeSet<String> {
    Schema::new(DbBackend::Sqlite)
        .create_index_from_entity(entity)
        .iter()
        .flat_map(|index| index.get_index_spec().get_column_names())
        .collect()
}

/// A table name, its columns with nullability, and its indexed columns.
type Table = (&'static str, Vec<(String, bool)>, BTreeSet<String>);

#[test]
fn the_tables_have_the_python_columns() {
    let recorded: Value = fixtures();
    let columns: &Vec<Value> = recorded["columns"].as_array().expect("columns");
    let tables: [Table; 5] = [
        (
            "ch_conversations",
            ours::<conversation::Entity>(),
            indexed(conversation::Entity),
        ),
        (
            "ch_participants",
            ours::<participant::Entity>(),
            indexed(participant::Entity),
        ),
        (
            "ch_messages",
            ours::<message::Entity>(),
            indexed(message::Entity),
        ),
        (
            "ch_attachments",
            ours::<attachment::Entity>(),
            indexed(attachment::Entity),
        ),
        (
            "ch_reactions",
            ours::<reaction::Entity>(),
            indexed(reaction::Entity),
        ),
    ];
    for (table, ours, our_indexes) in tables {
        let mut expected: Vec<(String, bool)> = columns
            .iter()
            .filter(|column| column["table"] == table)
            .map(|column| {
                (
                    column["name"].as_str().expect("name").to_owned(),
                    column["nullable"].as_bool().expect("nullable"),
                )
            })
            .collect();
        expected.sort();
        assert_eq!(ours, expected, "{table}");
        let indexes: BTreeSet<String> = columns
            .iter()
            .filter(|column| column["table"] == table && column["index"] == true)
            .map(|column| column["name"].as_str().expect("name").to_owned())
            .collect();
        assert_eq!(our_indexes, indexes, "{table}");
    }
}

#[test]
fn the_composite_indexes_match_python() {
    let recorded: Value = fixtures();
    let mut ours: Vec<Value> = Vec::new();
    for (table, indexes) in [
        ("ch_attachments", attachment_indexes::<attachment::Entity>()),
        (
            "ch_conversations",
            conversation_indexes::<conversation::Entity>(),
        ),
        ("ch_messages", message_indexes::<message::Entity>()),
        (
            "ch_participants",
            participant_indexes::<participant::Entity>(),
        ),
        ("ch_reactions", reaction_indexes::<reaction::Entity>()),
    ] {
        for index in indexes {
            ours.push(json!({
                "table": table,
                "name": index.get_index_spec().get_name().expect("named"),
                "columns": index.get_index_spec().get_column_names(),
                "unique": index.is_unique_key(),
            }));
        }
    }
    ours.sort_by_key(|item| (item["table"].to_string(), item["name"].to_string()));
    assert_eq!(Value::Array(ours), recorded["indexes"]);
}
