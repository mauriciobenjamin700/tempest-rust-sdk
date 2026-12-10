//! [`make_chat_router`]: the HTTP and SSE endpoints of the chat module,
//! Python's `tempest_fastapi_sdk.chat.router`.

use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{FromRequestParts, Path, RawQuery, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post, put};
use serde::Serialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::api::RequestValidationError;
use crate::api::extract::{body_value, reject};
use crate::chat::messages::ListMessagesOptions;
use crate::chat::models::{
    BaseConversationModel, BaseConversationParticipantModel, BaseMessageAttachmentModel,
    BaseMessageModel, BaseMessageReactionModel,
};
use crate::chat::schemas::{
    ConversationCreateSchema, ConversationUpdateSchema, ForwardSchema, MESSAGES_PAGE_SIZE_MAX,
    MarkReadSchema, MessageCreateSchema, MessageEditSchema, ParticipantPreferencesSchema,
    ReactionCreateSchema,
};
use crate::chat::service::{ChatService, StartConversationOptions};
use crate::core::BoxFuture;
use crate::exceptions::{AppError, ForbiddenException};
use crate::schemas::input::{Schema, parse_input, parse_query, query_pairs};
use crate::schemas::{Loc, ValidateError, ValidationErrorItem};

/// Builds the request's [`ChatService`] on the pool: Python's
/// `service_factory` over the `session_factory` session. The stream's
/// membership re-check builds its own service with it, as Python's
/// `stream_session_factory` does.
pub type ChatServiceFactory<Cv, Pt, Ms, At, Rc> =
    Arc<dyn Fn() -> ChatService<'static, Cv, Pt, Ms, At, Rc> + Send + Sync>;

/// Resolves the authenticated caller: Python's `current_user_id`
/// dependency.
///
/// Runs before the path, query and body are validated, as a FastAPI
/// dependency does; an `Err` (a `401`) is answered as is. Clone what the
/// future needs out of the request parts: it must be `'static`.
pub type ChatCurrentUserId =
    Arc<dyn Fn(&Parts) -> BoxFuture<'static, Result<Uuid, AppError>> + Send + Sync>;

/// Default interval between membership re-checks on an open stream.
///
/// The removal event closes a stream the moment the SDK's own `leave` or
/// `remove_participant` runs; the re-check is what catches a membership
/// ended by any other path: a script, an admin panel, a direct `UPDATE`.
pub const MEMBERSHIP_RECHECK_SECONDS: f64 = 30.0;

/// The keyword arguments of [`make_chat_router`].
///
/// Python's `tags` and `docs_locale` document the routes in OpenAPI; the
/// Rust router is not documented there yet. Python's
/// `stream_session_factory` is not needed: the service factory takes no
/// request, so the re-check always has one.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatRouterOptions {
    /// URL prefix. Default `"/api/chat"`.
    pub prefix: String,
    /// Largest `page_size` of the history page. Default
    /// [`MESSAGES_PAGE_SIZE_MAX`].
    pub max_page_size: i64,
    /// Seconds between membership re-checks on an open stream; `None`
    /// turns the re-check off. Default
    /// [`MEMBERSHIP_RECHECK_SECONDS`].
    pub membership_recheck_seconds: Option<f64>,
}

impl Default for ChatRouterOptions {
    fn default() -> Self {
        Self {
            prefix: "/api/chat".to_owned(),
            max_page_size: MESSAGES_PAGE_SIZE_MAX,
            membership_recheck_seconds: Some(MEMBERSHIP_RECHECK_SECONDS),
        }
    }
}

/// The query of `GET .../conversations`.
#[derive(crate::Schema)]
struct ConversationsQuery {
    /// Include the conversations the caller archived.
    #[schema(default)]
    include_archived: bool,
}

/// The query of `POST .../participants`.
#[derive(crate::Schema)]
struct ShareHistoryQuery {
    /// Let the newcomers read the history from before they joined.
    #[schema(default)]
    share_history: bool,
}

