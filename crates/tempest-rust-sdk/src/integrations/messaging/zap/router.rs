//! Opt-in routers receiving the zap-api webhook: the port of
//! `tempest_fastapi_sdk.integrations.messaging.zap.router`.
//!
//! **A non-2xx is a failed delivery, and the gateway retries it** with
//! exponential backoff, three times by default. So an event with no handler,
//! or one this SDK does not model, answers `200` and logs the event with the
//! names of the fields it carried, never their values; a handler that fails
//! answers its error, and the gateway sends the same bytes again.

use std::fmt;
use std::sync::Arc;

use axum::extract::State;
use axum::routing::post;
use axum::{Extension, Json, Router};
#[cfg(feature = "db")]
use sea_orm::DatabaseConnection;
use serde::{Deserialize, Serialize};

#[cfg(feature = "db")]
use super::client::ZapClient;
#[cfg(feature = "db")]
use super::inbox::{ZapDeliveryMixin, ZapInboundMessageMixin, ZapInbox};
#[cfg(feature = "db")]
use super::outcomes::{
    DEFAULT_ACCEPTED_SERVERS, ZapInboundOutcomeEnum, ZapWebhookOutcome, ZapWebhookResponseSchema,
    is_replyable,
};
#[cfg(feature = "db")]
use super::webhooks::ZapJidServerEnum;
use super::webhooks::{
    ZapInboundMessage, ZapStatusCallback, ZapWebhookContent, ZapWebhookDelivery,
    ZapWebhookVerification,
};
use crate::core::BoxFuture;
#[cfg(feature = "db")]
use crate::core::{get_request_id, with_request_id};
#[cfg(feature = "db")]
use crate::db::BaseRepository;
use crate::exceptions::AppError;

/// The path both routers mount by default.
pub const DEFAULT_ZAP_WEBHOOK_PATH: &str = "/webhooks/zap";

/// Handles one verified `message.received` body. An `Err` answers its status,
/// so the gateway delivers it again.
pub type ZapInboundHandler =
    Arc<dyn Fn(ZapInboundMessage) -> BoxFuture<'static, Result<(), AppError>> + Send + Sync>;

/// Handles one verified status body. An `Err` answers its status, so the
/// gateway delivers it again.
pub type ZapStatusHandler =
    Arc<dyn Fn(ZapStatusCallback) -> BoxFuture<'static, Result<(), AppError>> + Send + Sync>;

/// The acknowledgement of [`make_zap_webhook_router`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZapWebhookAckSchema {
    /// Always `true`.
    pub ok: bool,
    /// The `event` as delivered, `""` for a body that was not JSON.
    pub event: String,
}

/// The optional arguments of [`make_zap_webhook_router`].
#[derive(Clone)]
pub struct ZapWebhookRouterOptions {
    /// Called with each incoming message.
    pub on_inbound: Option<ZapInboundHandler>,
    /// Called with each status callback.
    pub on_status: Option<ZapStatusHandler>,
    /// The path to mount, the one registered on the gateway.
    pub path: String,
}

impl Default for ZapWebhookRouterOptions {
    fn default() -> Self {
        Self {
            on_inbound: None,
            on_status: None,
            path: DEFAULT_ZAP_WEBHOOK_PATH.to_owned(),
        }
    }
}

impl fmt::Debug for ZapWebhookRouterOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ZapWebhookRouterOptions")
            .field("on_inbound", &self.on_inbound.is_some())
            .field("on_status", &self.on_status.is_some())
            .field("path", &self.path)
            .finish()
    }
}

/// Log a delivery nothing handles: the event and its field names, since the
/// values are somebody's message.
fn log_unhandled(delivery: &ZapWebhookDelivery) {
    let mut fields: Vec<&str> = delivery.payload.keys().map(String::as_str).collect();
    fields.sort_unstable();
    tracing::debug!(
        event = delivery.event_name,
        ?fields,
        "zap webhook: no handler for the event"
    );
}

/// The one `POST` the webhook needs, dispatching to a handler by event.
///
/// Answers `200` with [`ZapWebhookAckSchema`] once the handler returns, `401`
/// when the signature does not verify, and the handler's error when it fails.
/// The gateway delivers at least once: a handler dedupes on the ids the body
/// carries.
pub fn make_zap_webhook_router(
    verification: ZapWebhookVerification,
    options: ZapWebhookRouterOptions,
) -> Router {
    Router::new()
        .route(&options.path, post(receive_zap))
        .layer(Extension(verification))
        .with_state(Arc::new(options))
}

/// Hand a verified delivery to the handler of its event.
async fn receive_zap(
    State(options): State<Arc<ZapWebhookRouterOptions>>,
    delivery: ZapWebhookDelivery,
) -> Result<Json<ZapWebhookAckSchema>, AppError> {
    match (&delivery.content, &options.on_inbound, &options.on_status) {
        (ZapWebhookContent::Inbound(message), Some(on_inbound), _) => {
            on_inbound((**message).clone()).await?;
        }
        (ZapWebhookContent::Status(callback), _, Some(on_status)) => {
            on_status((**callback).clone()).await?;
        }
        _ => log_unhandled(&delivery),
    }
    Ok(Json(ZapWebhookAckSchema {
        ok: true,
        event: delivery.event_name,
    }))
}

