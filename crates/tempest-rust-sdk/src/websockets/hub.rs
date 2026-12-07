//! In-process registry of live connections: Python's `WebSocketHub` and
//! `WebSocketConnection`.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use indexmap::IndexMap;
use uuid::Uuid;

use super::heartbeat::WsSender;
#[cfg(feature = "settings")]
use super::heartbeat::settings_count;
use super::schemas::WsEnvelope;
#[cfg(feature = "settings")]
use crate::settings::WebSocketSettings;

/// Close code of a connection evicted by `max_per_user`.
pub const EVICTED_CLOSE_CODE: u16 = 4429;

/// How long [`WebSocketHub::register`] waits to queue the eviction close.
const EVICT_CLOSE_TIMEOUT: Duration = Duration::from_secs(1);

/// A live socket bound to a user: Python's `WebSocketConnection`.
///
/// The topics live in the hub ([`WebSocketHub::topics_of`]), not on the
/// handle.
#[derive(Debug, Clone)]
pub struct WebSocketConnection {
    /// Unique per socket; a user may hold several.
    pub connection_id: Uuid,
    /// The user the bearer resolver returned.
    pub user_id: Uuid,
    /// Sends on the socket.
    pub sender: WsSender,
}

/// The keyword arguments of Python's `WebSocketHub(...)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WebSocketHubOptions {
    /// Connections per user; at the cap, [`WebSocketHub::register`] closes
    /// the oldest with [`EVICTED_CLOSE_CODE`].
    pub max_per_user: usize,
}

impl Default for WebSocketHubOptions {
    fn default() -> Self {
        Self { max_per_user: 5 }
    }
}

#[cfg(feature = "settings")]
impl From<&WebSocketSettings> for WebSocketHubOptions {
    /// `WS_MAX_CONNECTIONS_PER_USER` as the per-user cap.
    fn from(settings: &WebSocketSettings) -> Self {
        Self {
            max_per_user: settings_count(settings.ws_max_connections_per_user),
        }
    }
}

#[derive(Default)]
struct HubState {
    connections: HashMap<Uuid, (WebSocketConnection, BTreeSet<String>)>,
    by_user: HashMap<Uuid, Vec<Uuid>>,
    by_topic: HashMap<String, BTreeSet<Uuid>>,
}

impl HubState {
    fn remove(&mut self, connection_id: Uuid) -> Option<WebSocketConnection> {
        let (connection, topics) = self.connections.remove(&connection_id)?;
        if let Some(ids) = self.by_user.get_mut(&connection.user_id) {
            ids.retain(|id| *id != connection_id);
            if ids.is_empty() {
                self.by_user.remove(&connection.user_id);
            }
        }
        for topic in topics {
            if let Some(ids) = self.by_topic.get_mut(&topic) {
                ids.remove(&connection_id);
                if ids.is_empty() {
                    self.by_topic.remove(&topic);
                }
            }
        }
        Some(connection)
    }
}

/// The live connections of this process: Python's `WebSocketHub`.
///
/// Delivers to one user's sockets ([`send_to`](Self::send_to)), a
/// different frame per user ([`send_many`](Self::send_many)), or a topic's
/// subscribers / everyone ([`broadcast`](Self::broadcast)). A connection
/// whose socket is gone is evicted on the next send and not counted.
/// Single-process: across replicas, fan out through a bus. Clones share
/// the registry.
#[derive(Clone, Default)]
pub struct WebSocketHub {
    state: Arc<Mutex<HubState>>,
    options: WebSocketHubOptions,
}

impl std::fmt::Debug for WebSocketHub {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("WebSocketHub")
            .field("options", &self.options)
            .field("connections", &self.connection_count())
            .finish_non_exhaustive()
    }
}

impl WebSocketHub {
    /// An empty hub.
    #[must_use]
    pub fn new(options: WebSocketHubOptions) -> Self {
        Self {
            state: Arc::default(),
            options,
        }
    }

    /// The options in use.
    #[must_use]
    pub const fn options(&self) -> WebSocketHubOptions {
        self.options
    }