/// The query of `GET .../messages`; `page_size`'s upper bound is the
/// router's `max_page_size`, checked after.
#[derive(crate::Schema)]
struct MessagesQuery {
    /// 1-indexed page number.
    #[schema(default = 1, ge = 1)]
    page: i64,
    /// Messages per page.
    #[schema(default = 20, ge = 1)]
    page_size: i64,
    /// Add each message's delivery and read counts.
    #[schema(default)]
    with_receipts: bool,
}

/// What the router holds.
pub(crate) struct ChatState<Cv, Pt, Ms, At, Rc>
where
    Cv: BaseConversationModel,
    Pt: BaseConversationParticipantModel,
    Ms: BaseMessageModel,
    At: BaseMessageAttachmentModel,
    Rc: BaseMessageReactionModel,
{
    /// Builds the service per request.
    pub(crate) service_factory: ChatServiceFactory<Cv, Pt, Ms, At, Rc>,
    /// Resolves the caller.
    current_user_id: ChatCurrentUserId,
    /// Largest history page.
    max_page_size: i64,
    /// Seconds between stream re-checks.
    #[cfg(feature = "sse")]
    pub(crate) membership_recheck_seconds: Option<f64>,
}

/// The shared state of the routes.
pub(crate) type Shared<Cv, Pt, Ms, At, Rc> = Arc<ChatState<Cv, Pt, Ms, At, Rc>>;

/// The caller, resolved before anything is validated.
pub(crate) struct Caller(pub(crate) Uuid);

impl<Cv, Pt, Ms, At, Rc> FromRequestParts<Shared<Cv, Pt, Ms, At, Rc>> for Caller
where
    Cv: BaseConversationModel,
    Pt: BaseConversationParticipantModel,
    Ms: BaseMessageModel,
    At: BaseMessageAttachmentModel,
    Rc: BaseMessageReactionModel,
{
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Shared<Cv, Pt, Ms, At, Rc>,
    ) -> Result<Self, Self::Rejection> {
        (state.current_user_id)(parts)
            .await
            .map(Self)
            .map_err(IntoResponse::into_response)
    }
}

/// The validation errors of one request, gathered in FastAPI's order:
/// path, query, body.
#[derive(Default)]
struct Checks {
    items: Vec<ValidationErrorItem>,
    app: Option<ValidateError>,
}

impl Checks {
    /// The value, or `None` with its errors kept.
    fn take<T>(&mut self, result: Result<T, ValidateError>) -> Option<T> {
        match result {
            Ok(value) => Some(value),
            Err(ValidateError::Fields(items)) => {
                self.items.extend(items);
                None
            }
            Err(app) => {
                self.app.get_or_insert(app);
                None
            }
        }
    }

    /// FastAPI's `422` with every item, or the application error.
    fn into_response(self) -> Response {
        match self.app {
            Some(app) => reject(app),
            None => RequestValidationError { errors: self.items }.into_response(),
        }
    }
}

/// A `UUID` path parameter named `name`.
fn path_id(raw: String, name: &str) -> Result<Uuid, ValidateError> {
    parse_input::<Uuid>(&Value::String(raw), &[Loc::from("path"), Loc::from(name)])
}

/// The JSON body, validated into `T` with `loc` under `body`.
fn body<T: Schema>(headers: &HeaderMap, bytes: &Bytes) -> Result<T, ValidateError> {
    let value: Value = body_value(headers, bytes)?;
    parse_input::<T>(&value, &[Loc::from("body")])
}

