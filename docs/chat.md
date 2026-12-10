# Chat: conversas, grupos e mensagens

`tempest_rust_sdk::chat` é o porte do serviço de `tempest_fastapi_sdk.chat`
da 0.385.0: conversa direta entre duas pessoas, grupo com dono e
administradores, mensagens com resposta, anexo, reação, encaminhamento,
apagar para todos, e as marcas de entregue e lido, mais o router HTTP com
o stream SSE por membro.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["sqlite", "sse"] }
```

O serviço pede `db`; o router, `api`. Com `sse` (que liga `api`), o
serviço publica cada mudança no canal da conversa.

## As cinco tabelas

As tabelas são do serviço, como no Python, que subclasseia os modelos
abstratos. Cada uma é um tipo do `#[model]`:

| Tipo | Modelo Python | O que guarda |
| --- | --- | --- |
| `conversation` | `BaseConversationModel` | tipo, título, descrição, quem abriu, última mensagem |
| `conversation_participant` | `BaseConversationParticipantModel` | papel, entrada e saída, janela de histórico, preferências, marcas de lido e entregue |
| `message` | `BaseMessageModel` | remetente, tipo, corpo, `client_id`, resposta, encaminhamento, edição, revogação, `payload` |
| `message_attachment` | `BaseMessageAttachmentModel` | arquivo guardado, prévia e metadados de mídia |
| `message_reaction` | `BaseMessageReactionModel` | um emoji por usuário e mensagem |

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

!!! note "Os índices compostos vão na migração"
    `conversation_indexes`, `participant_indexes`, `message_indexes`,
    `attachment_indexes` e `reaction_indexes` devolvem as constraints e os
    índices que as `make_*_model` do Python criam, com os mesmos nomes. Uma
    coluna do SeaORM só leva um `unique_key`, então eles entram ao lado do
    `CREATE TABLE`. O `uq_<tabela>_sender_client` é o que torna um reenvio
    com o mesmo `client_id` seguro sob concorrência.

As chaves estrangeiras das `make_*_model` (usuário, conversa, mensagem)
são `Relation`s do serviço; as colunas já existem.

## O serviço

`ChatService` recebe os repositories de conversa, participante e mensagem.
Anexos, reações e o broker entram com `with_attachments`,
`with_reactions` e `with_broker`, opcionais como no Python: sem o
repository, a operação que precisa dele responde `422`.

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

let conversa = chat
    .start_conversation(ana, &[bia], StartConversationOptions::default())
    .await
    .unwrap();
let de_novo = chat
    .start_conversation(bia, &[ana], StartConversationOptions::default())
    .await
    .unwrap();
assert_eq!(conversa.id, de_novo.id);

let oi = chat
    .post_message(conversa.id, ana, MessageCreateSchema::text("oi"))
    .await
    .unwrap();
chat.react(oi.id, bia, "👍").await.unwrap();
chat.mark_read(conversa.id, bia, None).await.unwrap();

let pagina = chat
    .list_messages(
        conversa.id,
        ListMessagesOptions { user_id: Some(ana), with_receipts: true, ..ListMessagesOptions::default() },
    )
    .await
    .unwrap();
