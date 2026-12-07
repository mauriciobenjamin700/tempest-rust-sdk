//! The authenticated WebSocket router: Python's `make_websocket_router`
//! and `make_jwt_bearer_resolver`.

use std::fmt;
use std::future::Future;
use std::sync::Arc;

use axum::Router;
use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocket, WebSocketUpgrade};
use axum::http::header::SEC_WEBSOCKET_PROTOCOL;
use axum::http::{HeaderMap, HeaderValue, Uri};
use axum::response::Response;
use axum::routing::get;
use serde_json::{Map, Value};
use uuid::Uuid;

#[cfg(feature = "settings")]
use super::heartbeat::settings_count;
use super::heartbeat::{HeartbeatOptions, LiveSocket, heartbeat};
use super::hub::{WebSocketConnection, WebSocketHub};
use super::schemas::WsEnvelope;
use crate::core::BoxFuture;
use crate::schemas::link_headers::unquote_plus;
#[cfg(feature = "settings")]
use crate::settings::WebSocketSettings;

/// Close code of a handshake without a valid bearer token.
pub const UNAUTHORIZED_CLOSE_CODE: u16 = 4401;

/// Close code the router sends when the handler returns.
pub const NORMAL_CLOSURE_CODE: u16 = 1000;

/// Maps a bearer token to the user id, or `None` to refuse it: Python's
/// `BearerResolver`.
pub type BearerResolver = Arc<dyn Fn(String) -> BoxFuture<'static, Option<Uuid>> + Send + Sync>;

/// The per-connection handler: Python's `WSHandler`. It owns the message
/// loop; when it returns, the router unregisters the connection and closes
/// the socket with [`NORMAL_CLOSURE_CODE`].
pub type WsHandler = Arc<
    dyn Fn(LiveSocket, WebSocketConnection, WebSocketHub) -> BoxFuture<'static, ()> + Send + Sync,
>;

/// The keyword arguments of Python's `make_websocket_router(...)`, with the
/// `WebSocketSettings` values it reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebSocketRouterOptions {
    /// Mount path.
    pub path: String,
    /// `WS_HEARTBEAT_SECONDS`.
    pub heartbeat_seconds: u64,
    /// `WS_HEARTBEAT_TIMEOUT_SECONDS`.
    pub heartbeat_timeout_seconds: u64,
    /// `WS_MAX_MESSAGE_BYTES`.
    pub max_message_bytes: usize,
}

impl Default for WebSocketRouterOptions {
    fn default() -> Self {
        Self {
            path: "/ws".to_owned(),
            heartbeat_seconds: 30,
            heartbeat_timeout_seconds: 60,
            max_message_bytes: 64 * 1024,
        }
    }
}

#[cfg(feature = "settings")]
impl From<&WebSocketSettings> for WebSocketRouterOptions {
    /// The router Python's `make_websocket_router(settings=...)` mounts:
    /// `/ws` with the heartbeat and frame cap of the settings.
    fn from(settings: &WebSocketSettings) -> Self {
        Self {
            heartbeat_seconds: settings.ws_heartbeat_seconds.unsigned_abs(),
            heartbeat_timeout_seconds: settings.ws_heartbeat_timeout_seconds.unsigned_abs(),
            max_message_bytes: settings_count(settings.ws_max_message_bytes),
            ..Self::default()
        }
    }
}

