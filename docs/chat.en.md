# Chat: conversations, groups and messages

`tempest_rust_sdk::chat` ports the service of `tempest_fastapi_sdk.chat`
from 0.385.0: a direct thread between two people, a group with an owner and
admins, messages with replies, attachments, reactions, forwards,
delete-for-everyone, and the delivered and read watermarks, plus the HTTP
router with a per-member SSE stream.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["sqlite", "sse"] }
```

The service needs `db`; the router, `api`. With `sse` (which turns on
`api`), the service publishes each change on the conversation's
channel.

## The five tables

The tables belong to the service, as in Python, which subclasses the
abstract models. Each one is a `#[model]` kind:

| Kind | Python model | What it stores |
| --- | --- | --- |
| `conversation` | `BaseConversationModel` | kind, title, description, creator, newest message |
| `conversation_participant` | `BaseConversationParticipantModel` | role, join and leave, history window, preferences, read and delivered watermarks |
| `message` | `BaseMessageModel` | sender, kind, body, `client_id`, reply, forward, edit, revoke, `payload` |
| `message_attachment` | `BaseMessageAttachmentModel` | the stored file, its preview and media metadata |
| `message_reaction` | `BaseMessageReactionModel` | one emoji per user and message |

```rust
mod message {
    use sea_orm::entity::prelude::*;
    use tempest_rust_sdk::db::model;

    #[model(name = "MessageModel", message)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "messages")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

use sea_orm::sea_query::SqliteQueryBuilder;
use tempest_rust_sdk::chat::message_indexes;

let indexes: Vec<String> = message_indexes::<message::Entity>()
    .iter()
    .map(|index| index.to_string(SqliteQueryBuilder))
    .collect();
assert_eq!(
    indexes[0],
    r#"CREATE UNIQUE INDEX "uq_messages_sender_client" ON "messages" ("sender_id", "client_id")"#
);
```

!!! note "The composite indexes go in the migration"
    `conversation_indexes`, `participant_indexes`, `message_indexes`,
    `attachment_indexes` and `reaction_indexes` return the constraints and
    indexes Python's `make_*_model` create, under the same names. A
    `SeaORM` column takes one `unique_key`, so they go next to the
    `CREATE TABLE`. `uq_<table>_sender_client` is what makes a retry with
    the same `client_id` safe under concurrency.

The foreign keys of `make_*_model` (user, conversation, message) are the
service's `Relation`s; the columns already exist.

## The service

`ChatService` takes the conversation, participant and message repositories.
Attachments, reactions and the broker come in with `with_attachments`,
`with_reactions` and `with_broker`, optional as in Python: without the
repository, the operation that needs it answers `422`.

```rust
# mod conversation {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "ConversationModel", conversation)]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "conversations")]
#     pub struct Model {}
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
# mod participant {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "ConversationParticipantModel", conversation_participant)]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "conversation_participants")]
#     pub struct Model {}
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
# mod message {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "MessageModel", message)]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "messages")]
#     pub struct Model {}
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
# mod attachment {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "MessageAttachmentModel", message_attachment)]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "message_attachments")]
#     pub struct Model {}
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
# mod reaction {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "MessageReactionModel", message_reaction)]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "message_reactions")]
#     pub struct Model {}
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Schema};
use tempest_rust_sdk::chat::{
    ChatService, ListMessagesOptions, MessageCreateSchema, StartConversationOptions,
};
use tempest_rust_sdk::db::{AsyncDatabaseManager, BaseRepository, DatabaseOptions};
use uuid::Uuid;

# tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
let manager = AsyncDatabaseManager::new("sqlite+aiosqlite:///:memory:", DatabaseOptions::default());
manager.connect().await.unwrap();
let db: DatabaseConnection = manager.connection().unwrap();
let schema = Schema::new(DbBackend::Sqlite);
db.execute(&schema.create_table_from_entity(conversation::Entity)).await.unwrap();
db.execute(&schema.create_table_from_entity(participant::Entity)).await.unwrap();
db.execute(&schema.create_table_from_entity(message::Entity)).await.unwrap();
db.execute(&schema.create_table_from_entity(attachment::Entity)).await.unwrap();
db.execute(&schema.create_table_from_entity(reaction::Entity)).await.unwrap();

let chat: ChatService<'_, conversation::Entity, participant::Entity, message::Entity, attachment::Entity, reaction::Entity> =
    ChatService::new(
        BaseRepository::owned(db.clone()),
        BaseRepository::owned(db.clone()),
        BaseRepository::owned(db.clone()),
    )
    .with_reactions(BaseRepository::owned(db.clone()));
let (ana, bia) = (Uuid::new_v4(), Uuid::new_v4());

let thread = chat
    .start_conversation(ana, &[bia], StartConversationOptions::default())
    .await
    .unwrap();
let again = chat
    .start_conversation(bia, &[ana], StartConversationOptions::default())
    .await
    .unwrap();
assert_eq!(thread.id, again.id);

let hello = chat
    .post_message(thread.id, ana, MessageCreateSchema::text("hi"))
    .await
    .unwrap();
chat.react(hello.id, bia, "👍").await.unwrap();
chat.mark_read(thread.id, bia, None).await.unwrap();

let page = chat
    .list_messages(
        thread.id,
        ListMessagesOptions { user_id: Some(ana), with_receipts: true, ..ListMessagesOptions::default() },
    )
    .await
    .unwrap();
assert_eq!(page.items[0].reactions[0].emoji, "👍");
assert_eq!(page.items[0].receipts.unwrap().read, 1);
# });
```

