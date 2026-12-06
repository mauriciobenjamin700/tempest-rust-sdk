//! The values of the room protocol: policy, identity, the peer contract
//! and the room and seat a registry answers with. Python's
//! `rooms/registry.py`, minus `RoomRegistry`.

use std::collections::BTreeSet;
use std::fmt;
use std::future::Future;
use std::pin::Pin;

use serde::Serialize;
use serde_json::{Value, json};

/// Characters a room code is drawn from: no `0`/`O` nor `1`/`I`.
///
/// A code is read aloud and typed on a phone, so the look-alikes are out.
pub const ROOM_CODE_ALPHABET: &str = "ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

/// Destination slot of a binary frame meant for every other player.
pub const BROADCAST_SLOT: u8 = 0xFF;

/// Close code sent to a connection whose player resumed on another one.
pub const REPLACED_CLOSE_CODE: u16 = 4409;

/// `lobby` takes new players; `playing` refuses them by default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RoomState {
    /// Before and between matches.
    #[default]
    Lobby,
    /// During a match.
    Playing,
}

impl RoomState {
    /// The value sent on the wire: `"lobby"` or `"playing"`.
    #[must_use]
    pub fn value(self) -> &'static str {
        match self {
            Self::Lobby => "lobby",
            Self::Playing => "playing",
        }
    }
}

/// The rules every room of a registry follows.
///
/// [`RoomRegistry::new`](super::RoomRegistry::new) refuses a policy out of
/// range, as Python's `__post_init__` does.
#[derive(Debug, Clone, PartialEq)]
pub struct RoomPolicy {
    /// Slots per room, `2` to `254`.
    pub max_players: u32,
    /// Version every client must announce on `create` / `join`; a mismatch
    /// is refused with `version_mismatch`. `None` accepts any.
    pub protocol_version: Option<String>,
    /// How long a dropped player's seat is kept for a `resume`; `0` removes
    /// it at once.
    pub reconnect_grace_seconds: f64,
    /// Sustained relay rate allowed per player, JSON and binary together
    /// (token bucket).
    pub messages_per_second: f64,
    /// Messages a player may send at once above the rate.
    pub burst: u32,
    /// Rooms the registry holds at most.
    pub max_rooms: usize,
    /// Characters in a room code, `4` to `12`.
    pub code_length: usize,
    /// Refuse `join` while the room is `playing`; a `resume` is always
    /// allowed.
    pub lock_when_playing: bool,
    /// When set, a relayed JSON `data` must be an object whose `type` is
    /// listed here.
    pub allowed_message_types: Option<BTreeSet<String>>,
    /// Characters kept of a player name.
    pub max_name_length: usize,
}

impl Default for RoomPolicy {
    fn default() -> Self {
        Self {
            max_players: 4,
            protocol_version: None,
            reconnect_grace_seconds: 10.0,
            messages_per_second: 120.0,
            burst: 240,
            max_rooms: 1000,
            code_length: 4,
            lock_when_playing: true,
            allowed_message_types: None,
            max_name_length: 24,
        }
    }
}

/// A [`RoomPolicy`] no room could follow; the text is Python's
/// `ValueError` message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomPolicyError(pub &'static str);

impl fmt::Display for RoomPolicyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.0)
    }
}

impl std::error::Error for RoomPolicyError {}

impl RoomPolicy {
    /// Refuse bounds no room could follow.
    ///
    /// # Errors
    ///
    /// [`RoomPolicyError`] for the first bound out of range, checked in
    /// Python's order.
    pub fn check(&self) -> Result<(), RoomPolicyError> {
        if !(2..u32::from(BROADCAST_SLOT)).contains(&self.max_players) {
            return Err(RoomPolicyError("max_players must be between 2 and 254"));
        }
        if self.reconnect_grace_seconds < 0.0 {
            return Err(RoomPolicyError(
                "reconnect_grace_seconds must not be negative",
            ));
        }
        if self.messages_per_second <= 0.0 || self.burst < 1 {
            return Err(RoomPolicyError(
                "messages_per_second must be > 0 and burst >= 1",
            ));
        }
        if self.max_rooms < 1 {
            return Err(RoomPolicyError("max_rooms must be at least 1"));
        }
        if !(4..=12).contains(&self.code_length) {
            return Err(RoomPolicyError("code_length must be between 4 and 12"));
        }
        if self.max_name_length < 1 {
            return Err(RoomPolicyError("max_name_length must be at least 1"));
        }
        Ok(())
    }
}

/// Who a connection is, as an identity resolver answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomIdentity {
    /// Stable player id (the user id of an account).
    pub player_id: String,
    /// Display name.
    pub name: String,
}

