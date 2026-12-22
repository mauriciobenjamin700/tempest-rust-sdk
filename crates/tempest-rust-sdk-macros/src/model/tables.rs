//! The SDK table kinds of `#[model]`: their keywords, columns and marker
//! traits.

use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::Field;

use super::field;

/// The SDK table a `#[model]` struct is, when it is one: the abstract
/// Python base it ports.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TableKind {
    AuditLog,
    Outbox,
    WebhookEvent,
    EventLog,
    EventStream,
    EventSnapshot,
    ProjectionCheckpoint,
    Comment,
    Rating,
    AppError,
    ArtifactVersion,
    WalletEntry,
    ManualPayout,
    Conversation,
    ConversationParticipant,
    Message,
    MessageAttachment,
    MessageReaction,
    ZapInboundMessage,
    ZapDelivery,
    AgentFact,
    AgentRun,
    AiUsage,
}

impl TableKind {
    /// The `#[model]` keyword of each kind.
    const KEYWORDS: [(&'static str, Self); 23] = [
        ("audit_log", Self::AuditLog),
        ("outbox", Self::Outbox),
        ("webhook_event", Self::WebhookEvent),
        ("event_log", Self::EventLog),
        ("event_stream", Self::EventStream),
        ("event_snapshot", Self::EventSnapshot),
        ("projection_checkpoint", Self::ProjectionCheckpoint),
        ("comment", Self::Comment),
        ("rating", Self::Rating),
        ("app_error", Self::AppError),
        ("artifact_version", Self::ArtifactVersion),
        ("wallet_entry", Self::WalletEntry),
        ("manual_payout", Self::ManualPayout),
        ("conversation", Self::Conversation),
        ("conversation_participant", Self::ConversationParticipant),
        ("message", Self::Message),
        ("message_attachment", Self::MessageAttachment),
        ("message_reaction", Self::MessageReaction),
        ("zap_inbound_message", Self::ZapInboundMessage),
        ("zap_delivery", Self::ZapDelivery),
        ("agent_fact", Self::AgentFact),
        ("agent_run", Self::AgentRun),
        ("ai_usage", Self::AiUsage),
    ];

    /// The kind a `#[model]` keyword names.
    pub(super) fn of(path: &syn::Path) -> Option<Self> {
        Self::KEYWORDS
            .iter()
            .find(|(keyword, _)| path.is_ident(keyword))
            .map(|(_, kind)| *kind)
    }

    /// Every keyword as a sentence lists them: `a, b or c`.
    pub(super) fn listed() -> String {
        let keywords: Vec<&str> = Self::KEYWORDS.iter().map(|(keyword, _)| *keyword).collect();
        match keywords.split_last() {
            Some((last, others)) => format!("{} or {last}", others.join(", ")),
            None => String::new(),
        }
    }
}

/// The columns of `BaseWebhookEventModel`.
fn webhook_event_fields(datetime: &TokenStream2, json: &TokenStream2) -> syn::Result<Vec<Field>> {
    Ok(vec![
        field(
            quote! { #[doc = "Who sent the event."] #[sea_orm(column_type = "String(StringLen::N(64))")] pub provider: String },
        )?,
        field(
            quote! { #[doc = "The provider's event id, stable across retries."] #[sea_orm(column_type = "String(StringLen::N(255))")] pub external_id: String },
        )?,
        field(
            quote! { #[doc = "The provider's event type, as delivered."] #[sea_orm(indexed, column_type = "String(StringLen::N(128))")] pub event_type: String },
        )?,
        field(
            quote! { #[doc = "The event body."] #[sea_orm(column_type = "Json")] pub payload: #json },
        )?,
        field(
            quote! { #[doc = "Lifecycle status (`WebhookEventStatusEnum` value)."] #[sea_orm(indexed, column_type = "String(StringLen::N(16))")] pub status: String },
        )?,
        field(quote! { #[doc = "Processing attempts made so far."] pub attempts: i32 })?,
        field(
            quote! { #[doc = "Attempt budget before the event is marked failed."] pub max_attempts: i32 },
        )?,
        field(
            quote! { #[doc = "Earliest time the sweep may claim this row (retry backoff)."] #[sea_orm(indexed)] pub available_at: #datetime },
        )?,
        field(
            quote! { #[doc = "When the current attempt was claimed."] pub started_at: Option<#datetime> },
        )?,
        field(
            quote! { #[doc = "When the handler's transaction committed."] pub processed_at: Option<#datetime> },
        )?,
        field(
            quote! { #[doc = "The last processing error, for triage."] #[sea_orm(column_type = "Text", nullable)] pub last_error: Option<String> },
        )?,
    ])
}

/// The columns of an SDK table kind, in the Python declaration order.
pub(super) fn table_fields(
    kind: TableKind,
    audit_request: bool,
    sea_orm: &TokenStream2,
) -> syn::Result<Vec<Field>> {
    let datetime = quote!(#sea_orm::prelude::ChronoDateTimeUtc);
    let json = quote!(#sea_orm::prelude::Json);
    let uuid = quote!(#sea_orm::prelude::Uuid);
    let mut fields: Vec<Field> = Vec::new();
    if audit_request {
        fields.extend([
            field(quote! { #[doc = "Domain event name (`consent.granted`), or `None`."] #[sea_orm(indexed, column_type = "String(StringLen::N(128))", nullable)] pub event: Option<String> })?,
            field(quote! { #[doc = "Client IP of the request behind the change, or `None`."] #[sea_orm(column_type = "String(StringLen::N(64))", nullable)] pub ip: Option<String> })?,
            field(quote! { #[doc = "User-Agent of the request behind the change, or `None`."] #[sea_orm(column_type = "String(StringLen::N(512))", nullable)] pub user_agent: Option<String> })?,
        ]);
    }
    match kind {
        TableKind::AuditLog => fields.extend([
            field(quote! { #[doc = "Changed model name (`UserModel`)."] #[sea_orm(indexed, column_type = "String(StringLen::N(255))")] pub entity: String })?,
            field(quote! { #[doc = "Changed row id, stored as text."] #[sea_orm(indexed, column_type = "String(StringLen::N(64))")] pub entity_id: String })?,
            field(quote! { #[doc = "Mutation kind (`AuditActionEnum` value)."] #[sea_orm(indexed, column_type = "String(StringLen::N(16))")] pub action: String })?,
            field(quote! { #[doc = "Who performed the change, or `None` for system/anonymous."] #[sea_orm(indexed, column_type = "String(StringLen::N(255))", nullable)] pub actor: Option<String> })?,
            field(quote! { #[doc = "Before/after diff of the change."] #[sea_orm(column_type = "Json")] pub changes: #json })?,
            field(quote! { #[doc = "Optional extra metadata (request id, reason)."] #[sea_orm(column_type = "Json", nullable)] pub context: Option<#json> })?,
        ]),
        TableKind::Outbox => fields.extend([
            field(quote! { #[doc = "Destination topic / queue / routing key of the event."] #[sea_orm(indexed, column_type = "String(StringLen::N(255))")] pub topic: String })?,
            field(quote! { #[doc = "Event body."] #[sea_orm(column_type = "Json")] pub payload: #json })?,
            field(quote! { #[doc = "Lifecycle status (`OutboxStatusEnum` value)."] #[sea_orm(indexed, column_type = "String(StringLen::N(16))")] pub status: String })?,
            field(quote! { #[doc = "Number of publish attempts made so far."] pub attempts: i32 })?,
            field(quote! { #[doc = "Attempt budget before the row is marked failed."] pub max_attempts: i32 })?,
            field(quote! { #[doc = "Earliest time the relay may pick this row (retry backoff)."] #[sea_orm(indexed)] pub available_at: #datetime })?,
            field(quote! { #[doc = "When the event was published, or `None` while unpublished."] pub sent_at: Option<#datetime> })?,
            field(quote! { #[doc = "The last publish error message, for triage."] #[sea_orm(column_type = "Text", nullable)] pub last_error: Option<String> })?,
        ]),
        TableKind::WebhookEvent => fields.extend(webhook_event_fields(&datetime, &json)?),
        TableKind::EventLog
        | TableKind::EventStream
        | TableKind::EventSnapshot
        | TableKind::ProjectionCheckpoint => {
            fields.extend(event_fields(kind, &datetime, &json)?);
        }
        TableKind::Comment => fields.extend([
            field(quote! { #[doc = "The kind of target commented on (`\"product\"`)."] #[sea_orm(indexed, column_type = "String(StringLen::N(64))")] pub target_type: String })?,
            field(quote! { #[doc = "The id of the target within its type."] #[sea_orm(indexed)] pub target_id: #uuid })?,
            field(quote! { #[doc = "The comment author; the service declares the FK."] #[sea_orm(indexed)] pub author_id: #uuid })?,
            field(quote! { #[doc = "The comment text."] #[sea_orm(column_type = "Text")] pub body: String })?,
            field(quote! { #[doc = "Parent comment id for a threaded reply, or `None`."] #[sea_orm(indexed, nullable)] pub parent_id: Option<#uuid> })?,
        ]),
        TableKind::Rating => fields.extend([
            field(quote! { #[doc = "The kind of target rated (`\"product\"`)."] #[sea_orm(indexed, column_type = "String(StringLen::N(64))")] pub target_type: String })?,
            field(quote! { #[doc = "The id of the target within its type."] #[sea_orm(indexed)] pub target_id: #uuid })?,
            field(quote! { #[doc = "The rating user; the service declares the FK."] #[sea_orm(indexed)] pub user_id: #uuid })?,
            field(quote! { #[doc = "Star score, an integer in `0..=5`."] pub stars: i16 })?,
        ]),
        TableKind::AppError => fields.extend([
            field(quote! { #[doc = "The error code the app emits, at most 120 characters."] #[sea_orm(indexed, column_type = "String(StringLen::N(120))")] pub code: String })?,
            field(quote! { #[doc = "The message or stack trace."] #[sea_orm(column_type = "Text")] pub message: String })?,
            field(quote! { #[doc = "An `AppErrorSeverityEnum` value; the column defaults to `error`."] #[sea_orm(indexed, nullable, default_value = "error", column_type = "String(StringLen::N(20))")] pub severity: Option<String> })?,
            field(quote! { #[doc = "An `AppPlatformEnum` value."] #[sea_orm(indexed, column_type = "String(StringLen::N(20))")] pub platform: String })?,
            field(quote! { #[doc = "The device's operating system version."] #[sea_orm(nullable, column_type = "String(StringLen::N(200))")] pub os_version: Option<String> })?,
            field(quote! { #[doc = "The application version or build."] #[sea_orm(indexed, nullable, column_type = "String(StringLen::N(200))")] pub app_version: Option<String> })?,
            field(quote! { #[doc = "The device model."] #[sea_orm(nullable, column_type = "String(StringLen::N(200))")] pub device_model: Option<String> })?,
            field(quote! { #[doc = "An anonymous device identifier."] #[sea_orm(nullable, column_type = "String(StringLen::N(200))")] pub device_id: Option<String> })?,
            field(quote! { #[doc = "The user authenticated at the moment of the error; the service declares the FK (`ON DELETE SET NULL`)."] #[sea_orm(indexed, nullable)] pub user_id: Option<#uuid> })?,
        ]),
        TableKind::ArtifactVersion => fields.extend([
            field(quote! { #[doc = "Logical artifact key; many versions share one name."] #[sea_orm(indexed, column_type = "String(StringLen::N(128))")] pub name: String })?,
            field(quote! { #[doc = "Opaque version label for this upload."] #[sea_orm(column_type = "String(StringLen::N(64))")] pub version: String })?,
            field(quote! { #[doc = "Object-storage key of the uploaded bytes (immutable)."] #[sea_orm(column_type = "String(StringLen::N(512))")] pub file_key: String })?,
            field(quote! { #[doc = "Whether this version is the one currently served for its name."] pub is_current: bool })?,
        ]),
        TableKind::WalletEntry | TableKind::ManualPayout => {
            fields.extend(money_fields(kind, &datetime, &uuid)?);
        }
        TableKind::Conversation
        | TableKind::ConversationParticipant
        | TableKind::Message
        | TableKind::MessageAttachment
        | TableKind::MessageReaction => {
            fields.extend(chat_fields(kind, &datetime, &json, &uuid)?);
        }
        TableKind::ZapInboundMessage | TableKind::ZapDelivery => {
            fields.extend(zap_fields(kind)?);
        }
        TableKind::AgentFact | TableKind::AgentRun => {
            fields.extend(agent_fields(kind, &json)?);
        }
        TableKind::AiUsage => fields.extend(ai_usage_fields(&uuid)?),
    }
    Ok(fields)
}

/// The columns of the event store's table kinds.
fn event_fields(
    kind: TableKind,
    datetime: &TokenStream2,
    json: &TokenStream2,
) -> syn::Result<Vec<Field>> {
    let mut fields: Vec<Field> = Vec::new();
    match kind {
        TableKind::EventLog => fields.extend([
            field(quote! { #[doc = "Store-wide position, assigned in commit order."] #[sea_orm(unique)] pub position: i64 })?,
            field(quote! { #[doc = "The stream the event belongs to."] #[sea_orm(column_type = "String(StringLen::N(255))")] pub stream_id: String })?,
            field(quote! { #[doc = "0-based version within the stream."] pub version: i32 })?,
            field(quote! { #[doc = "Registered event type name."] #[sea_orm(indexed, column_type = "String(StringLen::N(255))")] pub event_type: String })?,
            field(quote! { #[doc = "The event payload."] #[sea_orm(column_type = "Json")] pub data: #json })?,
            field(quote! { #[doc = "Correlation id from the event metadata."] #[sea_orm(indexed, column_type = "String(StringLen::N(255))", nullable)] pub correlation_id: Option<String> })?,
            field(quote! { #[doc = "Causation id from the event metadata."] #[sea_orm(column_type = "String(StringLen::N(255))", nullable)] pub causation_id: Option<String> })?,
            field(quote! { #[doc = "Remaining event metadata."] #[sea_orm(column_type = "Json")] pub extra: #json })?,
            field(quote! { #[doc = "When the store recorded the event."] pub recorded_at: #datetime })?,
        ]),
        TableKind::EventStream => fields.extend([
            field(quote! { #[doc = "The stream id."] #[sea_orm(unique, column_type = "String(StringLen::N(255))")] pub stream_id: String })?,
            field(quote! { #[doc = "The stream's last 0-based version."] pub version: i32 })?,
        ]),
        TableKind::EventSnapshot => fields.extend([
            field(quote! { #[doc = "The stream id."] #[sea_orm(unique, column_type = "String(StringLen::N(255))")] pub stream_id: String })?,
            field(quote! { #[doc = "Last version folded into the state."] pub version: i32 })?,
            field(quote! { #[doc = "The folded aggregate state."] #[sea_orm(column_type = "Json")] pub state: #json })?,
        ]),
        TableKind::ProjectionCheckpoint => fields.extend([
            field(quote! { #[doc = "The projection name."] #[sea_orm(unique, column_type = "String(StringLen::N(255))")] pub name: String })?,
            field(quote! { #[doc = "Last `$all` position processed."] pub position: i64 })?,
        ]),
        _ => {}
    }
    Ok(fields)
}

/// The columns of the wallet's table kinds: `wallet_entry` and
/// `manual_payout`.
fn money_fields(
    kind: TableKind,
    datetime: &TokenStream2,
    uuid: &TokenStream2,
) -> syn::Result<Vec<Field>> {
    let mut fields: Vec<Field> = Vec::new();
    match kind {
        TableKind::WalletEntry => fields.extend([
            field(quote! { #[doc = "The wallet owner; the service declares the FK (`ON DELETE RESTRICT`)."] #[sea_orm(indexed)] pub user_id: #uuid })?,
            field(quote! { #[doc = "What the movement is (`\"SALE\"`, `\"WITHDRAW\"`)."] #[sea_orm(indexed, column_type = "String(StringLen::N(64))")] pub kind: String })?,
            field(quote! { #[doc = "Signed amount in cents: positive credit, negative debit."] pub amount_cents: i64 })?,
            field(quote! { #[doc = "Balance in cents right after this movement."] pub balance_after_cents: i64 })?,
            field(quote! { #[doc = "When a credit becomes withdrawable."] #[sea_orm(indexed)] pub available_at: #datetime })?,
            field(quote! { #[doc = "Statement line."] #[sea_orm(column_type = "String(StringLen::N(255))")] pub description: String })?,
            field(quote! { #[doc = "What the movement refers to."] #[sea_orm(nullable, column_type = "String(StringLen::N(64))")] pub reference_type: Option<String> })?,
            field(quote! { #[doc = "Id of the reference, as text."] #[sea_orm(indexed, nullable, column_type = "String(StringLen::N(128))")] pub reference_id: Option<String> })?,
        ]),
        TableKind::ManualPayout => fields.extend([
            field(quote! { #[doc = "The wallet owner; the service declares the FK (`ON DELETE RESTRICT`)."] #[sea_orm(indexed)] pub user_id: #uuid })?,
            field(quote! { #[doc = "The amount debited and to be sent, in cents."] pub amount_cents: i64 })?,
            field(quote! { #[doc = "The destination key, masked; the full key is in the e-mail."] #[sea_orm(column_type = "String(StringLen::N(64))")] pub pix_key_masked: String })?,
            field(quote! { #[doc = "The kind of key (`email`, `cpf`...)."] #[sea_orm(column_type = "String(StringLen::N(16))")] pub pix_key_type: String })?,
            field(quote! { #[doc = "The withdrawal's id, also the ledger line's `reference_id`."] #[sea_orm(unique, column_type = "String(StringLen::N(128))")] pub correlation_id: String })?,
            field(quote! { #[doc = "A `ManualPayoutStatusEnum` value."] #[sea_orm(indexed, column_type = "String(StringLen::N(16))")] pub status: String })?,
            field(quote! { #[doc = "Storage key of the receipt."] #[sea_orm(nullable, column_type = "String(StringLen::N(512))")] pub receipt_key: Option<String> })?,
            field(quote! { #[doc = "When it was marked paid."] #[sea_orm(nullable)] pub completed_at: Option<#datetime> })?,
            field(quote! { #[doc = "Who marked it paid."] #[sea_orm(nullable, column_type = "String(StringLen::N(128))")] pub completed_by: Option<String> })?,
            field(quote! { #[doc = "The Pix end-to-end id."] #[sea_orm(nullable, column_type = "String(StringLen::N(64))")] pub end_to_end_id: Option<String> })?,
            field(quote! { #[doc = "Why it was refused."] #[sea_orm(nullable, column_type = "String(StringLen::N(512))")] pub rejection_reason: Option<String> })?,
            field(quote! { #[doc = "When it was refused."] #[sea_orm(nullable)] pub rejected_at: Option<#datetime> })?,
            field(quote! { #[doc = "Who refused it."] #[sea_orm(nullable, column_type = "String(StringLen::N(128))")] pub rejected_by: Option<String> })?,
        ]),
        _ => {}
    }
    Ok(fields)
}

/// The columns of the chat's table kinds. The foreign keys
/// `make_*_model` adds are the service's to declare, as with every other
/// kind.
fn chat_fields(
    kind: TableKind,
    datetime: &TokenStream2,
    json: &TokenStream2,
    uuid: &TokenStream2,
) -> syn::Result<Vec<Field>> {
    let mut fields: Vec<Field> = Vec::new();
    match kind {
        TableKind::Conversation => fields.extend([
            field(quote! { #[doc = "A `ConversationKindEnum` value: a direct thread or a group."] #[sea_orm(indexed, column_type = "String(StringLen::N(16))")] pub kind: String })?,
            field(quote! { #[doc = "Optional conversation title (group name)."] #[sea_orm(nullable, column_type = "String(StringLen::N(255))")] pub title: Option<String> })?,
            field(quote! { #[doc = "The group's subject text."] #[sea_orm(nullable, column_type = "String(StringLen::N(512))")] pub description: Option<String> })?,
            field(quote! { #[doc = "Storage key of the group picture."] #[sea_orm(nullable, column_type = "String(StringLen::N(512))")] pub avatar_path: Option<String> })?,
            field(quote! { #[doc = "The user who opened the conversation; the service declares the FK (`ON DELETE SET NULL`)."] #[sea_orm(indexed, nullable)] pub created_by: Option<#uuid> })?,
            field(quote! { #[doc = "Timestamp of the newest message, denormalized for ordering."] #[sea_orm(indexed, nullable)] pub last_message_at: Option<#datetime> })?,
            field(quote! { #[doc = "Id of the newest message. Not an FK, to keep deletes cheap."] #[sea_orm(nullable)] pub last_message_id: Option<#uuid> })?,
        ]),
        TableKind::ConversationParticipant => fields.extend([
            field(quote! { #[doc = "The conversation; the service declares the FK (`ON DELETE CASCADE`)."] #[sea_orm(indexed)] pub conversation_id: #uuid })?,
            field(quote! { #[doc = "The participant user; the service declares the FK (`ON DELETE CASCADE`)."] #[sea_orm(indexed)] pub user_id: #uuid })?,
            field(quote! { #[doc = "A `ParticipantRoleEnum` value."] #[sea_orm(column_type = "String(StringLen::N(16))")] pub role: String })?,
            field(quote! { #[doc = "When the membership started."] #[sea_orm(nullable)] pub joined_at: Option<#datetime> })?,
            field(quote! { #[doc = "When the membership ended, or `None` while active."] #[sea_orm(nullable)] pub left_at: Option<#datetime> })?,
            field(quote! { #[doc = "Earliest message this participant may read; `None` is all."] #[sea_orm(nullable)] pub history_from: Option<#datetime> })?,
            field(quote! { #[doc = "Notifications suppressed until this instant."] #[sea_orm(nullable)] pub muted_until: Option<#datetime> })?,
            field(quote! { #[doc = "Whether this user pinned the thread."] pub is_pinned: bool })?,
            field(quote! { #[doc = "Whether this user archived the thread."] pub is_archived: bool })?,
            field(quote! { #[doc = "Read watermark: messages at or before this are read."] #[sea_orm(nullable)] pub last_read_at: Option<#datetime> })?,
            field(quote! { #[doc = "The message that moved the read watermark."] #[sea_orm(nullable)] pub last_read_message_id: Option<#uuid> })?,
            field(quote! { #[doc = "Delivery watermark."] #[sea_orm(nullable)] pub last_delivered_at: Option<#datetime> })?,
        ]),
        TableKind::Message => fields.extend([
            field(quote! { #[doc = "The owning conversation; the service declares the FK (`ON DELETE CASCADE`)."] #[sea_orm(indexed)] pub conversation_id: #uuid })?,
            field(quote! { #[doc = "The sending user; the service declares the FK (`ON DELETE CASCADE`)."] #[sea_orm(indexed)] pub sender_id: #uuid })?,
            field(quote! { #[doc = "A `MessageKindEnum` value."] #[sea_orm(column_type = "String(StringLen::N(16))")] pub kind: String })?,
            field(quote! { #[doc = "The message text, or the caption of a media message."] #[sea_orm(column_type = "Text")] pub body: String })?,
            field(quote! { #[doc = "Sender-generated id making a retried send idempotent."] #[sea_orm(nullable, column_type = "String(StringLen::N(64))")] pub client_id: Option<String> })?,
            field(quote! { #[doc = "The message replied to; the service declares the FK (`ON DELETE SET NULL`)."] #[sea_orm(indexed, nullable)] pub reply_to_id: Option<#uuid> })?,
            field(quote! { #[doc = "The original of a forward; the service declares the FK (`ON DELETE SET NULL`)."] #[sea_orm(nullable)] pub forwarded_from_id: Option<#uuid> })?,
            field(quote! { #[doc = "How many hops this content has been forwarded."] pub forward_score: i16 })?,
            field(quote! { #[doc = "When the body was last edited."] #[sea_orm(nullable)] pub edited_at: Option<#datetime> })?,
            field(quote! { #[doc = "When the message was deleted for everyone."] #[sea_orm(nullable)] pub revoked_at: Option<#datetime> })?,
            field(quote! { #[doc = "Kind-specific structured data (location, contact, system event)."] #[sea_orm(column_type = "Json", nullable)] pub payload: Option<#json> })?,
        ]),
        TableKind::MessageAttachment => fields.extend([
            field(quote! { #[doc = "The owning message, or `None` while unclaimed; the service declares the FK (`ON DELETE CASCADE`)."] #[sea_orm(indexed, nullable)] pub message_id: Option<#uuid> })?,
            field(quote! { #[doc = "The user who uploaded the file."] #[sea_orm(indexed, nullable)] pub uploader_id: Option<#uuid> })?,
            field(quote! { #[doc = "Order within the message, 0-based."] pub position: i16 })?,
            field(quote! { #[doc = "Storage key of the stored file."] #[sea_orm(column_type = "String(StringLen::N(512))")] pub storage_key: String })?,
            field(quote! { #[doc = "Storage key of the generated preview."] #[sea_orm(nullable, column_type = "String(StringLen::N(512))")] pub thumbnail_key: Option<String> })?,
            field(quote! { #[doc = "Original filename, shown for documents."] #[sea_orm(column_type = "String(StringLen::N(255))")] pub filename: String })?,
            field(quote! { #[doc = "Content type sniffed from the bytes, not the client's claim."] #[sea_orm(column_type = "String(StringLen::N(128))")] pub mime_type: String })?,
            field(quote! { #[doc = "Size of the stored object, in bytes."] pub size_bytes: i32 })?,
            field(quote! { #[doc = "Pixel width."] #[sea_orm(nullable)] pub width: Option<i32> })?,
            field(quote! { #[doc = "Pixel height."] #[sea_orm(nullable)] pub height: Option<i32> })?,
            field(quote! { #[doc = "Duration in milliseconds."] #[sea_orm(nullable)] pub duration_ms: Option<i32> })?,
            field(quote! { #[doc = "Normalized amplitude buckets (0-100) for a voice note."] #[sea_orm(column_type = "Json", nullable)] pub waveform: Option<#json> })?,
        ]),
        TableKind::MessageReaction => fields.extend([
            field(quote! { #[doc = "The reacted message; the service declares the FK (`ON DELETE CASCADE`)."] #[sea_orm(indexed)] pub message_id: #uuid })?,
            field(quote! { #[doc = "The reacting user; the service declares the FK (`ON DELETE CASCADE`)."] #[sea_orm(indexed)] pub user_id: #uuid })?,
            field(quote! { #[doc = "The emoji, stored as text."] #[sea_orm(column_type = "String(StringLen::N(16))")] pub emoji: String })?,
        ]),
        _ => {}
    }
    Ok(fields)
}

/// The columns of a zap-api table kind.
fn zap_fields(kind: TableKind) -> syn::Result<Vec<Field>> {
    Ok(match kind {
        TableKind::ZapInboundMessage => vec![
            field(
                quote! { #[doc = "The WhatsApp message id; its `UNIQUE` is the claim."] #[sea_orm(unique, column_type = "String(StringLen::N(128))")] pub message_id: String },
            )?,
            field(
                quote! { #[doc = "The sender's number, digits only; `None` when there is no one to answer."] #[sea_orm(indexed, nullable, column_type = "String(StringLen::N(32))")] pub chat_key: Option<String> },
            )?,
            field(
                quote! { #[doc = "The sender's display name, when sent."] #[sea_orm(nullable, column_type = "String(StringLen::N(255))")] pub push_name: Option<String> },
            )?,
            field(
                quote! { #[doc = "The text or caption, when there is one."] #[sea_orm(nullable, column_type = "Text")] pub text: Option<String> },
            )?,
            field(
                quote! { #[doc = "A `ZapInboundMediaTypeEnum` value, when the message carries media."] #[sea_orm(nullable, column_type = "String(StringLen::N(16))")] pub media_type: Option<String> },
            )?,
        ],
        TableKind::ZapDelivery => vec![
            field(
                quote! { #[doc = "The gateway's outbox row id, the `id` of every status callback."] #[sea_orm(unique, column_type = "String(StringLen::N(64))")] pub outbound_id: String },
            )?,
            field(
                quote! { #[doc = "The recipient, digits only."] #[sea_orm(indexed, column_type = "String(StringLen::N(32))")] pub chat_key: String },
            )?,
            field(
                quote! { #[doc = "The key the send went out with, or `None` on a row a callback created."] #[sea_orm(unique, nullable, column_type = "String(StringLen::N(255))")] pub idempotency_key: Option<String> },
            )?,
            field(
                quote! { #[doc = "An `AcceptedResponseStatus` value, only ever moved forward."] #[sea_orm(column_type = "String(StringLen::N(16))")] pub status: String },
            )?,
            field(
                quote! { #[doc = "Why the send failed, on `failed`."] #[sea_orm(nullable, column_type = "Text")] pub error: Option<String> },
            )?,
        ],
        _ => Vec::new(),
    })
}

/// The columns of an agent table kind. `run_id` and `owner` are not in
/// Python's `BaseAgentRunModel`; both are nullable, so the Python SDK can
/// write to the same table.
fn agent_fields(kind: TableKind, json: &TokenStream2) -> syn::Result<Vec<Field>> {
    Ok(match kind {
        TableKind::AgentFact => vec![
            field(
                quote! { #[doc = "The fact's stable identifier."] #[sea_orm(indexed, column_type = "String(StringLen::N(255))")] pub key: String },
            )?,
            field(
                quote! { #[doc = "What is believed."] #[sea_orm(column_type = "Text")] pub value: String },
            )?,
            field(
                quote! { #[doc = "Who or what the fact is about."] #[sea_orm(indexed, nullable, column_type = "String(StringLen::N(255))")] pub subject: Option<String> },
            )?,
            field(quote! { #[doc = "Unix timestamp of the last write."] pub written_at: f64 })?,
        ],
        TableKind::AgentRun => vec![
            field(
                quote! { #[doc = "The agent's name."] #[sea_orm(indexed, column_type = "String(StringLen::N(255))")] pub agent: String },
            )?,
            field(
                quote! { #[doc = "What the agent was asked to do."] #[sea_orm(column_type = "Text")] pub goal: String },
            )?,
            field(
                quote! { #[doc = "The final answer."] #[sea_orm(column_type = "Text")] pub output: String },
            )?,
            field(
                quote! { #[doc = "Why the run ended (`StopReasonEnum` value)."] #[sea_orm(indexed, column_type = "String(StringLen::N(32))")] pub stop_reason: String },
            )?,
            field(quote! { #[doc = "Total wall-clock duration."] pub seconds: f64 })?,
            field(quote! { #[doc = "How many steps the trace holds."] pub step_count: i32 })?,
            field(
                quote! { #[doc = "The trace, as JSON."] #[sea_orm(column_type = "Json")] pub steps: #json },
            )?,
            field(
                quote! { #[doc = "Names of the artifacts the run produced."] #[sea_orm(column_type = "Json")] pub artifact_names: #json },
            )?,
            field(
                quote! { #[doc = "The id of the run; `None` on a row Python wrote."] #[sea_orm(indexed, nullable, column_type = "String(StringLen::N(64))")] pub run_id: Option<String> },
            )?,
            field(
                quote! { #[doc = "Whose run it is, or `None`."] #[sea_orm(indexed, nullable, column_type = "String(StringLen::N(255))")] pub owner: Option<String> },
            )?,
        ],
        _ => Vec::new(),
    })
}

/// The columns of `BaseAIUsageModel`.
fn ai_usage_fields(uuid: &TokenStream2) -> syn::Result<Vec<Field>> {
    Ok(vec![
        field(
            quote! { #[doc = "Who the call is billed to; `None` for system calls."] #[sea_orm(indexed, nullable)] pub subject_id: Option<#uuid> },
        )?,
        field(
            quote! { #[doc = "Which capability spent it; `None` on duration-only rows."] #[sea_orm(indexed, nullable, column_type = "String(StringLen::N(64))")] pub service: Option<String> },
        )?,
        field(
            quote! { #[doc = "Which model answered."] #[sea_orm(nullable, column_type = "String(StringLen::N(128))")] pub model: Option<String> },
        )?,
        field(quote! { #[doc = "Prompt tokens."] pub input_tokens: i32 })?,
        field(quote! { #[doc = "Generated tokens."] pub output_tokens: i32 })?,
        field(quote! { #[doc = "Tokens the provider bills for the call."] pub total_tokens: i32 })?,
        field(
            quote! { #[doc = "Wall-clock seconds, for local inference with no token bill."] #[sea_orm(nullable)] pub duration_seconds: Option<f64> },
        )?,
        field(
            quote! { #[doc = "Cached-prefix slice of `input_tokens`; `None` on rows older than the column."] #[sea_orm(nullable)] pub cache_hit_tokens: Option<i32> },
        )?,
    ])
}

/// `impl BaseAiUsageModel for Entity`, for `#[model(ai_usage)]`.
fn ai_usage_impl() -> TokenStream2 {
    quote! {
        impl ::tempest_rust_sdk::genai::BaseAiUsageModel for Entity {
            fn subject_id_column() -> Column {
                Column::SubjectId
            }

            fn service_column() -> Column {
                Column::Service
            }

            fn input_tokens_column() -> Column {
                Column::InputTokens
            }

            fn output_tokens_column() -> Column {
                Column::OutputTokens
            }

            fn total_tokens_column() -> Column {
                Column::TotalTokens
            }

            fn duration_seconds_column() -> Column {
                Column::DurationSeconds
            }

            fn cache_hit_tokens_column() -> Column {
                Column::CacheHitTokens
            }
        }
    }
}

/// The marker trait `impl` of an SDK table kind.
pub(super) fn table_impl(kind: Option<TableKind>) -> TokenStream2 {
    let path = match kind {
        None => return quote!(),
        Some(TableKind::AuditLog) => quote!(::tempest_rust_sdk::db::BaseAuditLogModel),
        Some(TableKind::Outbox) => quote!(::tempest_rust_sdk::db::BaseOutboxModel),
        Some(TableKind::WebhookEvent) => quote!(::tempest_rust_sdk::db::BaseWebhookEventModel),
        Some(TableKind::EventLog) => quote!(::tempest_rust_sdk::eventsourcing::BaseEventModel),
        Some(TableKind::EventStream) => {
            quote!(::tempest_rust_sdk::eventsourcing::BaseEventStreamModel)
        }
        Some(TableKind::EventSnapshot) => {
            quote!(::tempest_rust_sdk::eventsourcing::BaseEventSnapshotModel)
        }
        Some(TableKind::ProjectionCheckpoint) => {
            quote!(::tempest_rust_sdk::eventsourcing::BaseProjectionCheckpointModel)
        }
        Some(TableKind::Comment) => quote!(::tempest_rust_sdk::reviews::BaseCommentModel),
        Some(TableKind::Rating) => quote!(::tempest_rust_sdk::reviews::BaseRatingModel),
        Some(TableKind::AppError) => quote!(::tempest_rust_sdk::app_errors::BaseAppErrorModel),
        Some(TableKind::Conversation) => quote!(::tempest_rust_sdk::chat::BaseConversationModel),
        Some(TableKind::ConversationParticipant) => {
            quote!(::tempest_rust_sdk::chat::BaseConversationParticipantModel)
        }
        Some(TableKind::Message) => quote!(::tempest_rust_sdk::chat::BaseMessageModel),
        Some(TableKind::MessageAttachment) => {
            quote!(::tempest_rust_sdk::chat::BaseMessageAttachmentModel)
        }
        Some(TableKind::MessageReaction) => {
            quote!(::tempest_rust_sdk::chat::BaseMessageReactionModel)
        }
        Some(TableKind::ZapInboundMessage) => {
            quote!(::tempest_rust_sdk::integrations::messaging::zap::ZapInboundMessageMixin)
        }
        Some(TableKind::ZapDelivery) => {
            quote!(::tempest_rust_sdk::integrations::messaging::zap::ZapDeliveryMixin)
        }
        Some(TableKind::AgentFact) => quote!(::tempest_rust_sdk::agents::BaseFactModel),
        Some(TableKind::AgentRun) => quote!(::tempest_rust_sdk::agents::BaseAgentRunModel),
        Some(TableKind::AiUsage) => return ai_usage_impl(),
        Some(TableKind::WalletEntry) => {
            return quote! {
                impl ::tempest_rust_sdk::wallet::BaseWalletEntryModel for Entity {
                    fn user_id_column() -> Column {
                        Column::UserId
                    }

                    fn amount_cents_column() -> Column {
                        Column::AmountCents
                    }

                    fn available_at_column() -> Column {
                        Column::AvailableAt
                    }
                }
            };
        }
        Some(TableKind::ManualPayout) => {
            return quote! {
                impl ::tempest_rust_sdk::wallet::BaseManualPayoutModel for Entity {
                    fn status_column() -> Column {
                        Column::Status
                    }

                    fn receipt_key_column() -> Column {
                        Column::ReceiptKey
                    }

                    fn payout_of(model: &Model) -> ::tempest_rust_sdk::wallet::ManualPayoutRow {
                        ::tempest_rust_sdk::wallet::ManualPayoutRow {
                            id: model.id,
                            user_id: model.user_id,
                            amount_cents: model.amount_cents,
                            correlation_id: model.correlation_id.clone(),
                            status: model.status.clone(),
                        }
                    }
                }
            };
        }
        Some(TableKind::ArtifactVersion) => {
            return quote! {
                impl ::tempest_rust_sdk::artifacts::ArtifactVersionMixin for Entity {
                    fn name_column() -> Column {
                        Column::Name
                    }

                    fn is_current_column() -> Column {
                        Column::IsCurrent
                    }
                }
            };
        }
    };
    quote! {
        impl #path for Entity {}
    }
}