A direct thread between the same two people opens once: asking again
returns the existing one. Without `kind`, two people or fewer make a direct
thread; more make a group, with the creator as owner and a
`conversation_created` system message.

## The rules the service keeps

- **Idempotent retry.** A `client_id` the sender already used returns the
  existing message; used in another conversation, `422`.
- **History.** Someone added to a group without `share_history` reads only
  from the moment they joined: the page starts there and the preview of a
  reply to an older message has no excerpt.
- **Visibility.** Editing, deleting, reacting to or forwarding a message the
  user cannot see answers the repository's `404`, so an outsider cannot
  tell it exists.
- **Roles.** An admin adds, removes and promotes members; only the owner
  grants ownership or changes an admin's role; the owner cannot be removed.
- **Delete for everyone.** `revoke_message` clears the body and `payload`,
  deletes attachments and reactions, and returns the storage keys no other
  row uses any more, for the caller to delete from storage.
- **Read and delivered.** `mark_read` only moves the watermark forward,
  and delivery follows; `receipt_counts` counts how many of the other
  participants each watermark has passed.

## Events

With `with_broker`, each change goes to the channel named after the
conversation id: `message`, `message.edited`, `message.revoked`,
`message.reaction`, `conversation.read` and `participant.removed`
(`PARTICIPANT_REMOVED_EVENT`), which the router's stream uses to close the
connections of whoever left.

## The router

`make_chat_router` (features `db` and `api`) serves the service under
`/api/chat`, with Python's HTTP contract: `current_user_id` resolves the
caller before the rest is validated (an anonymous request gets `401` even
with a broken body), and the path, query and body errors come back together
in one `422`.