/// The history query, with `page_size` held to `max_page_size` as
/// `Query(le=max_page_size)` holds it.
fn messages_query(query: Option<&str>, max_page_size: i64) -> Result<MessagesQuery, ValidateError> {
    let parsed: Result<MessagesQuery, ValidateError> = parse_query::<MessagesQuery>(query);
    let raw: Option<String> = query
        .map(query_pairs)
        .unwrap_or_default()
        .into_iter()
        .filter(|(key, _)| key == "page_size")
        .map(|(_, value)| value)
        .next_back();
    let loc: Vec<Loc> = vec![Loc::from("query"), Loc::from("page_size")];
    let too_large: Option<ValidationErrorItem> = raw.and_then(|raw| {
        let size: i64 = parse_input::<i64>(&Value::String(raw.clone()), &loc).ok()?;
        (size >= 1 && size > max_page_size).then(|| {
            let mut ctx: Map<String, Value> = Map::new();
            ctx.insert("le".to_owned(), json!(max_page_size));
            ValidationErrorItem {
                error_type: "less_than_equal".to_owned(),
                loc: loc.clone(),
                msg: format!("Input should be less than or equal to {max_page_size}"),
                input: Value::String(raw),
                ctx: Some(ctx),
            }
        })
    });
    let Some(item) = too_large else {
        return parsed;
    };
    let mut items: Vec<ValidationErrorItem> = match parsed {
        Ok(_) => Vec::new(),
        Err(ValidateError::Fields(items)) => items,
        Err(app) => return Err(app),
    };
    let position: usize = items
        .iter()
        .rposition(|existing| existing.loc.get(1) == Some(&Loc::from("page")))
        .map_or(0, |index| index + 1);
    items.insert(position, item);
    Err(ValidateError::Fields(items))
}

/// Answer `value` as JSON with `status`.
fn json_response<T: Serialize>(status: StatusCode, value: Result<T, AppError>) -> Response {
    match value {
        Ok(value) => (status, axum::Json(value)).into_response(),
        Err(error) => error.into_response(),
    }
}

/// The `403` of a caller outside the conversation.
pub(crate) fn not_in_conversation() -> AppError {
    ForbiddenException {
        message: Some("You are not in this conversation.".to_owned()),
        ..ForbiddenException::default()
    }
    .into()
}

