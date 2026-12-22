//! The rows every zap-api consumer keeps: claim, track and send. The port of
//! `tempest_fastapi_sdk.integrations.messaging.zap.inbox`.
//!
//! [`ZapInbox`] owns three rules, over two tables the service declares with
//! `#[model(..., zap_inbound_message)]` and `#[model(..., zap_delivery)]`:
//!
//! - **an incoming message is stored once.** The gateway retries a delivery
//!   whose answer was lost; the `UNIQUE` on `message_id` is the claim;
//! - **a delivery status only moves forward.** Callbacks repeat and arrive
//!   out of order; [`is_forward_transition`] decides, and the write only
//!   lands on the status it was decided against;
//! - **a send is recorded once per idempotency key.**

use std::fmt;

use axum::body::Bytes;
use sea_orm::sea_query::ValueType;
use sea_orm::{
    ActiveModelTrait, ConnectionTrait, DatabaseConnection, DatabaseTransaction, EntityTrait,
    IntoActiveModel, TransactionTrait,
};
use serde_json::json;
use uuid::Uuid;

use super::client::{ZapClient, ZapClientError};
use super::outcomes::{
    DEFAULT_ACCEPTED_SERVERS, ZapDeliveryResponseSchema, ZapInboundMessageResponseSchema,
    ZapInboundOutcomeEnum, ZapStatusOutcomeEnum,
};
use super::schemas::{AcceptedResponse, AcceptedResponseStatus, SendTextRequest};
use super::webhooks::{
    ZapInboundMessage, ZapJidServerEnum, ZapStatusCallback, is_forward_transition,
};
use crate::db::model::{read_column, set_column};
use crate::db::signals::{RepositorySignalEnum, SignalInstance, emit, has_handlers};
use crate::db::{BaseRepository, Filters, GetOptions, TempestModel, Values, WhereOptions};
use crate::exceptions::{AppError, ZapSendFailedException};
use crate::python::strip;
use crate::schemas::BaseResponseSchema;

/// The key prefix Python's `send_reply` defaults to.
pub const DEFAULT_REPLY_KEY_PREFIX: &str = "reply_";

/// What a zap-api table needs for the inbox to read and write it: the
/// repository's bounds, implied wherever a zap marker trait is.
pub trait ZapTable:
    TempestModel<
        Model: IntoActiveModel<<Self as EntityTrait>::ActiveModel> + Send + Sync,
        ActiveModel: Send,
    >
{
}

impl<E> ZapTable for E
where
    E: TempestModel,
    E::Model: IntoActiveModel<E::ActiveModel> + Send + Sync,
    E::ActiveModel: Send,
{
}

/// An incoming message, stored once. Implemented by
/// `#[model(..., zap_inbound_message)]`.
pub trait ZapInboundMessageMixin: ZapTable {}

/// The last known status of one outbound message. Implemented by
/// `#[model(..., zap_delivery)]`.
pub trait ZapDeliveryMixin: ZapTable {}

/// Why an inbox operation failed.
#[derive(Debug)]
#[non_exhaustive]
pub enum ZapInboxError {
    /// An argument that can never name a recipient or a message: Python's
    /// `ValueError`, with the same message.
    Invalid(String),
    /// The gateway call failed.
    Client(ZapClientError),
    /// The database failed, or the gateway refused the message
    /// (`502 ZAP_SEND_FAILED`).
    App(AppError),
}

impl fmt::Display for ZapInboxError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) => formatter.write_str(message),
            Self::Client(error) => error.fmt(formatter),
            Self::App(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for ZapInboxError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Invalid(_) => None,
            Self::Client(error) => Some(error),
            Self::App(error) => Some(error),
        }
    }
}

impl From<AppError> for ZapInboxError {
    fn from(error: AppError) -> Self {
        Self::App(error)
    }
}

impl From<ZapInboxError> for AppError {
    /// An [`ZapInboxError::App`] as it is; the others are logged and answer
    /// `500`, as their unhandled Python exceptions do.
    fn from(error: ZapInboxError) -> Self {
        match error {
            ZapInboxError::App(error) => error,
            other => {
                tracing::error!(error = %other, "zap inbox call failed");
                Self::default()
            }
        }
    }
}