```rust
# mod conversation {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "ConversationModel", conversation)]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "conversations")]
#     pub struct Model {}
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
# mod participant {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "ConversationParticipantModel", conversation_participant)]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "conversation_participants")]
#     pub struct Model {}
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
# mod message {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "MessageModel", message)]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "messages")]
#     pub struct Model {}
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
# mod attachment {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "MessageAttachmentModel", message_attachment)]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "message_attachments")]
#     pub struct Model {}
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
# mod reaction {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "MessageReactionModel", message_reaction)]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "message_reactions")]
#     pub struct Model {}
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Schema};
use tempest_rust_sdk::UnauthorizedException;
use tempest_rust_sdk::chat::{ChatRouterOptions, ChatService, make_chat_router};
use tempest_rust_sdk::db::{AsyncDatabaseManager, BaseRepository, DatabaseOptions};
use tower::ServiceExt;

# tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
let manager = AsyncDatabaseManager::new("sqlite+aiosqlite:///:memory:", DatabaseOptions::default());
manager.connect().await.unwrap();
let db: DatabaseConnection = manager.connection().unwrap();
let schema = Schema::new(DbBackend::Sqlite);
db.execute(&schema.create_table_from_entity(conversation::Entity)).await.unwrap();
db.execute(&schema.create_table_from_entity(participant::Entity)).await.unwrap();
db.execute(&schema.create_table_from_entity(message::Entity)).await.unwrap();

let pool = db.clone();
let app: axum::Router = make_chat_router::<
    conversation::Entity, participant::Entity, message::Entity, attachment::Entity, reaction::Entity, (),
>(
    Arc::new(move || {
        ChatService::new(
            BaseRepository::owned(pool.clone()),
            BaseRepository::owned(pool.clone()),
            BaseRepository::owned(pool.clone()),
        )
    }),
    Arc::new(|parts| {
        let user = parts
            .headers
            .get("x-user")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse().ok());
        Box::pin(async move { user.ok_or_else(|| UnauthorizedException::default().into()) })
    }),
    &ChatRouterOptions::default(),
);

let response = app
    .oneshot(
        Request::post("/api/chat/conversations")
            .header("x-user", "00000000-0000-4000-8000-0000000000a1")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"participant_ids": ["00000000-0000-4000-8000-0000000000b2"]}"#))
            .unwrap(),
    )
    .await
    .unwrap();
assert_eq!(response.status(), StatusCode::CREATED);
# });
```

The routes, all for the caller `current_user_id` returns:

| Method and path | What it does |
| --- | --- |
| `POST /conversations` | opens a conversation, `201` |
| `GET /conversations` | the caller's conversations (`include_archived`) |
| `GET`, `PATCH /conversations/{id}` | reads (participants only) and edits title and description |
| `PUT /conversations/{id}/preferences` | pins, archives, mutes |
| `POST /conversations/{id}/participants` | adds people (`share_history`) |
| `DELETE /conversations/{id}/participants/{user}` | removes someone, as an admin |
| `POST /conversations/{id}/leave`, `/read` | leaves; moves the read watermark |
| `POST`, `GET /conversations/{id}/messages` | posts (`201`); pages (`page`, `page_size`, `with_receipts`) |
| `PATCH`, `DELETE /messages/{id}` | edits; deletes for everyone |
| `PUT`, `DELETE /messages/{id}/reaction` | reacts; removes the reaction |
| `POST /messages/{id}/forward` | forwards |
| `GET /conversations/{id}/stream` | the conversation's SSE stream |

### The stream

With `sse` and a service built with `with_broker`, the stream delivers the
conversation's events to its participants (outside it, `403`; without a
broker, `404`). Each connection is fitted to the member who opened it:

- the `participant.removed` naming them is delivered and the connection
  closes;
- every `membership_recheck_seconds` (default
  `MEMBERSHIP_RECHECK_SECONDS`, 30 s) the next frame re-checks that they
  are still a participant, which catches a membership ended by another
  path (a script, an admin panel, a direct `UPDATE`); `None` turns it off;
- someone who joined without the history gets no message event from
  before they joined, and the preview of a reply to one comes without its
  excerpt.

!!! tip "The re-check opens its own service"
    Python asks for a `stream_session_factory` so the re-check does not
    hold the request's session. Here the `service_factory` does not depend
    on the request: the re-check just calls it again.

## Differences from Python

- There is no `make_*_model`: the entity is a type, declared with
  `#[model]`, and the FKs are `Relation`s.
- Attachments and reactions stay optional at run time, but the table type
  is part of `ChatService` even when the repository is not.
- `kind` and `role` come in as enums, not text: a value outside the enum
  does not compile, instead of raising `ValueError`.
- The `ctx.error` of a body that is not JSON comes from `serde_json`, not
  from Python's `json` (D11).

## Recap

- Five `#[model]` kinds create the tables; the `*_indexes` bring the
  composite constraints.
- `ChatService` opens conversations, posts, edits, deletes, reacts,
  forwards, marks read and manages members and roles, with Python's errors.
- With `sse`, each change is published on the conversation's channel.
- `make_chat_router` serves it all under `/api/chat`; with `sse`, the
  stream closes for whoever leaves and keeps the history window.