macro_rules! chat_handler {
    ($(#[$meta:meta])* fn $name:ident($($args:tt)*) $body:block) => {
        $(#[$meta])*
        async fn $name<Cv, Pt, Ms, At, Rc>($($args)*) -> Response
        where
            Cv: BaseConversationModel,
            Pt: BaseConversationParticipantModel,
            Ms: BaseMessageModel,
            At: BaseMessageAttachmentModel,
            Rc: BaseMessageReactionModel,
        $body
    };
}

chat_handler! {
    /// `POST {prefix}/conversations`: open a conversation, `201`.
    fn start_conversation(
        State(state): State<Shared<Cv, Pt, Ms, At, Rc>>,
        Caller(user_id): Caller,
        headers: HeaderMap,
        bytes: Bytes,
    ) {
        let payload: ConversationCreateSchema = match body(&headers, &bytes) {
            Ok(payload) => payload,
            Err(error) => return reject(error),
        };
        let options: StartConversationOptions = StartConversationOptions {
            kind: payload.kind,
            title: payload.title,
            description: payload.description,
        };
        json_response(
            StatusCode::CREATED,
            (state.service_factory)()
                .start_conversation(user_id, &payload.participant_ids, options)
                .await,
        )
    }
}

chat_handler! {
    /// `GET {prefix}/conversations`: the caller's conversations.
    fn list_conversations(
        State(state): State<Shared<Cv, Pt, Ms, At, Rc>>,
        Caller(user_id): Caller,
        RawQuery(query): RawQuery,
    ) {
        let query: ConversationsQuery = match parse_query(query.as_deref()) {
            Ok(query) => query,
            Err(error) => return reject(error),
        };
        json_response(
            StatusCode::OK,
            (state.service_factory)()
                .list_conversations(user_id, query.include_archived)
                .await,
        )
    }
}

chat_handler! {
    /// `GET {prefix}/conversations/{conversation_id}`: one conversation,
    /// for a participant.
    fn get_conversation(
        State(state): State<Shared<Cv, Pt, Ms, At, Rc>>,
        Path(raw): Path<String>,
        Caller(user_id): Caller,
    ) {
        let conversation_id: Uuid = match path_id(raw, "conversation_id") {
            Ok(id) => id,
            Err(error) => return reject(error),
        };
        let service = (state.service_factory)();
        let result = async {
            if !service.is_participant(conversation_id, user_id).await? {
                return Err(not_in_conversation());
            }
            service.get_conversation(conversation_id).await
        };
        json_response(StatusCode::OK, result.await)
    }
}

chat_handler! {
    /// `PATCH {prefix}/conversations/{conversation_id}`: rename a group or
    /// change its subject.
    fn update_conversation(
        State(state): State<Shared<Cv, Pt, Ms, At, Rc>>,
        Path(raw): Path<String>,
        Caller(user_id): Caller,
        headers: HeaderMap,
        bytes: Bytes,
    ) {
        let mut checks: Checks = Checks::default();
        let id: Option<Uuid> = checks.take(path_id(raw, "conversation_id"));
        let payload: Option<ConversationUpdateSchema> = checks.take(body(&headers, &bytes));
        let (Some(conversation_id), Some(payload)) = (id, payload) else {
            return checks.into_response();
        };
        json_response(
            StatusCode::OK,
            (state.service_factory)()
                .update_conversation(
                    conversation_id,
                    user_id,
                    payload.title.as_deref(),
                    payload.description.as_deref(),
                )
                .await,
        )
    }
}

chat_handler! {
    /// `PUT {prefix}/conversations/{conversation_id}/preferences`: pin,
    /// archive or mute for the caller.
    fn set_preferences(
        State(state): State<Shared<Cv, Pt, Ms, At, Rc>>,
        Path(raw): Path<String>,
        Caller(user_id): Caller,
        headers: HeaderMap,
        bytes: Bytes,
    ) {
        let mut checks: Checks = Checks::default();
        let id: Option<Uuid> = checks.take(path_id(raw, "conversation_id"));
        let payload: Option<ParticipantPreferencesSchema> = checks.take(body(&headers, &bytes));
        let (Some(conversation_id), Some(payload)) = (id, payload) else {
            return checks.into_response();
        };
        json_response(
            StatusCode::OK,
            (state.service_factory)()
                .set_preferences(conversation_id, user_id, payload)
                .await,
        )
    }
}

chat_handler! {
    /// `POST {prefix}/conversations/{conversation_id}/participants`: add
    /// people to a group.
    fn add_participants(
        State(state): State<Shared<Cv, Pt, Ms, At, Rc>>,
        Path(raw): Path<String>,
        Caller(user_id): Caller,
        RawQuery(query): RawQuery,
        headers: HeaderMap,
        bytes: Bytes,
    ) {
        let mut checks: Checks = Checks::default();
        let id: Option<Uuid> = checks.take(path_id(raw, "conversation_id"));
        let query: Option<ShareHistoryQuery> = checks.take(parse_query(query.as_deref()));
        let payload: Option<ConversationCreateSchema> = checks.take(body(&headers, &bytes));
        let (Some(conversation_id), Some(query), Some(payload)) = (id, query, payload) else {
            return checks.into_response();
        };
        json_response(
            StatusCode::OK,
            (state.service_factory)()
                .add_participants(
                    conversation_id,
                    user_id,
                    &payload.participant_ids,
                    query.share_history,
                )
                .await,
        )
    }
}

chat_handler! {
    /// `DELETE {prefix}/conversations/{conversation_id}/participants/{participant_id}`:
    /// remove someone, as an admin.
    fn remove_participant(
        State(state): State<Shared<Cv, Pt, Ms, At, Rc>>,
        Path((raw, participant)): Path<(String, String)>,
        Caller(user_id): Caller,
    ) {
        let mut checks: Checks = Checks::default();
        let id: Option<Uuid> = checks.take(path_id(raw, "conversation_id"));
        let target: Option<Uuid> = checks.take(path_id(participant, "participant_id"));
        let (Some(conversation_id), Some(participant_id)) = (id, target) else {
            return checks.into_response();
        };
        json_response(
            StatusCode::OK,
            (state.service_factory)()
                .remove_participant(conversation_id, user_id, participant_id)
                .await,
        )
    }
}

chat_handler! {
    /// `POST {prefix}/conversations/{conversation_id}/leave`: leave.
    fn leave_conversation(
        State(state): State<Shared<Cv, Pt, Ms, At, Rc>>,
        Path(raw): Path<String>,
        Caller(user_id): Caller,
    ) {
        let conversation_id: Uuid = match path_id(raw, "conversation_id") {
            Ok(id) => id,
            Err(error) => return reject(error),
        };
        json_response(
            StatusCode::OK,
            (state.service_factory)().leave(conversation_id, user_id).await,
        )
    }
}

chat_handler! {
    /// `POST {prefix}/conversations/{conversation_id}/read`: move the
    /// caller's read watermark.
    fn mark_read(
        State(state): State<Shared<Cv, Pt, Ms, At, Rc>>,
        Path(raw): Path<String>,
        Caller(user_id): Caller,
        headers: HeaderMap,
        bytes: Bytes,
    ) {
        let mut checks: Checks = Checks::default();
        let id: Option<Uuid> = checks.take(path_id(raw, "conversation_id"));
        let payload: Option<MarkReadSchema> = checks.take(body(&headers, &bytes));
        let (Some(conversation_id), Some(payload)) = (id, payload) else {
            return checks.into_response();
        };
        json_response(
            StatusCode::OK,
            (state.service_factory)()
                .mark_read(conversation_id, user_id, payload.message_id)
                .await,
        )
    }
}

chat_handler! {
    /// `POST {prefix}/conversations/{conversation_id}/messages`: post as a
    /// participant, `201`.
    fn post_message(
        State(state): State<Shared<Cv, Pt, Ms, At, Rc>>,
        Path(raw): Path<String>,
        Caller(user_id): Caller,
        headers: HeaderMap,
        bytes: Bytes,
    ) {
        let mut checks: Checks = Checks::default();
        let id: Option<Uuid> = checks.take(path_id(raw, "conversation_id"));
        let payload: Option<MessageCreateSchema> = checks.take(body(&headers, &bytes));
        let (Some(conversation_id), Some(payload)) = (id, payload) else {
            return checks.into_response();
        };
        let service = (state.service_factory)();
        let result = async {
            if !service.is_participant(conversation_id, user_id).await? {
                return Err(not_in_conversation());
            }
            service.post_message(conversation_id, user_id, payload).await
        };
        json_response(StatusCode::CREATED, result.await)
    }
}

chat_handler! {
    /// `GET {prefix}/conversations/{conversation_id}/messages`: a page of
    /// history, for a participant.
    fn list_messages(
        State(state): State<Shared<Cv, Pt, Ms, At, Rc>>,
        Path(raw): Path<String>,
        Caller(user_id): Caller,
        RawQuery(query): RawQuery,
    ) {
        let mut checks: Checks = Checks::default();
        let id: Option<Uuid> = checks.take(path_id(raw, "conversation_id"));
        let query: Option<MessagesQuery> =
            checks.take(messages_query(query.as_deref(), state.max_page_size));
        let (Some(conversation_id), Some(query)) = (id, query) else {
            return checks.into_response();
        };
        let service = (state.service_factory)();
        let result = async {
            if !service.is_participant(conversation_id, user_id).await? {
                return Err(not_in_conversation());
            }
            let options: ListMessagesOptions = ListMessagesOptions {
                user_id: Some(user_id),
                page: query.page,
                page_size: query.page_size,
                ascending: true,
                with_receipts: query.with_receipts,
            };
            service.list_messages(conversation_id, options).await
        };
        json_response(StatusCode::OK, result.await)
    }
}

chat_handler! {
    /// `PATCH {prefix}/messages/{message_id}`: edit the caller's message.
    fn edit_message(
        State(state): State<Shared<Cv, Pt, Ms, At, Rc>>,
        Path(raw): Path<String>,
        Caller(user_id): Caller,
        headers: HeaderMap,
        bytes: Bytes,
    ) {
        let mut checks: Checks = Checks::default();
        let id: Option<Uuid> = checks.take(path_id(raw, "message_id"));
        let payload: Option<MessageEditSchema> = checks.take(body(&headers, &bytes));
        let (Some(message_id), Some(payload)) = (id, payload) else {
            return checks.into_response();
        };
        json_response(
            StatusCode::OK,
            (state.service_factory)()
                .edit_message(message_id, user_id, &payload.body)
                .await,
        )
    }
}

chat_handler! {
    /// `DELETE {prefix}/messages/{message_id}`: delete the caller's message
    /// for everyone.
    fn revoke_message(
        State(state): State<Shared<Cv, Pt, Ms, At, Rc>>,
        Path(raw): Path<String>,
        Caller(user_id): Caller,
    ) {
        let message_id: Uuid = match path_id(raw, "message_id") {
            Ok(id) => id,
            Err(error) => return reject(error),
        };
        json_response(
            StatusCode::OK,
            (state.service_factory)()
                .revoke_message(message_id, user_id)
                .await
                .map(|(message, _orphaned)| message),
        )
    }
}

chat_handler! {
    /// `PUT {prefix}/messages/{message_id}/reaction`: set the caller's
    /// reaction.
    fn react(
        State(state): State<Shared<Cv, Pt, Ms, At, Rc>>,
        Path(raw): Path<String>,
        Caller(user_id): Caller,
        headers: HeaderMap,
        bytes: Bytes,
    ) {
        let mut checks: Checks = Checks::default();
        let id: Option<Uuid> = checks.take(path_id(raw, "message_id"));
        let payload: Option<ReactionCreateSchema> = checks.take(body(&headers, &bytes));
        let (Some(message_id), Some(payload)) = (id, payload) else {
            return checks.into_response();
        };
        json_response(
            StatusCode::OK,
            (state.service_factory)()
                .react(message_id, user_id, &payload.emoji)
                .await,
        )
    }
}

chat_handler! {
    /// `DELETE {prefix}/messages/{message_id}/reaction`: remove the
    /// caller's reaction.
    fn unreact(
        State(state): State<Shared<Cv, Pt, Ms, At, Rc>>,
        Path(raw): Path<String>,
        Caller(user_id): Caller,
    ) {
        let message_id: Uuid = match path_id(raw, "message_id") {
            Ok(id) => id,
            Err(error) => return reject(error),
        };
        json_response(
            StatusCode::OK,
            (state.service_factory)().unreact(message_id, user_id).await,
        )
    }
}

chat_handler! {
    /// `POST {prefix}/messages/{message_id}/forward`: forward to other
    /// conversations.
    fn forward_message(
        State(state): State<Shared<Cv, Pt, Ms, At, Rc>>,
        Path(raw): Path<String>,
        Caller(user_id): Caller,
        headers: HeaderMap,
        bytes: Bytes,
    ) {
        let mut checks: Checks = Checks::default();
        let id: Option<Uuid> = checks.take(path_id(raw, "message_id"));
        let payload: Option<ForwardSchema> = checks.take(body(&headers, &bytes));
        let (Some(message_id), Some(payload)) = (id, payload) else {
            return checks.into_response();
        };
        json_response(
            StatusCode::OK,
            (state.service_factory)()
                .forward(message_id, user_id, &payload.conversation_ids)
                .await,
        )
    }
}

chat_handler! {
    /// `GET {prefix}/conversations/{conversation_id}/stream`: the
    /// conversation's events, for a participant.
    fn stream_messages(
        State(state): State<Shared<Cv, Pt, Ms, At, Rc>>,
        Path(raw): Path<String>,
        Caller(user_id): Caller,
    ) {
        let conversation_id: Uuid = match path_id(raw, "conversation_id") {
            Ok(id) => id,
            Err(error) => return reject(error),
        };
        crate::chat::stream_route::open(&state, conversation_id, user_id).await
    }
}

/// Build the chat router.
///
/// Endpoints, every one for the caller `current_user_id` resolves:
///
/// - `POST /conversations` (`201`) and `GET /conversations`
///   (`include_archived`);
/// - `GET` and `PATCH /conversations/{conversation_id}`;
/// - `PUT /conversations/{conversation_id}/preferences`;
/// - `POST /conversations/{conversation_id}/participants`
///   (`share_history`) and `DELETE .../participants/{participant_id}`;
/// - `POST /conversations/{conversation_id}/leave` and `.../read`;
/// - `POST /conversations/{conversation_id}/messages` (`201`) and `GET`
///   (`page`, `page_size` up to `max_page_size`, `with_receipts`);
/// - `PATCH` and `DELETE /messages/{message_id}`, `PUT` and `DELETE
///   /messages/{message_id}/reaction`, `POST /messages/{message_id}/forward`;
/// - `GET /conversations/{conversation_id}/stream`: the SSE stream of the
///   service's broker (feature `sse`), closed when the caller is removed or
///   a re-check finds them gone, and scoped to their history window.
///
/// The caller is resolved first, so an anonymous request gets the `401`
/// even when the rest is invalid; then every error of the path, query and
/// body comes back in one `422`, as FastAPI answers.
pub fn make_chat_router<Cv, Pt, Ms, At, Rc, S>(
    service_factory: ChatServiceFactory<Cv, Pt, Ms, At, Rc>,
    current_user_id: ChatCurrentUserId,
    options: &ChatRouterOptions,
) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
    Cv: BaseConversationModel,
    Pt: BaseConversationParticipantModel,
    Ms: BaseMessageModel,
    At: BaseMessageAttachmentModel,
    Rc: BaseMessageReactionModel,
{
    let state: Shared<Cv, Pt, Ms, At, Rc> = Arc::new(ChatState {
        service_factory,
        current_user_id,
        max_page_size: options.max_page_size,
        #[cfg(feature = "sse")]
        membership_recheck_seconds: options.membership_recheck_seconds,
    });
    let prefix: &str = options.prefix.trim_end_matches('/');
    let conversation: String = format!("{prefix}/conversations/{{conversation_id}}");
    let message: String = format!("{prefix}/messages/{{message_id}}");
    Router::new()
        .route(
            &format!("{prefix}/conversations"),
            post(start_conversation::<Cv, Pt, Ms, At, Rc>)
                .get(list_conversations::<Cv, Pt, Ms, At, Rc>),
        )
        .route(
            &conversation,
            get(get_conversation::<Cv, Pt, Ms, At, Rc>)
                .patch(update_conversation::<Cv, Pt, Ms, At, Rc>),
        )
        .route(
            &format!("{conversation}/preferences"),
            put(set_preferences::<Cv, Pt, Ms, At, Rc>),
        )
        .route(
            &format!("{conversation}/participants"),
            post(add_participants::<Cv, Pt, Ms, At, Rc>),
        )
        .route(
            &format!("{conversation}/participants/{{participant_id}}"),
            axum::routing::delete(remove_participant::<Cv, Pt, Ms, At, Rc>),
        )
        .route(
            &format!("{conversation}/leave"),
            post(leave_conversation::<Cv, Pt, Ms, At, Rc>),
        )
        .route(
            &format!("{conversation}/read"),
            post(mark_read::<Cv, Pt, Ms, At, Rc>),
        )
        .route(
            &format!("{conversation}/messages"),
            post(post_message::<Cv, Pt, Ms, At, Rc>).get(list_messages::<Cv, Pt, Ms, At, Rc>),
        )
        .route(
            &format!("{conversation}/stream"),
            get(stream_messages::<Cv, Pt, Ms, At, Rc>),
        )
        .route(
            &message,
            patch(edit_message::<Cv, Pt, Ms, At, Rc>).delete(revoke_message::<Cv, Pt, Ms, At, Rc>),
        )
        .route(
            &format!("{message}/reaction"),
            put(react::<Cv, Pt, Ms, At, Rc>).delete(unreact::<Cv, Pt, Ms, At, Rc>),
        )
        .route(
            &format!("{message}/forward"),
            post(forward_message::<Cv, Pt, Ms, At, Rc>),
        )
        .with_state(state)
}
