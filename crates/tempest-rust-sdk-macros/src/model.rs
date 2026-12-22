//! The `#[model]` attribute: the port of the Python `BaseModel` mixins.

use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::meta::ParseNestedMeta;
use syn::parse::Parser;
use syn::{Expr, ExprArray, Field, Fields, ItemStruct, Lit, LitStr};

/// The arguments of `#[model(...)]`.
#[derive(Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one flag per #[model] keyword, as the attribute is written"
)]
struct ModelArgs {
    name: Option<LitStr>,
    integer_pk: bool,
    soft_delete: bool,
    custom_behavior: bool,
    user: bool,
    mfa: bool,
    wallet_balance: bool,
    br_location: bool,
    geo_point: bool,
    secret_columns: Vec<LitStr>,
    audit_redact: Vec<LitStr>,
    table: Option<TableKind>,
    audit_request: bool,
}

/// The SDK table a `#[model]` struct is, when it is one: the abstract
/// Python base it ports.
#[derive(Clone, Copy, PartialEq, Eq)]
enum TableKind {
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
}

impl TableKind {
    /// The `#[model]` keyword of each kind.
    const KEYWORDS: [(&'static str, Self); 20] = [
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
    ];
}

/// Read a `["a", "b"]` list of string literals.
fn string_list(meta: &ParseNestedMeta<'_>) -> syn::Result<Vec<LitStr>> {
    let array: ExprArray = meta.value()?.parse()?;
    let mut items: Vec<LitStr> = Vec::new();
    for element in array.elems {
        match element {
            Expr::Lit(literal) => match literal.lit {
                Lit::Str(text) => items.push(text),
                other => return Err(syn::Error::new_spanned(other, "expected a string")),
            },
            other => return Err(syn::Error::new_spanned(other, "expected a string")),
        }
    }
    Ok(items)
}

impl ModelArgs {
    /// Read one `key` or `key = value` argument.
    fn parse(&mut self, meta: &ParseNestedMeta<'_>) -> syn::Result<()> {
        if meta.path.is_ident("name") {
            self.name = Some(meta.value()?.parse()?);
        } else if meta.path.is_ident("integer_pk") {
            self.integer_pk = true;
        } else if meta.path.is_ident("soft_delete") {
            self.soft_delete = true;
        } else if meta.path.is_ident("custom_behavior") {
            self.custom_behavior = true;
        } else if meta.path.is_ident("user") {
            self.user = true;
        } else if meta.path.is_ident("mfa") {
            self.mfa = true;
        } else if meta.path.is_ident("wallet_balance") {
            self.wallet_balance = true;
        } else if meta.path.is_ident("br_location") {
            self.br_location = true;
        } else if meta.path.is_ident("geo_point") {
            self.geo_point = true;
        } else if meta.path.is_ident("secret_columns") {
            self.secret_columns.extend(string_list(meta)?);
        } else if meta.path.is_ident("audit_redact") {
            self.audit_redact.extend(string_list(meta)?);
        } else if meta.path.is_ident("audit_request") {
            self.audit_request = true;
        } else if let Some((_, kind)) = TableKind::KEYWORDS
            .iter()
            .find(|(keyword, _)| meta.path.is_ident(keyword))
        {
            if self.table.is_some() {
                return Err(meta.error("#[model] takes one table kind: audit_log, outbox, webhook_event, event_log, event_stream, event_snapshot, projection_checkpoint, comment, rating, app_error, artifact_version, wallet_entry, manual_payout, conversation, conversation_participant, message, message_attachment, message_reaction, zap_inbound_message or zap_delivery"));
            }
            self.table = Some(*kind);
        } else {
            return Err(meta.error(
                "unknown #[model] argument: expected name, integer_pk, soft_delete, custom_behavior, user, mfa, wallet_balance, br_location, geo_point, secret_columns, audit_redact, audit_log, audit_request, outbox, webhook_event, event_log, event_stream, event_snapshot, projection_checkpoint, comment, rating, app_error, artifact_version, wallet_entry, manual_payout, conversation, conversation_participant, message, message_attachment, message_reaction, zap_inbound_message or zap_delivery",
            ));
        }
        Ok(())
    }
}

/// Parse one field declaration written with `quote!`.
fn field(tokens: TokenStream2) -> syn::Result<Field> {
    Field::parse_named.parse2(tokens)
}

/// The columns `#[model(user)]` adds: Python's `BaseUserModel`.
fn user_fields(datetime: &TokenStream2) -> syn::Result<Vec<Field>> {
    Ok(vec![
        field(
            quote! { #[doc = "Login identifier, unique and lowercased."] #[sea_orm(unique)] pub email: String },
        )?,
        field(quote! { #[doc = "Bcrypt hash of the password."] pub hashed_password: String })?,
        field(
            quote! { #[doc = "Whether the account reaches the admin site."] pub is_admin: bool },
        )?,
        field(
            quote! { #[doc = "The most recent successful login."] pub last_login_at: Option<#datetime> },
        )?,
        field(
            quote! { #[doc = "When ownership of the current e-mail was proven."] pub email_verified_at: Option<#datetime> },
        )?,
    ])
}

/// The columns `#[model(user, mfa)]` adds: Python's `MFAMixin`.
fn mfa_fields(datetime: &TokenStream2) -> syn::Result<Vec<Field>> {
    Ok(vec![
        field(
            quote! { #[doc = "Base32 TOTP secret staged by enrollment; `None` until then."] pub totp_secret: Option<String> },
        )?,
        field(
            quote! { #[doc = "When enrollment was confirmed; `None` while MFA is not active."] pub totp_enabled_at: Option<#datetime> },
        )?,
        field(
            quote! { #[doc = "TOTP step of the last accepted code; a code at or below it is refused."] pub totp_last_step: Option<i32> },
        )?,
    ])
}

/// The columns `#[model(br_location)]` adds: Python's `BRLocationMixin`.
fn br_location_fields() -> syn::Result<Vec<Field>> {
    Ok(vec![
        field(
            quote! { #[doc = "Official IBGE name of the city."] #[sea_orm(column_type = "String(StringLen::N(64))", nullable)] pub city: Option<String> },
        )?,
        field(
            quote! { #[doc = "Two-letter acronym of the Brazilian state."] #[sea_orm(column_type = "String(StringLen::N(2))", nullable, indexed)] pub state: Option<String> },
        )?,
        field(
            quote! { #[doc = "Seven-digit IBGE code of the city."] #[sea_orm(nullable, indexed)] pub city_ibge_code: Option<i32> },
        )?,
    ])
}

/// `impl BrLocationMixin for Entity`, for `#[model(br_location)]`.
fn br_location_impl() -> TokenStream2 {
    quote! {
        impl ::tempest_rust_sdk::geo::BrLocationMixin for Entity {
            fn city_column() -> Column {
                Column::City
            }

            fn state_column() -> Column {
                Column::State
            }

            fn city_ibge_code_column() -> Column {
                Column::CityIbgeCode
            }
        }
    }
}

/// The columns `#[model(geo_point)]` adds: Python's `GeoPointMixin`.
fn geo_point_fields() -> syn::Result<Vec<Field>> {
    Ok(vec![
        field(quote! { #[doc = "Latitude in decimal degrees (WGS84)."] pub latitude: f64 })?,
        field(quote! { #[doc = "Longitude in decimal degrees (WGS84)."] pub longitude: f64 })?,
    ])
}

/// `impl GeoPointMixin for Entity` and `Model::coordinate`, for
/// `#[model(geo_point)]`.
fn geo_point_impl() -> TokenStream2 {
    quote! {
        impl ::tempest_rust_sdk::geo::GeoPointMixin for Entity {
            fn latitude_column() -> Column {
                Column::Latitude
            }

            fn longitude_column() -> Column {
                Column::Longitude
            }
        }

        impl Model {
            /// Return this row's point as a [`Coordinate`](::tempest_rust_sdk::geo::Coordinate).
            #[must_use]
            pub const fn coordinate(&self) -> ::tempest_rust_sdk::geo::Coordinate {
                ::tempest_rust_sdk::geo::Coordinate::new(self.latitude, self.longitude)
            }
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
fn table_fields(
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

/// The marker trait `impl` of an SDK table kind.
fn table_impl(kind: Option<TableKind>) -> TokenStream2 {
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

/// `impl BaseUserModel for Entity`, for `#[model(user)]`.
fn user_impl() -> TokenStream2 {
    quote! {
        impl ::tempest_rust_sdk::db::BaseUserModel for Entity {
            fn email_column() -> Column {
                Column::Email
            }

            fn hashed_password_column() -> Column {
                Column::HashedPassword
            }

            fn is_admin_column() -> Column {
                Column::IsAdmin
            }

            fn last_login_at_column() -> Column {
                Column::LastLoginAt
            }

            fn email_verified_at_column() -> Column {
                Column::EmailVerifiedAt
            }
        }
    }
}

/// The columns `#[model]` adds before the struct's own.
fn injected_fields(
    parsed: &ModelArgs,
    sea_orm: &TokenStream2,
    ident: &syn::Ident,
) -> syn::Result<Vec<Field>> {
    let datetime = quote!(#sea_orm::prelude::ChronoDateTimeUtc);
    let id: Field = if parsed.integer_pk {
        field(quote! { #[doc = "The primary key."] #[sea_orm(primary_key)] pub id: i64 })?
    } else {
        field(
            quote! { #[doc = "The primary key."] #[sea_orm(primary_key, auto_increment = false)] pub id: #sea_orm::prelude::Uuid },
        )?
    };
    let mut injected: Vec<Field> = vec![
        id,
        field(quote! { #[doc = "Whether the row is active."] pub is_active: bool })?,
        field(quote! { #[doc = "When the row was created."] pub created_at: #datetime })?,
        field(quote! { #[doc = "When the row last changed."] pub updated_at: #datetime })?,
    ];
    if parsed.soft_delete {
        injected.push(field(
            quote! { #[doc = "When the row was soft-deleted."] pub deleted_at: Option<#datetime> },
        )?);
    }
    if parsed.user {
        if parsed.integer_pk {
            return Err(syn::Error::new_spanned(
                ident,
                "#[model(user)] needs the UUID primary key of BaseUserModel",
            ));
        }
        injected.extend(user_fields(&datetime)?);
    }
    if parsed.mfa {
        if !parsed.user {
            return Err(syn::Error::new_spanned(
                ident,
                "#[model(mfa)] adds the MFAMixin columns to a user table: write #[model(..., user, mfa)]",
            ));
        }
        injected.extend(mfa_fields(&datetime)?);
    }
    if parsed.br_location {
        injected.extend(br_location_fields()?);
    }
    if parsed.geo_point {
        injected.extend(geo_point_fields()?);
    }
    if parsed.wallet_balance {
        injected.push(field(
            quote! { #[doc = "Wallet balance in integer cents."] #[sea_orm(default_value = 0)] pub wallet_cents: i64 },
        )?);
    }
    match parsed.table {
        Some(kind) => {
            if parsed.user {
                return Err(syn::Error::new_spanned(
                    ident,
                    "#[model] takes either user or an SDK table kind, not both",
                ));
            }
            if parsed.audit_request && kind != TableKind::AuditLog {
                return Err(syn::Error::new_spanned(
                    ident,
                    "#[model(audit_request)] adds the AuditRequestMixin columns to an audit table: write #[model(..., audit_log, audit_request)]",
                ));
            }
            injected.extend(table_fields(kind, parsed.audit_request, sea_orm)?);
        }
        None if parsed.audit_request => {
            return Err(syn::Error::new_spanned(
                ident,
                "#[model(audit_request)] adds the AuditRequestMixin columns to an audit table: write #[model(..., audit_log, audit_request)]",
            ));
        }
        None => {}
    }
    Ok(injected)
}

/// The column names in the order Python's mapper lists them
/// (`inspect(model).mapper.column_attrs`) for the class the model ports:
/// the model's own columns, then `BRLocationMixin`'s, then
/// `GeoPointMixin`'s, then `BaseUserModel`'s or the SDK table kind's, then
/// `BaseModel`'s, then `MFAMixin`'s, as
/// `class X(BRLocationMixin, GeoPointMixin, BaseUserModel, MFAMixin)` and
/// `class Y(BaseManualPayoutModel)` resolve them.
fn python_column_order(own: &[Field], injected: &[Field], parsed: &ModelArgs) -> Vec<LitStr> {
    const BASE: [&str; 5] = ["id", "is_active", "created_at", "updated_at", "deleted_at"];
    const MFA: [&str; 3] = ["totp_secret", "totp_enabled_at", "totp_last_step"];
    const BR: [&str; 3] = ["city", "state", "city_ibge_code"];
    const GEO_POINT: [&str; 2] = ["latitude", "longitude"];
    let name = |field: &Field| {
        field
            .ident
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default()
    };
    let injected_named = |keep: &dyn Fn(&str) -> bool| -> Vec<String> {
        injected
            .iter()
            .map(name)
            .filter(|column| keep(column))
            .collect()
    };
    let mut order: Vec<String> = own.iter().map(name).collect();
    if parsed.br_location {
        order.extend(injected_named(&|column| BR.contains(&column)));
    }
    if parsed.geo_point {
        order.extend(injected_named(&|column| GEO_POINT.contains(&column)));
    }
    if parsed.user || parsed.table.is_some() {
        order.extend(injected_named(&|column| {
            !BASE.contains(&column)
                && !MFA.contains(&column)
                && !BR.contains(&column)
                && !GEO_POINT.contains(&column)
        }));
    }
    order.extend(injected_named(&|column| BASE.contains(&column)));
    order.extend(injected_named(&|column| {
        !BASE.contains(&column)
            && !BR.contains(&column)
            && !GEO_POINT.contains(&column)
            && ((parsed.user && MFA.contains(&column)) || (!parsed.user && parsed.table.is_none()))
    }));
    order
        .iter()
        .map(|column| LitStr::new(column, proc_macro2::Span::call_site()))
        .collect()
}

/// Refuse an `audit_redact` name that is not a column of the model.
fn check_audit_redact(
    redact: &[LitStr],
    columns: &syn::punctuated::Punctuated<Field, syn::token::Comma>,
) -> syn::Result<()> {
    for redacted in redact {
        if !columns.iter().any(|column| {
            column
                .ident
                .as_ref()
                .is_some_and(|ident| *ident == redacted.value())
        }) {
            return Err(syn::Error::new_spanned(
                redacted,
                format!(
                    "audit_redact names a column the model does not have: {}",
                    redacted.value()
                ),
            ));
        }
    }
    Ok(())
}

/// Refuse a struct that declares a column `#[model]` injects.
fn check_no_redeclared<'a>(
    declared: impl IntoIterator<Item = &'a Field>,
    injected: &[Field],
) -> syn::Result<()> {
    for existing in declared {
        if let Some(ident) = &existing.ident
            && injected
                .iter()
                .any(|added| added.ident.as_ref() == Some(ident))
        {
            return Err(syn::Error::new_spanned(
                ident,
                "#[model] already declares this column",
            ));
        }
    }
    Ok(())
}

/// The trait impls of the flags that port a Python base class or mixin:
/// `user`, the SDK table kind, `br_location` and `geo_point`.
fn mixin_impls(parsed: &ModelArgs) -> TokenStream2 {
    let user_impl: TokenStream2 = if parsed.user { user_impl() } else { quote!() };
    let table_impl: TokenStream2 = table_impl(parsed.table);
    let br_location_impl: TokenStream2 = if parsed.br_location {
        br_location_impl()
    } else {
        quote!()
    };
    let geo_point_impl: TokenStream2 = if parsed.geo_point {
        geo_point_impl()
    } else {
        quote!()
    };
    quote! {
        #user_impl

        #table_impl

        #br_location_impl

        #geo_point_impl
    }
}

/// Expand `#[model(...)]` on a `SeaORM` `Model` struct.
pub fn expand(args: TokenStream2, item: TokenStream2) -> syn::Result<TokenStream2> {
    let mut parsed: ModelArgs = ModelArgs::default();
    syn::meta::parser(|meta| parsed.parse(&meta)).parse2(args)?;
    let mut model: ItemStruct = syn::parse2(item)?;
    let Some(name) = parsed.name.clone() else {
        return Err(syn::Error::new_spanned(
            &model.ident,
            "#[model] needs name = \"...\": the Python class name, used in \"<name> not found\"",
        ));
    };
    let Fields::Named(named) = &mut model.fields else {
        return Err(syn::Error::new_spanned(
            &model.ident,
            "#[model] goes on a struct with named fields",
        ));
    };
    let sea_orm = quote!(::tempest_rust_sdk::__private::sea_orm);
    let injected: Vec<Field> = injected_fields(&parsed, &sea_orm, &model.ident)?;
    check_no_redeclared(&named.named, &injected)?;
    let own: Vec<Field> = std::mem::take(&mut named.named).into_iter().collect();
    let column_order: Vec<LitStr> = python_column_order(&own, &injected, &parsed);
    named.named.extend(injected);
    named.named.extend(own);
    check_audit_redact(&parsed.audit_redact, &named.named)?;
    let audit_redact: &Vec<LitStr> = &parsed.audit_redact;
    let deleted_at = if parsed.soft_delete {
        quote!(Some(Column::DeletedAt))
    } else {
        quote!(None)
    };
    let stamp = if parsed.user {
        quote!(::tempest_rust_sdk::db::stamp_user::<Entity, Self>(
            self, insert
        ))
    } else {
        quote!(::tempest_rust_sdk::db::stamp::<Entity, Self>(self, insert))
    };
    let mixin_impls: TokenStream2 = mixin_impls(&parsed);
    let behavior = if parsed.custom_behavior {
        quote!()
    } else {
        quote! {
            #[#sea_orm::prelude::async_trait::async_trait]
            impl #sea_orm::ActiveModelBehavior for ActiveModel {
                async fn before_save<C>(self, _db: &C, insert: bool) -> Result<Self, #sea_orm::DbErr>
                where
                    C: #sea_orm::ConnectionTrait,
                {
                    Ok(#stamp)
                }
            }
        }
    };
    let mut secret_columns: Vec<LitStr> = parsed.secret_columns.clone();
    if parsed.mfa {
        secret_columns.push(LitStr::new("totp_secret", proc_macro2::Span::call_site()));
    }
    let id_kind = if parsed.integer_pk {
        quote!(::tempest_rust_sdk::db::PrimaryKeyKind::Integer)
    } else {
        quote!(::tempest_rust_sdk::db::PrimaryKeyKind::Uuid)
    };
    Ok(quote! {
        #model

        impl ::tempest_rust_sdk::db::TempestModel for Entity {
            const MODEL_NAME: &'static str = #name;
            const PRIMARY_KEY: ::tempest_rust_sdk::db::PrimaryKeyKind = #id_kind;
            const SECRET_COLUMNS: &'static [&'static str] = &[#(#secret_columns),*];
            const AUDIT_REDACT: &'static [&'static str] = &[#(#audit_redact),*];
            const COLUMN_ORDER: &'static [&'static str] = &[#(#column_order),*];

            fn id_column() -> Column {
                Column::Id
            }

            fn is_active_column() -> Column {
                Column::IsActive
            }

            fn created_at_column() -> Column {
                Column::CreatedAt
            }

            fn updated_at_column() -> Column {
                Column::UpdatedAt
            }

            fn deleted_at_column() -> Option<Column> {
                #deleted_at
            }
        }

        #behavior

        #mixin_impls
    })
}