assert_eq!(pagina.items[0].reactions[0].emoji, "👍");
assert_eq!(pagina.items[0].receipts.unwrap().read, 1);
# });
```

Conversa direta entre as mesmas duas pessoas abre uma vez só: pedir de
novo devolve a existente. Sem `kind`, duas pessoas ou menos viram conversa
direta; mais viram grupo, com o criador como dono e uma mensagem de
sistema `conversation_created`.

## As regras que o serviço guarda

- **Reenvio idempotente.** Um `client_id` que o remetente já usou devolve a
  mensagem que já existe; usado em outra conversa, `422`.
- **Histórico.** Quem entra num grupo sem `share_history` só lê do momento
  em que entrou: a página começa ali e a prévia de uma resposta a algo
  anterior vem sem trecho.
- **Visibilidade.** Editar, apagar, reagir ou encaminhar uma mensagem que o
  usuário não vê responde o `404` do repository, para quem está de fora não
  saber que ela existe.
- **Papéis.** Admin adiciona, remove e promove membro; só o dono dá posse
  ou mexe no papel de um admin; o dono não sai removido.
- **Apagar para todos.** `revoke_message` limpa corpo e `payload`, apaga
  anexos e reações e devolve as chaves de armazenamento que nenhuma outra
  linha usa mais, para o chamador apagar do storage.
- **Lido e entregue.** `mark_read` só avança a marca, e a entrega
  acompanha; `receipt_counts` conta quantos dos outros participantes cada
  marca já passou.

## Eventos

Com `with_broker`, cada mudança vai para o canal com o id da conversa:
`message`, `message.edited`, `message.revoked`, `message.reaction`,
`conversation.read` e `participant.removed` (`PARTICIPANT_REMOVED_EVENT`),
que o stream do router usa para fechar a conexão de quem saiu.

## O router

`make_chat_router` (features `db` e `api`) serve o serviço em
`/api/chat`, com o mesmo contrato HTTP do Python: `current_user_id` resolve
quem chama antes de validar o resto (um anônimo recebe `401` mesmo com o
corpo errado), e os erros de path, query e corpo saem juntos num `422`.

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

As rotas, todas para quem `current_user_id` devolve:

| Método e caminho | O que faz |
| --- | --- |
| `POST /conversations` | abre conversa, `201` |
| `GET /conversations` | as conversas de quem chama (`include_archived`) |
| `GET`, `PATCH /conversations/{id}` | lê (só participante) e edita título e descrição |
| `PUT /conversations/{id}/preferences` | fixa, arquiva, silencia |
| `POST /conversations/{id}/participants` | adiciona (`share_history`) |
| `DELETE /conversations/{id}/participants/{user}` | remove, como admin |
| `POST /conversations/{id}/leave`, `/read` | sai; avança a marca de lido |
| `POST`, `GET /conversations/{id}/messages` | posta (`201`); pagina (`page`, `page_size`, `with_receipts`) |
| `PATCH`, `DELETE /messages/{id}` | edita; apaga para todos |
| `PUT`, `DELETE /messages/{id}/reaction` | reage; tira a reação |
| `POST /messages/{id}/forward` | encaminha |
| `GET /conversations/{id}/stream` | o stream SSE da conversa |

### O stream

Com `sse` e um serviço montado com `with_broker`, o stream entrega os
eventos da conversa a quem participa dela (fora dela, `403`; sem broker,
`404`). Cada conexão é filtrada para o membro que a abriu:

- o `participant.removed` com o id dele é entregue e a conexão fecha;
- a cada `membership_recheck_seconds` (padrão
  `MEMBERSHIP_RECHECK_SECONDS`, 30 s) o frame seguinte confere de novo se
  ele ainda participa, o que pega um vínculo encerrado por outro caminho
  (script, painel, `UPDATE` direto); `None` desliga;
- quem entrou sem o histórico não recebe evento de mensagem anterior à
  entrada, e a prévia de uma resposta a uma delas chega sem trecho.

!!! tip "O re-check abre o próprio serviço"
    O Python pede um `stream_session_factory` para o re-check não segurar a
    sessão da requisição. Aqui o `service_factory` já não depende da
    requisição: o re-check chama ele de novo.

## Diferenças do Python

- `make_*_model` não existem: a entidade é um tipo, declarado com
  `#[model]`, e as FKs são `Relation`s.
- Anexos e reações opcionais continuam opcionais em tempo de execução, mas
  o tipo da tabela entra no `ChatService` mesmo quando o repository não.
- `kind` e `role` chegam como enum, não como texto: um valor fora do enum
  não compila, em vez de virar `ValueError`.
- O `ctx.error` de um corpo que não é JSON vem do `serde_json`, não do
  `json` do Python (D11).

## Recapitulando

- Cinco tipos do `#[model]` criam as tabelas; os `*_indexes` trazem as
  constraints compostas.
- `ChatService` abre conversas, posta, edita, apaga, reage, encaminha,
  marca lido e cuida de membros e papéis, com os erros do Python.
- Com `sse`, cada mudança é publicada no canal da conversa.
- `make_chat_router` serve tudo em `/api/chat`; com `sse`, o stream fecha
  para quem sai e respeita a janela de histórico.