/// The `Sec-WebSocket-Protocol` entries, trimmed and without empties.
fn offered_protocols(headers: &HeaderMap) -> Vec<String> {
    headers
        .get(SEC_WEBSOCKET_PROTOCOL)
        .and_then(|value| value.to_str().ok())
        .map(|raw| {
            raw.split(',')
                .map(str::trim)
                .filter(|protocol| !protocol.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// The bearer of the handshake: `Sec-WebSocket-Protocol: bearer, <token>`
/// first (query strings end up in logs), then the last `?token=`.
fn extract_bearer(protocols: &[String], uri: &Uri) -> Option<String> {
    if protocols.len() >= 2 && protocols[0].eq_ignore_ascii_case("bearer") {
        return Some(protocols[1].clone());
    }
    uri.query()?
        .split('&')
        .filter_map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (unquote_plus(key) == "token").then(|| unquote_plus(value))
        })
        .next_back()
}

struct RouterState {
    handler: WsHandler,
    hub: WebSocketHub,
    resolver: BearerResolver,
    options: WebSocketRouterOptions,
}

impl RouterState {
    async fn serve(self: Arc<Self>, socket: WebSocket, user_id: Option<Uuid>) {
        let mut socket: WebSocket = socket;
        let Some(user_id) = user_id else {
            let _ = socket
                .send(Message::Close(Some(CloseFrame {
                    code: UNAUTHORIZED_CLOSE_CODE,
                    reason: Utf8Bytes::from_static(""),
                })))
                .await;
            return;
        };
        let live: LiveSocket = heartbeat(
            socket,
            HeartbeatOptions {
                interval_seconds: self.options.heartbeat_seconds,
                timeout_seconds: self.options.heartbeat_timeout_seconds,
                max_message_bytes: Some(self.options.max_message_bytes),
                ping_message: None,
            },
        );
        let mut data: Map<String, Value> = Map::new();
        data.insert(
            "heartbeat_seconds".to_owned(),
            Value::from(live.liveness().interval_seconds),
        );
        let _ = live.send_json(&WsEnvelope::with_data("hello", data)).await;
        let connection: WebSocketConnection = self.hub.register(user_id, live.sender()).await;
        let sender = live.sender();
        let connection_id: Uuid = connection.connection_id;
        (self.handler)(live, connection, self.hub.clone()).await;
        self.hub.unregister(connection_id);
        let _ = sender.close(NORMAL_CLOSURE_CODE, "").await;
    }
}

/// Build a single-endpoint WebSocket router: Python's
/// `make_websocket_router`.
///
/// The bearer comes from `Sec-WebSocket-Protocol: bearer, <token>` or
/// `?token=`; when there is none or `bearer_resolver` refuses it, the
/// handshake is **accepted and then closed** with
/// [`UNAUTHORIZED_CLOSE_CODE`], so a browser sees the code instead of a
/// bare `1006`. A client that offered `bearer` first gets `bearer` echoed
/// as the subprotocol (never the token). An accepted socket gets the
/// heartbeat ([`heartbeat`]), a first `hello` frame announcing
/// `heartbeat_seconds`, and a hub registration, before `handler` runs.
pub fn make_websocket_router<F, Fut>(
    handler: F,
    hub: WebSocketHub,
    bearer_resolver: BearerResolver,
    options: WebSocketRouterOptions,
) -> Router
where
    F: Fn(LiveSocket, WebSocketConnection, WebSocketHub) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let handler: WsHandler =
        Arc::new(move |socket, connection, hub| Box::pin(handler(socket, connection, hub)));
    let path: String = options.path.clone();
    let state: Arc<RouterState> = Arc::new(RouterState {
        handler,
        hub,
        resolver: bearer_resolver,
        options,
    });
    Router::new().route(
        &path,
        get(
            move |upgrade: WebSocketUpgrade, headers: HeaderMap, uri: Uri| {
                let state: Arc<RouterState> = Arc::clone(&state);
                async move {
                    let protocols: Vec<String> = offered_protocols(&headers);
                    let bearer: Option<String> = extract_bearer(&protocols, &uri);
                    let user_id: Option<Uuid> = match bearer {
                        Some(token) => (state.resolver)(token).await,
                        None => None,
                    };
                    let mut upgrade: WebSocketUpgrade = upgrade;
                    if protocols
                        .first()
                        .is_some_and(|first| first.eq_ignore_ascii_case("bearer"))
                    {
                        upgrade.set_selected_protocol(HeaderValue::from_static("bearer"));
                    }
                    let response: Response =
                        upgrade.on_upgrade(move |socket| state.serve(socket, user_id));
                    response
                }
            },
        ),
    )
}

/// The keyword arguments of Python's `make_jwt_bearer_resolver(...)`.
#[cfg(feature = "auth")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JwtBearerResolverOptions {
    /// Token types that may open a socket.
    pub accepted: Vec<String>,
    /// Refuse a token whose type cannot be determined.
    pub strict: bool,
}

#[cfg(feature = "auth")]
impl Default for JwtBearerResolverOptions {
    fn default() -> Self {
        Self {
            accepted: vec![crate::auth::ACCESS_TOKEN_TYPE.to_owned()],
            strict: true,
        }
    }
}

#[cfg(feature = "auth")]
/// Python's `uuid.UUID(text)`: `urn:` and `uuid:` removed, braces stripped
/// from the ends, hyphens dropped anywhere, then exactly 32 hex digits.
fn python_uuid(text: &str) -> Option<Uuid> {
    let without: String = text.replace("urn:", "").replace("uuid:", "");
    let hex: String = without.trim_matches(['{', '}']).replace('-', "");
    if hex.len() != 32 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    Uuid::parse_str(&hex).ok()
}

/// A [`BearerResolver`] for tokens signed by `tokens`: Python's
/// `make_jwt_bearer_resolver`.
///
/// Refuses a token that does not decode, whose type is not in `accepted`
/// (`strict` by default, so a token without a type is refused too), or
/// whose `sub` is not a UUID. The type check is what keeps a refresh or an
/// MFA-pending token, signed with the same secret, from opening a session.
#[cfg(feature = "auth")]
#[must_use]
pub fn make_jwt_bearer_resolver(
    tokens: Arc<crate::auth::JwtUtils>,
    options: JwtBearerResolverOptions,
) -> BearerResolver {
    let options: Arc<JwtBearerResolverOptions> = Arc::new(options);
    Arc::new(move |token: String| {
        let tokens: Arc<crate::auth::JwtUtils> = Arc::clone(&tokens);
        let options: Arc<JwtBearerResolverOptions> = Arc::clone(&options);
        Box::pin(async move {
            let payload: Map<String, Value> = tokens.decode_or_none(&token)?;
            let allowed: bool = crate::auth::token_type_allowed(
                &payload,
                &options.accepted,
                crate::auth::TokenTypeOptions {
                    strict: options.strict,
                    legacy_claims: &[],
                },
            );
            if !allowed {
                return None;
            }
            match payload.get("sub")? {
                Value::Null => None,
                Value::String(subject) => python_uuid(subject),
                other => python_uuid(&crate::python::str_value(other)),
            }
        })
    })
}

impl fmt::Debug for RouterState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RouterState")
            .field("hub", &self.hub)
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}