/// Answers a claimed message, after the webhook was acknowledged. An `Err` is
/// logged with the message id.
#[cfg(feature = "db")]
pub type ZapInboxReplyHandler<M, D> = Arc<
    dyn Fn(ZapInboundMessage, ZapInbox<'static, M, D>) -> BoxFuture<'static, Result<(), AppError>>
        + Send
        + Sync,
>;

/// Decides whether a claimed message triggers `on_reply`.
#[cfg(feature = "db")]
pub type ZapShouldReplyPredicate =
    Arc<dyn Fn(ZapInboundOutcomeEnum, &ZapInboundMessage) -> bool + Send + Sync>;

/// The optional arguments of [`make_zap_inbox_router`].
#[cfg(feature = "db")]
pub struct ZapInboxRouterOptions<M: ZapInboundMessageMixin, D: ZapDeliveryMixin> {
    /// Called in a background task whenever `should_reply` says so.
    pub on_reply: Option<ZapInboxReplyHandler<M, D>>,
    /// Default: [`is_replyable`], text required.
    pub should_reply: ZapShouldReplyPredicate,
    /// The servers whose messages are stored.
    pub accepted_servers: Vec<ZapJidServerEnum>,
    /// The path to mount, the one registered on the gateway.
    pub path: String,
}

#[cfg(feature = "db")]
impl<M: ZapInboundMessageMixin, D: ZapDeliveryMixin> Default for ZapInboxRouterOptions<M, D> {
    fn default() -> Self {
        Self {
            on_reply: None,
            should_reply: Arc::new(|outcome, message| is_replyable(outcome, message, true)),
            accepted_servers: DEFAULT_ACCEPTED_SERVERS.to_vec(),
            path: DEFAULT_ZAP_WEBHOOK_PATH.to_owned(),
        }
    }
}

#[cfg(feature = "db")]
impl<M: ZapInboundMessageMixin, D: ZapDeliveryMixin> fmt::Debug for ZapInboxRouterOptions<M, D> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ZapInboxRouterOptions")
            .field("on_reply", &self.on_reply.is_some())
            .field("accepted_servers", &self.accepted_servers)
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

/// What [`make_zap_inbox_router`] hands its handler.
#[cfg(feature = "db")]
struct InboxState<M: ZapInboundMessageMixin, D: ZapDeliveryMixin> {
    db: DatabaseConnection,
    client: ZapClient,
    options: ZapInboxRouterOptions<M, D>,
}

#[cfg(feature = "db")]
impl<M: ZapInboundMessageMixin, D: ZapDeliveryMixin> InboxState<M, D> {
    /// An inbox over the pool.
    fn inbox(&self) -> ZapInbox<'static, M, D> {
        ZapInbox::new(
            BaseRepository::owned(self.db.clone()),
            BaseRepository::owned(self.db.clone()),
            self.client.clone(),
        )
        .with_accepted_servers(self.options.accepted_servers.clone())
    }
}

/// A webhook router wired to a [`ZapInbox`] over `db`.
///
/// `message.received` runs [`ZapInbox::claim`] and, when `should_reply` says
/// so, `on_reply` in a task of its own; the four status events run
/// [`ZapInbox::track`]; anything else is `ignored`. Every verified delivery
/// answers `200` with [`ZapWebhookResponseSchema`], and a database failure
/// answers its error.
///
/// `on_reply` runs after the message is stored and outside the request: a
/// process that dies meanwhile loses the reply, and the retried delivery is a
/// `duplicate`. Queue the work when that matters.
#[cfg(feature = "db")]
pub fn make_zap_inbox_router<M, D>(
    db: DatabaseConnection,
    client: ZapClient,
    verification: ZapWebhookVerification,
    options: ZapInboxRouterOptions<M, D>,
) -> Router
where
    M: ZapInboundMessageMixin + 'static,
    D: ZapDeliveryMixin + 'static,
{
    let path: String = options.path.clone();
    Router::new()
        .route(&path, post(receive_zap_inbox::<M, D>))
        .layer(Extension(verification))
        .with_state(Arc::new(InboxState {
            db,
            client,
            options,
        }))
}

/// Store a verified delivery and schedule the reply.
#[cfg(feature = "db")]
async fn receive_zap_inbox<M, D>(
    State(state): State<Arc<InboxState<M, D>>>,
    delivery: ZapWebhookDelivery,
) -> Result<Json<ZapWebhookResponseSchema>, AppError>
where
    M: ZapInboundMessageMixin + 'static,
    D: ZapDeliveryMixin + 'static,
{
    let status: ZapWebhookOutcome = match &delivery.content {
        ZapWebhookContent::Inbound(message) => {
            let outcome: ZapInboundOutcomeEnum = state.inbox().claim(message).await?;
            if let Some(on_reply) = &state.options.on_reply
                && (state.options.should_reply)(outcome, message)
            {
                spawn_reply(
                    message.message_id.clone(),
                    on_reply((**message).clone(), state.inbox()),
                );
            }
            ZapWebhookOutcome::Inbound(outcome)
        }
        ZapWebhookContent::Status(callback) => {
            ZapWebhookOutcome::Status(state.inbox().track(callback).await?)
        }
        ZapWebhookContent::Unmodeled => {
            log_unhandled(&delivery);
            ZapWebhookOutcome::Ignored
        }
    };
    Ok(Json(ZapWebhookResponseSchema {
        status,
        event: Some(delivery.event_name),
    }))
}

/// Run a reply in its own task, under the request id of the delivery.
#[cfg(feature = "db")]
fn spawn_reply(message_id: String, reply: BoxFuture<'static, Result<(), AppError>>) {
    let logged = async move {
        if let Err(error) = reply.await {
            tracing::error!(message_id, %error, "zap inbox background reply failed");
        }
    };
    match get_request_id() {
        Some(request_id) => drop(tokio::spawn(with_request_id(request_id, logged))),
        None => drop(tokio::spawn(logged)),
    }
}