/// The arguments of [`ZapInbox::send_text`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ZapSendTextOptions {
    /// The `messageId` being quoted.
    pub reply_to: Option<String>,
}

/// Store incoming messages once, track delivery status, record sends.
///
/// `M` is the incoming message entity and `D` the delivery entity. The
/// repositories come over the pool, where every write commits on its own.
/// Deciding *whether* to answer a message stays with the service:
/// [`claim`](Self::claim) only says what happened to it.
pub struct ZapInbox<'c, M: ZapInboundMessageMixin, D: ZapDeliveryMixin, C = DatabaseConnection> {
    /// Repository over the incoming message table.
    pub messages: BaseRepository<'c, M, C>,
    /// Repository over the delivery table.
    pub deliveries: BaseRepository<'c, D, C>,
    /// The gateway client.
    pub client: ZapClient,
    accepted_servers: Vec<ZapJidServerEnum>,
}

impl<M: ZapInboundMessageMixin, D: ZapDeliveryMixin, C> fmt::Debug for ZapInbox<'_, M, D, C> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ZapInbox")
            .field("messages", &self.messages)
            .field("deliveries", &self.deliveries)
            .field("accepted_servers", &self.accepted_servers)
            .finish_non_exhaustive()
    }
}

/// A new row of `E` with `columns` set.
fn fresh<E: ZapTable, const N: usize>(columns: [(&str, sea_orm::Value); N]) -> E::ActiveModel {
    let mut active: E::ActiveModel = E::ActiveModel::default();
    for (name, value) in columns {
        set_column::<E, _>(&mut active, name, value);
    }
    active
}

/// `{column: value}` as a filter.
fn only(column: &str, value: &str) -> Filters {
    Filters::from_iter([(column.to_owned(), json!(value))])
}

/// A `NOT NULL` column of `row`.
fn column<E: ZapTable, T: ValueType>(row: &E::Model, name: &str) -> Result<T, AppError> {
    read_column::<E, T>(row, name).ok_or_else(|| {
        tracing::error!(
            model = E::MODEL_NAME,
            column = name,
            "zap row has no such value"
        );
        AppError::default()
    })
}

/// A `NULL`able text of `row`, stripped as Python's schemas do.
fn optional_text<E: ZapTable>(row: &E::Model, name: &str) -> Option<String> {
    read_column::<E, String>(row, name).map(|text| strip(&text).to_owned())
}

/// The id, the active flag and the timestamps of `row`.
fn base_of<E: ZapTable>(row: &E::Model) -> Result<BaseResponseSchema, AppError> {
    Ok(BaseResponseSchema {
        id: column::<E, Uuid>(row, "id")?,
        is_active: column::<E, bool>(row, "is_active")?,
        created_at: column::<E, _>(row, "created_at")?,
        updated_at: column::<E, _>(row, "updated_at")?,
    })
}

impl ZapInboundMessageResponseSchema {
    /// The schema of a stored message: Python's `model_validate(row)`.
    ///
    /// # Errors
    ///
    /// A `500` when the row's `id` is not a UUID.
    pub fn from_model<M: ZapInboundMessageMixin>(row: &M::Model) -> Result<Self, AppError> {
        Ok(Self {
            base: base_of::<M>(row)?,
            message_id: strip(&column::<M, String>(row, "message_id")?).to_owned(),
            chat_key: optional_text::<M>(row, "chat_key"),
            push_name: optional_text::<M>(row, "push_name"),
            text: read_column::<M, String>(row, "text"),
            media_type: optional_text::<M>(row, "media_type"),
        })
    }
}