    fn state(&self) -> MutexGuard<'_, HubState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Register a socket for `user_id`. At `max_per_user`, the user's oldest
    /// connection is removed and closed with [`EVICTED_CLOSE_CODE`]; the
    /// close is queued outside the registry lock and abandoned after a
    /// second.
    pub async fn register(&self, user_id: Uuid, sender: WsSender) -> WebSocketConnection {
        let (connection, evicted) = {
            let mut state = self.state();
            let oldest: Option<Uuid> = state
                .by_user
                .get(&user_id)
                .filter(|ids| ids.len() >= self.options.max_per_user)
                .and_then(|ids| ids.first().copied());
            let evicted: Option<WebSocketConnection> = oldest.and_then(|id| state.remove(id));
            let connection: WebSocketConnection = WebSocketConnection {
                connection_id: Uuid::new_v4(),
                user_id,
                sender,
            };
            state.connections.insert(
                connection.connection_id,
                (connection.clone(), BTreeSet::new()),
            );
            state
                .by_user
                .entry(user_id)
                .or_default()
                .push(connection.connection_id);
            (connection, evicted)
        };
        if let Some(evicted) = evicted {
            let _ = tokio::time::timeout(
                EVICT_CLOSE_TIMEOUT,
                evicted.sender.close(EVICTED_CLOSE_CODE, ""),
            )
            .await;
        }
        connection
    }

    /// Remove a connection from every index. Idempotent.
    pub fn unregister(&self, connection_id: Uuid) {
        self.state().remove(connection_id);
    }

    /// Subscribe a connection to `topic`; unknown connections are ignored.
    pub fn subscribe(&self, connection_id: Uuid, topic: &str) {
        let mut state = self.state();
        let Some((_, topics)) = state.connections.get_mut(&connection_id) else {
            return;
        };
        topics.insert(topic.to_owned());
        state
            .by_topic
            .entry(topic.to_owned())
            .or_default()
            .insert(connection_id);
    }

    /// Drop `topic` from a connection's subscriptions.
    pub fn unsubscribe(&self, connection_id: Uuid, topic: &str) {
        let mut state = self.state();
        let Some((_, topics)) = state.connections.get_mut(&connection_id) else {
            return;
        };
        topics.remove(topic);
        if let Some(ids) = state.by_topic.get_mut(topic) {
            ids.remove(&connection_id);
            if ids.is_empty() {
                state.by_topic.remove(topic);
            }
        }
    }

    /// The topics a connection is subscribed to (empty when unknown).
    #[must_use]
    pub fn topics_of(&self, connection_id: Uuid) -> Vec<String> {
        self.state()
            .connections
            .get(&connection_id)
            .map(|(_, topics)| topics.iter().cloned().collect())
            .unwrap_or_default()
    }

    async fn fan_out(&self, connection_ids: Vec<Uuid>, envelope: &WsEnvelope) -> usize {
        let mut delivered: usize = 0;
        for connection_id in connection_ids {
            let sender: Option<WsSender> = self
                .state()
                .connections
                .get(&connection_id)
                .map(|(connection, _)| connection.sender.clone());
            let Some(sender) = sender else {
                continue;
            };
            if sender.send_json(envelope).await.is_ok() {
                delivered += 1;
            } else {
                self.unregister(connection_id);
            }
        }
        delivered
    }

    /// Send `envelope` to every socket of `user_id`; the count of sockets
    /// that took it.
    pub async fn send_to(&self, user_id: Uuid, envelope: &WsEnvelope) -> usize {
        let targets: Vec<Uuid> = self
            .state()
            .by_user
            .get(&user_id)
            .cloned()
            .unwrap_or_default();
        self.fan_out(targets, envelope).await
    }

    /// Send each user their own envelope; users without a socket are
    /// skipped. Python dispatches the users concurrently; here they go in
    /// order, each send only queues the frame.
    pub async fn send_many(&self, envelopes: &IndexMap<Uuid, WsEnvelope>) -> usize {
        let mut delivered: usize = 0;
        for (user_id, envelope) in envelopes {
            delivered += self.send_to(*user_id, envelope).await;
        }
        delivered
    }

    /// Send `envelope` to the subscribers of `topic`, or to every
    /// connection when `topic` is `None`.
    pub async fn broadcast(&self, envelope: &WsEnvelope, topic: Option<&str>) -> usize {
        let targets: Vec<Uuid> = {
            let state = self.state();
            match topic {
                None => state.connections.keys().copied().collect(),
                Some(topic) => state
                    .by_topic
                    .get(topic)
                    .map(|ids| ids.iter().copied().collect())
                    .unwrap_or_default(),
            }
        };
        self.fan_out(targets, envelope).await
    }

    /// The users with at least one connection.
    #[must_use]
    pub fn online_users(&self) -> HashSet<Uuid> {
        self.state().by_user.keys().copied().collect()
    }

    /// The number of live connections.
    #[must_use]
    pub fn connection_count(&self) -> usize {
        self.state().connections.len()
    }

    /// The number of subscribers of `topic`.
    #[must_use]
    pub fn topic_count(&self, topic: &str) -> usize {
        self.state().by_topic.get(topic).map_or(0, BTreeSet::len)
    }
}
