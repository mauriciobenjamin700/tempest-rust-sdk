# Chat: conversas, grupos e mensagens

`tempest_rust_sdk::chat` é o porte do serviço de `tempest_fastapi_sdk.chat`
da 0.385.0: conversa direta entre duas pessoas, grupo com dono e
administradores, mensagens com resposta, anexo, reação, encaminhamento,
apagar para todos, e as marcas de entregue e lido. O router com o stream
SSE vem numa fatia seguinte.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["sqlite"] }
```

O serviço pede `db`. Com `sse`, ele também publica cada mudança no canal
da conversa.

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

## Diferenças do Python

- `make_*_model` não existem: a entidade é um tipo, declarado com
  `#[model]`, e as FKs são `Relation`s.
- Anexos e reações opcionais continuam opcionais em tempo de execução, mas
  o tipo da tabela entra no `ChatService` mesmo quando o repository não.
- `kind` e `role` chegam como enum, não como texto: um valor fora do enum
  não compila, em vez de virar `ValueError`.

## Recapitulando

- Cinco tipos do `#[model]` criam as tabelas; os `*_indexes` trazem as
  constraints compostas.
- `ChatService` abre conversas, posta, edita, apaga, reage, encaminha,
  marca lido e cuida de membros e papéis, com os erros do Python.
- Com `sse`, cada mudança é publicada no canal da conversa.