impl ZapDeliveryResponseSchema {
    /// The schema of a tracked send: Python's `model_validate(row)`.
    ///
    /// # Errors
    ///
    /// A `500` when the row's `id` is not a UUID.
    pub fn from_model<D: ZapDeliveryMixin>(row: &D::Model) -> Result<Self, AppError> {
        Ok(Self {
            base: base_of::<D>(row)?,
            outbound_id: strip(&column::<D, String>(row, "outbound_id")?).to_owned(),
            chat_key: strip(&column::<D, String>(row, "chat_key")?).to_owned(),
            idempotency_key: optional_text::<D>(row, "idempotency_key"),
            status: strip(&column::<D, String>(row, "status")?).to_owned(),
            error: optional_text::<D>(row, "error"),
        })
    }
}

/// The status stored on `row`, or a `500` for one the ladder lacks.
fn stored_status<D: ZapDeliveryMixin>(row: &D::Model) -> Result<AcceptedResponseStatus, AppError> {
    let value: String = column::<D, String>(row, "status")?;
    AcceptedResponseStatus::from_value(&value).ok_or_else(|| {
        tracing::error!(value, "zap delivery row holds an unknown status");
        AppError::default()
    })
}

impl<'c, M, D, C> ZapInbox<'c, M, D, C>
where
    M: ZapInboundMessageMixin,
    D: ZapDeliveryMixin,
    C: ConnectionTrait + TransactionTrait<Transaction = DatabaseTransaction>,
{
    /// An inbox accepting [`DEFAULT_ACCEPTED_SERVERS`].
    #[must_use]
    pub fn new(
        messages: BaseRepository<'c, M, C>,
        deliveries: BaseRepository<'c, D, C>,
        client: ZapClient,
    ) -> Self {
        Self {
            messages,
            deliveries,
            client,
            accepted_servers: DEFAULT_ACCEPTED_SERVERS.to_vec(),
        }
    }

    /// Store only what is written from `servers`.
    #[must_use]
    pub fn with_accepted_servers(self, servers: Vec<ZapJidServerEnum>) -> Self {
        Self {
            accepted_servers: servers,
            ..self
        }
    }

    /// Store an incoming message once, and say what happened to it.
    ///
    /// Nothing is checked before the insert: two replicas would both see no
    /// row and both store. The `UNIQUE` decides and the loser answers
    /// [`Duplicate`](ZapInboundOutcomeEnum::Duplicate). The media is not
    /// downloaded.
    ///
    /// # Errors
    ///
    /// The repository's conflict when another constraint of the table refused
    /// the row, and its other failures.
    pub async fn claim(
        &self,
        message: &ZapInboundMessage,
    ) -> Result<ZapInboundOutcomeEnum, AppError> {
        if !message
            .from_server()
            .is_some_and(|server| self.accepted_servers.contains(&server))
        {
            return Ok(ZapInboundOutcomeEnum::Skipped);
        }
        let row: M::ActiveModel = fresh::<M, 5>([
            ("message_id", message.message_id.clone().into()),
            ("chat_key", message.chat_key.clone().into()),
            ("push_name", message.push_name.clone().into()),
            ("text", message.text.clone().into()),
            (
                "media_type",
                message
                    .media_type
                    .map(|media_type| media_type.as_str().to_owned())
                    .into(),
            ),
        ]);
        if let Err(error) = self.messages.add(row).await {
            let duplicate: bool = error.code == self.messages.create_conflict().code
                && self
                    .messages
                    .exists(
                        &only("message_id", &message.message_id),
                        WhereOptions::default(),
                    )
                    .await?;
            return if duplicate {
                Ok(ZapInboundOutcomeEnum::Duplicate)
            } else {
                Err(error)
            };
        }
        if message.media_type.is_some() && message.media_url.is_none() {
            return Ok(ZapInboundOutcomeEnum::MediaLost);
        }
        Ok(ZapInboundOutcomeEnum::Stored)
    }

    /// Apply a status callback when it advances the stored status.
    ///
    /// A callback for an id with no row creates it: the gateway can call back
    /// before the send that produced it was recorded.
    ///
    /// # Errors
    ///
    /// The repository's conflict when a constraint other than `outbound_id`
    /// refused the row, and its other failures.
    pub async fn track(
        &self,
        callback: &ZapStatusCallback,
    ) -> Result<ZapStatusOutcomeEnum, AppError> {
        let mut found: Option<D::Model> = self.delivery("outbound_id", &callback.id).await?;
        if found.is_none() {
            found = self
                .record(
                    &callback.id,
                    fresh::<D, 4>([
                        ("outbound_id", callback.id.clone().into()),
                        ("chat_key", callback.to.clone().into()),
                        ("status", callback.status.as_str().into()),
                        ("error", callback.error.clone().into()),
                    ]),
                )
                .await?;
        }
        let Some(row) = found else {
            return Ok(ZapStatusOutcomeEnum::Applied);
        };
        self.advance(row, callback.status, callback.error.as_deref())
            .await
    }

    /// Send a text and record its delivery row, once per key.
    ///
    /// `to` is the recipient's digits (`chat_key`, not `from_`). Reuse the
    /// same `idempotency_key` when retrying the same message: the gateway
    /// answers the original row and the row found here is updated instead of
    /// duplicated.
    ///
    /// A gateway without persistence answers with no `id`: the row is then
    /// keyed by `idempotency_key` and starts at `sent`, and no callback will
    /// ever move it.
    ///
    /// # Errors
    ///
    /// [`ZapInboxError::Client`] when the gateway call failed, and
    /// [`ZapInboxError::App`] with [`ZapSendFailedException`] when the `202`
    /// already says `failed` (nothing is recorded), or with the repository's
    /// failure.
    pub async fn send_text(
        &self,
        to: &str,
        text: &str,
        idempotency_key: &str,
        options: ZapSendTextOptions,
    ) -> Result<AcceptedResponse, ZapInboxError> {
        let accepted: AcceptedResponse = self
            .client
            .send_text(
                &SendTextRequest {
                    to: to.to_owned(),
                    text: text.to_owned(),
                    reply_to: options.reply_to,
                },
                Some(idempotency_key),
            )
            .await
            .map_err(ZapInboxError::Client)?;
        if accepted.status == Some(AcceptedResponseStatus::Failed) {
            return Err(AppError::from(ZapSendFailedException {
                idempotency_key: idempotency_key.to_owned(),
            })
            .into());
        }
        self.record_send(to, idempotency_key, &accepted).await?;
        Ok(accepted)
    }

    /// Reply to `message_id`, quoting it, with `"{key_prefix}{message_id}"`
    /// as the idempotency key. Python's default prefix is
    /// [`DEFAULT_REPLY_KEY_PREFIX`].
    ///
    /// # Errors
    ///
    /// [`ZapInboxError::Invalid`] when `chat_key` is blank or a raw JID, or
    /// `message_id` is blank, before the gateway is called; and those of
    /// [`send_text`](Self::send_text).
    pub async fn send_reply(
        &self,
        chat_key: &str,
        message_id: &str,
        text: &str,
        key_prefix: &str,
    ) -> Result<AcceptedResponse, ZapInboxError> {
        let refusal: Option<&str> = if strip(chat_key).is_empty() {
            Some("chat_key must be a non-empty recipient key")
        } else if chat_key.contains('@') {
            Some("chat_key must be a resolved chat key, not a raw JID containing '@'")
        } else if strip(message_id).is_empty() {
            Some("message_id must be non-empty")
        } else {
            None
        };
        if let Some(message) = refusal {
            return Err(ZapInboxError::Invalid(message.to_owned()));
        }
        self.send_text(
            chat_key,
            text,
            &format!("{key_prefix}{message_id}"),
            ZapSendTextOptions {
                reply_to: Some(message_id.to_owned()),
            },
        )
        .await
    }

    /// The media bytes of an incoming message, from the gateway.
    ///
    /// # Errors
    ///
    /// Those of [`ZapClient::get_message_media`]: a `404` when the media was
    /// lost or expired.
    pub async fn get_message_media(&self, message_id: &str) -> Result<Bytes, ZapClientError> {
        self.client.get_message_media(message_id).await
    }

    /// Write what the gateway accepted.
    async fn record_send(
        &self,
        to: &str,
        idempotency_key: &str,
        accepted: &AcceptedResponse,
    ) -> Result<(), AppError> {
        let outbound_id: &str = accepted
            .id
            .as_deref()
            .filter(|id| !id.is_empty())
            .unwrap_or(idempotency_key);
        let status: AcceptedResponseStatus =
            accepted.status.unwrap_or(AcceptedResponseStatus::Sent);
        let mut found: Option<D::Model> = self.delivery("idempotency_key", idempotency_key).await?;
        if found.is_none() {
            found = self.delivery("outbound_id", outbound_id).await?;
        }
        if found.is_none() {
            found = self
                .record(
                    outbound_id,
                    fresh::<D, 4>([
                        ("outbound_id", outbound_id.into()),
                        ("chat_key", to.into()),
                        ("idempotency_key", idempotency_key.into()),
                        ("status", status.as_str().into()),
                    ]),
                )
                .await?;
        }
        let Some(mut row) = found else {
            return Ok(());
        };
        if read_column::<D, String>(&row, "idempotency_key").is_none() {
            let mut keyed: D::ActiveModel = row.into_active_model();
            set_column::<D, _>(&mut keyed, "idempotency_key", idempotency_key);
            row = self.deliveries.update(keyed).await?;
        }
        self.advance(row, status, None).await.map(|_| ())
    }

    /// The delivery whose `column` is `value`.
    async fn delivery(&self, column: &str, value: &str) -> Result<Option<D::Model>, AppError> {
        self.deliveries
            .get_or_none(&only(column, value), GetOptions::default())
            .await
    }

    /// Insert `row`, or answer the one that already holds `outbound_id`.
    async fn record(
        &self,
        outbound_id: &str,
        row: D::ActiveModel,
    ) -> Result<Option<D::Model>, AppError> {
        let Err(error) = self.deliveries.add(row).await else {
            return Ok(None);
        };
        if error.code != self.deliveries.create_conflict().code {
            return Err(error);
        }
        self.delivery("outbound_id", outbound_id)
            .await?
            .map(Some)
            .ok_or(error)
    }

    /// Move `row` to `status` when the ladder allows.
    ///
    /// The write names the status it was decided against, so a callback that
    /// moved the row meanwhile makes it match nothing; the row is then read
    /// again and the ladder applied to what is there. Every lost round means
    /// the stored status moved, so the length of the ladder bounds them.
    async fn advance(
        &self,
        mut row: D::Model,
        status: AcceptedResponseStatus,
        error: Option<&str>,
    ) -> Result<ZapStatusOutcomeEnum, AppError> {
        for _ in AcceptedResponseStatus::MEMBERS {
            let current: AcceptedResponseStatus = stored_status::<D>(&row)?;
            if !is_forward_transition(Some(current), status) {
                return Ok(ZapStatusOutcomeEnum::Stale);
            }
            let outbound_id: String = column::<D, String>(&row, "outbound_id")?;
            let mut changes: Values = Values::default().set("status", json!(status.as_str()));
            let mut unsaved: D::ActiveModel = row.into_active_model();
            set_column::<D, _>(&mut unsaved, "status", status.as_str());
            if status == AcceptedResponseStatus::Failed {
                changes = changes.set("error", json!(error));
                set_column::<D, _>(&mut unsaved, "error", error.map(str::to_owned));
            }
            emit::<D>(
                RepositorySignalEnum::PreSave,
                SignalInstance::Unsaved(unsaved),
            )
            .await?;
            let mut guard: Filters = only("outbound_id", &outbound_id);
            guard.insert("status".to_owned(), json!(current.as_str()));
            let moved: bool = self.deliveries.bulk_update(&guard, &changes).await? > 0;
            if moved && !has_handlers::<D>(RepositorySignalEnum::PostSave) {
                return Ok(ZapStatusOutcomeEnum::Applied);
            }
            row = self
                .delivery("outbound_id", &outbound_id)
                .await?
                .ok_or_else(|| self.deliveries.not_found())?;
            if moved {
                emit::<D>(RepositorySignalEnum::PostSave, SignalInstance::Stored(row)).await?;
                return Ok(ZapStatusOutcomeEnum::Applied);
            }
        }
        Err(self.deliveries.update_conflict())
    }
}