/// The future an [`IdentityResolver`] answers with.
pub type IdentityResolverFuture<'a> =
    Pin<Box<dyn Future<Output = Option<RoomIdentity>> + Send + 'a>>;

/// Turn a bearer token into an identity, or `None` when it is not valid.
///
/// Implemented for every `Fn(String) -> impl Future<Output = Option<RoomIdentity>>`.
pub trait IdentityResolver: Send + Sync + 'static {
    /// Resolve `token`.
    fn resolve(&self, token: String) -> IdentityResolverFuture<'_>;
}

impl<F, Fut> IdentityResolver for F
where
    F: Fn(String) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Option<RoomIdentity>> + Send + 'static,
{
    fn resolve(&self, token: String) -> IdentityResolverFuture<'_> {
        Box::pin(self(token))
    }
}

/// Why a [`RoomPeer`] could not send: the connection is gone.
pub type RoomPeerError = Box<dyn std::error::Error + Send + Sync>;

/// The future a [`RoomPeer`] answers with.
pub type RoomPeerFuture<'a> = Pin<Box<dyn Future<Output = Result<(), RoomPeerError>> + Send + 'a>>;

/// One live connection, whatever its transport.
///
/// The registry compares peers by identity (the `Arc`), never by value, so
/// a seat knows which connection is its own. A send that fails is ignored
/// by the registry: the connection's own read loop notices the drop.
pub trait RoomPeer: Send + Sync + 'static {
    /// Send one control message.
    fn send_json(&self, message: Value) -> RoomPeerFuture<'_>;

    /// Send one binary relay frame, `[u8 sender slot][payload]`.
    fn send_bytes(&self, data: Vec<u8>) -> RoomPeerFuture<'_>;

    /// Close the connection.
    fn close(&self, code: u16, reason: String) -> RoomPeerFuture<'_>;
}

/// A player seated in a room, as the registry saw it.
///
/// A copy: the registry keeps the live seat, and a `RoomMember` handed back
/// names it for the calls that act on it.
#[derive(Clone, PartialEq, Eq)]
pub struct RoomMember {
    /// Stable player id.
    pub player_id: String,
    /// Display name.
    pub name: String,
    /// Seat number, `0` to `max_players - 1`; addresses binary frames.
    pub slot: u8,
    /// Secret a dropped connection presents to resume.
    pub resume_token: String,
    /// Whether the player had a live connection.
    pub connected: bool,
    pub(super) serial: u64,
}

impl fmt::Debug for RoomMember {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RoomMember")
            .field("player_id", &self.player_id)
            .field("name", &self.name)
            .field("slot", &self.slot)
            .field("connected", &self.connected)
            .finish_non_exhaustive()
    }
}

impl RoomMember {
    /// Describe the player for the other players: `player_id`, `name`,
    /// `slot`, `connected`.
    #[must_use]
    pub fn public(&self) -> Value {
        json!({
            "player_id": self.player_id,
            "name": self.name,
            "slot": self.slot,
            "connected": self.connected,
        })
    }
}

/// One room, as the registry saw it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Room {
    /// The code players join with.
    pub code: String,
    /// Slots.
    pub max_players: u32,
    /// Players, in the order they were seated.
    pub members: Vec<RoomMember>,
    /// The host's player id.
    pub host_id: Option<String>,
    /// `lobby` or `playing`.
    pub state: RoomState,
    pub(super) serial: u64,
}

impl Room {
    /// Describe the room for its players: `code`, `host_id`, `state`,
    /// `max_players` and `players` by slot.
    #[must_use]
    pub fn snapshot(&self) -> Value {
        let mut players: Vec<&RoomMember> = self.members.iter().collect();
        players.sort_by_key(|member| member.slot);
        json!({
            "code": self.code,
            "host_id": self.host_id,
            "state": self.state.value(),
            "max_players": self.max_players,
            "players": players.into_iter().map(RoomMember::public).collect::<Vec<Value>>(),
        })
    }

    /// The lowest free slot, or `None` when the room is full.
    #[must_use]
    pub fn free_slot(&self) -> Option<u8> {
        free_slot(
            self.max_players,
            self.members.iter().map(|member| member.slot),
        )
    }

    /// The player in a slot, or `None` for an empty slot.
    #[must_use]
    pub fn by_slot(&self, slot: u8) -> Option<&RoomMember> {
        self.members.iter().find(|member| member.slot == slot)
    }
}

/// The lowest slot below `max_players` not in `taken`.
pub(super) fn free_slot(max_players: u32, taken: impl Iterator<Item = u8>) -> Option<u8> {
    let taken: BTreeSet<u8> = taken.collect();
    (0..max_players)
        .filter_map(|slot| u8::try_from(slot).ok())
        .find(|slot| !taken.contains(slot))
}
