//! Game rooms in memory: codes, slots, host, presence, reconnection and
//! relay. Python's `RoomRegistry`.
//!
//! The registry never simulates a game: it groups players into rooms,
//! tells them who the host is, stamps every relayed message with the sender
//! the server knows (never one the client claims), and keeps a dropped
//! player's seat for a grace window so a phone that switched from Wi-Fi to
//! 4G resumes in the same room. State lives in this process: every player
//! of a room must reach the same replica.

use std::collections::HashMap;
use std::fmt::{self, Write};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use indexmap::IndexMap;
use serde_json::{Value, json};
use tokio::task::AbortHandle;
use unicode_normalization::UnicodeNormalization;

use super::errors::{RoomError, RoomErrorKind};
use super::model::{
    BROADCAST_SLOT, IdentityResolver, REPLACED_CLOSE_CODE, ROOM_CODE_ALPHABET, Room, RoomIdentity,
    RoomMember, RoomPeer, RoomPolicy, RoomPolicyError, RoomState, free_slot,
};
use crate::encoding::encode_base64;
use crate::python::{compare_digest, is_python_whitespace, repr_str};

/// A monotonic time source in seconds, as Python's `time.monotonic`.
pub type RoomClock = Arc<dyn Fn() -> f64 + Send + Sync>;

/// The optional arguments of [`RoomRegistry::new`].
#[derive(Clone, Default)]
pub struct RoomRegistryOptions {
    /// Turns a bearer token into an identity. When set, every connection
    /// needs a valid token and its player id comes from it; `None` admits
    /// guests, each given a random player id.
    pub identity_resolver: Option<Arc<dyn IdentityResolver>>,
    /// Monotonic time source for the rate limit (tests); `None` reads the
    /// process's monotonic clock.
    pub clock: Option<RoomClock>,
}

impl fmt::Debug for RoomRegistryOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RoomRegistryOptions")
            .field("identity_resolver", &self.identity_resolver.is_some())
            .field("clock", &self.clock.is_some())
            .finish()
    }
}

/// What a guest or an identified player sends to take a seat.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SeatOptions {
    /// Display name, for a guest.
    pub name: Option<String>,
    /// Protocol version the client speaks.
    pub version: Option<String>,
    /// Resolved identity, if any.
    pub identity: Option<RoomIdentity>,
}

struct Seat {
    player_id: String,
    name: String,
    slot: u8,
    resume_token: String,
    peer: Option<Arc<dyn RoomPeer>>,
    tokens: f64,
    refilled_at: f64,
    warned_at: f64,
    grace: Option<AbortHandle>,
    serial: u64,
}

impl Seat {
    fn view(&self) -> RoomMember {
        RoomMember {
            player_id: self.player_id.clone(),
            name: self.name.clone(),
            slot: self.slot,
            resume_token: self.resume_token.clone(),
            connected: self.peer.is_some(),
            serial: self.serial,
        }
    }
}

struct RoomData {
    code: String,
    max_players: u32,
    members: IndexMap<String, Seat>,
    host_id: Option<String>,
    state: RoomState,
    serial: u64,
}

impl RoomData {
    fn view(&self) -> Room {
        Room {
            code: self.code.clone(),
            max_players: self.max_players,
            members: self.members.values().map(Seat::view).collect(),
            host_id: self.host_id.clone(),
            state: self.state,
            serial: self.serial,
        }
    }

    fn peers(&self, exclude: Option<u64>) -> Vec<Arc<dyn RoomPeer>> {
        self.members
            .values()
            .filter(|seat| Some(seat.serial) != exclude)
            .filter_map(|seat| seat.peer.clone())
            .collect()
    }
}

#[derive(Default)]
struct State {
    rooms: HashMap<String, RoomData>,
    serials: u64,
}

impl State {
    fn next_serial(&mut self) -> u64 {
        self.serials += 1;
        self.serials
    }

    fn room(&mut self, room: &Room) -> Option<&mut RoomData> {
        self.rooms
            .get_mut(&room.code)
            .filter(|data| data.serial == room.serial)
    }
}

struct Inner {
    policy: RoomPolicy,
    identity_resolver: Option<Arc<dyn IdentityResolver>>,
    clock: RoomClock,
    state: Mutex<State>,
}

/// Every room of one game server, in this process. Cheap to clone: the
/// clones share the rooms.
#[derive(Clone)]
pub struct RoomRegistry {
    inner: Arc<Inner>,
}

impl fmt::Debug for RoomRegistry {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RoomRegistry")
            .field("policy", &self.inner.policy)
            .field("room_count", &self.room_count())
            .finish_non_exhaustive()
    }
}

fn monotonic() -> f64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes: [u8; N] = [0; N];
    getrandom::fill(&mut bytes).expect("the OS random source is available");
    bytes
}

fn peer_is(left: &Arc<dyn RoomPeer>, right: &Arc<dyn RoomPeer>) -> bool {
    std::ptr::addr_eq(Arc::as_ptr(left), Arc::as_ptr(right))
}

async fn send_quietly(peer: &Arc<dyn RoomPeer>, message: Value) {
    if let Err(error) = peer.send_json(message).await {
        tracing::debug!(target: "tempest.rooms", "room send failed: {error}");
    }
}

async fn send_bytes_quietly(peer: &Arc<dyn RoomPeer>, data: Vec<u8>) {
    if let Err(error) = peer.send_bytes(data).await {
        tracing::debug!(target: "tempest.rooms", "room send failed: {error}");
    }
}

async fn close_quietly(peer: Arc<dyn RoomPeer>) {
    let _ = peer.close(REPLACED_CLOSE_CODE, "replaced".to_owned()).await;
}

async fn emit(peers: Vec<Arc<dyn RoomPeer>>, message: &Value) {
    for peer in &peers {
        send_quietly(peer, message.clone()).await;
    }
}

/// A message over the rate limit: refused once a second, dropped silently
/// in between.
enum RateRefusal {
    Refused(RoomError),
    Dropped,
}

impl RoomRegistry {
    /// Build an empty registry.
    ///
    /// # Errors
    ///
    /// [`RoomPolicyError`] when a bound of `policy` is out of range.
    pub fn new(policy: RoomPolicy, options: RoomRegistryOptions) -> Result<Self, RoomPolicyError> {
        policy.check()?;
        Ok(Self {
            inner: Arc::new(Inner {
                policy,
                identity_resolver: options.identity_resolver,
                clock: options.clock.unwrap_or_else(|| Arc::new(monotonic)),
                state: Mutex::new(State::default()),
            }),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn now(&self) -> f64 {
        (self.inner.clock)()
    }

    /// The rules every room follows.
    #[must_use]
    pub fn policy(&self) -> &RoomPolicy {
        &self.inner.policy
    }

    /// Whether connections must present a valid token.
    #[must_use]
    pub fn requires_identity(&self) -> bool {
        self.inner.identity_resolver.is_some()
    }

    /// How many rooms are open.
    #[must_use]
    pub fn room_count(&self) -> usize {
        self.state().rooms.len()
    }

    /// An open room, by code in any case.
    #[must_use]
    pub fn get(&self, code: &str) -> Option<Room> {
        self.state()
            .rooms
            .get(&normalize_code(code))
            .map(RoomData::view)
    }

    /// Resolve a connection's identity.
    ///
    /// # Errors
    ///
    /// `unauthorized` when a resolver is configured and the token is
    /// missing, empty or not valid.
    pub async fn identify(&self, token: Option<&str>) -> Result<Option<RoomIdentity>, RoomError> {
        let Some(resolver) = &self.inner.identity_resolver else {
            return Ok(None);
        };
        let identity: Option<RoomIdentity> = match token {
            Some(token) if !token.is_empty() => resolver.resolve(token.to_owned()).await,
            _ => None,
        };
        identity
            .map(Some)
            .ok_or_else(|| RoomError::new(RoomErrorKind::Unauthorized, "a valid token is required"))
    }

    fn check_version(&self, version: Option<&str>) -> Result<(), RoomError> {
        let Some(expected) = &self.inner.policy.protocol_version else {
            return Ok(());
        };
        if version == Some(expected.as_str()) {
            return Ok(());
        }
        Err(RoomError::new(
            RoomErrorKind::ProtocolVersion,
            format!(
                "server speaks protocol {}, client sent {}",
                repr_str(expected),
                version.map_or_else(|| "None".to_owned(), repr_str)
            ),
        ))
    }

    fn clean_name(&self, name: Option<&str>, slot: u8) -> String {
        let normalized: String = name.unwrap_or_default().nfc().collect();
        let spaced: String = normalized
            .chars()
            .map(|character| {
                if character <= '\x1f' || character == '\x7f' {
                    ' '
                } else {
                    character
                }
            })
            .collect();
        let collapsed: String = spaced
            .split(is_python_whitespace)
            .filter(|word| !word.is_empty())
            .collect::<Vec<&str>>()
            .join(" ");
        let cut: String = collapsed
            .chars()
            .take(self.inner.policy.max_name_length)
            .collect();
        if cut.is_empty() {
            format!("Player {}", u32::from(slot) + 1)
        } else {
            cut
        }
    }

    fn new_code(&self, state: &State) -> String {
        let alphabet: &[u8] = ROOM_CODE_ALPHABET.as_bytes();
        loop {
            let code: String = (0..self.inner.policy.code_length)
                .map(|_| char::from(alphabet[usize::from(random_bytes::<1>()[0]) % alphabet.len()]))
                .collect();
            if !state.rooms.contains_key(&code) {
                return code;
            }
        }
    }

    fn seat(
        &self,
        state: &mut State,
        code: &str,
        peer: &Arc<dyn RoomPeer>,
        name: Option<&str>,
        identity: Option<&RoomIdentity>,
    ) -> Result<RoomMember, RoomError> {
        let serial: u64 = state.next_serial();
        let refilled_at: f64 = self.now();
        let room: &mut RoomData = state.rooms.get_mut(code).expect("the room is open");
        let Some(slot) = free_slot(
            room.max_players,
            room.members.values().map(|seat| seat.slot),
        ) else {
            return Err(RoomError::new(
                RoomErrorKind::RoomFull,
                format!("room {} is full", room.code),
            ));
        };
        let player_id: String = identity.map_or_else(
            || {
                random_bytes::<8>()
                    .iter()
                    .fold(String::with_capacity(16), |mut hex, byte| {
                        let _ = write!(hex, "{byte:02x}");
                        hex
                    })
            },
            |identity| identity.player_id.clone(),
        );
        let seat: Seat = Seat {
            player_id: player_id.clone(),
            name: self.clean_name(identity.map_or(name, |identity| Some(&identity.name)), slot),
            slot,
            resume_token: encode_base64(&random_bytes::<24>()),
            peer: Some(Arc::clone(peer)),
            tokens: f64::from(self.inner.policy.burst),
            refilled_at,
            warned_at: f64::NEG_INFINITY,
            grace: None,
            serial,
        };
        let member: RoomMember = seat.view();
        room.members.insert(player_id.clone(), seat);
        if room.host_id.is_none() {
            room.host_id = Some(player_id);
        }
        Ok(member)
    }

    /// Open a room with the caller as host in slot `0`.
    ///
    /// # Errors
    ///
    /// `version_mismatch` on a version mismatch; `server_full` when
    /// `max_rooms` rooms are open.
    #[expect(
        clippy::unused_async,
        reason = "a coroutine in Python, and awaited like `join` and `resume`"
    )]
    pub async fn create(
        &self,
        peer: &Arc<dyn RoomPeer>,
        options: SeatOptions,
    ) -> Result<(Room, RoomMember), RoomError> {
        self.check_version(options.version.as_deref())?;
        let mut state = self.state();
        if state.rooms.len() >= self.inner.policy.max_rooms {
            return Err(RoomError::new(
                RoomErrorKind::ServerFull,
                "the server holds its maximum of rooms",
            ));
        }
        let code: String = self.new_code(&state);
        let serial: u64 = state.next_serial();
        state.rooms.insert(
            code.clone(),
            RoomData {
                code: code.clone(),
                max_players: self.inner.policy.max_players,
                members: IndexMap::new(),
                host_id: None,
                state: RoomState::Lobby,
                serial,
            },
        );
        let member: RoomMember = self.seat(
            &mut state,
            &code,
            peer,
            options.name.as_deref(),
            options.identity.as_ref(),
        )?;
        let room: Room = state.rooms[&code].view();
        Ok((room, member))
    }

    /// Seat the caller in an open room.
    ///
    /// An identified player already seated there (a second connection of
    /// the same account) takes the seat over, as a resume would.
    ///
    /// # Errors
    ///
    /// `version_mismatch`, `room_not_found`, `room_in_match` (the room is
    /// playing and locks) or `room_full`.
    pub async fn join(
        &self,
        code: &str,
        peer: &Arc<dyn RoomPeer>,
        options: SeatOptions,
    ) -> Result<(Room, RoomMember), RoomError> {
        self.check_version(options.version.as_deref())?;
        let (room, member, old, joined): (Room, RoomMember, Option<Arc<dyn RoomPeer>>, bool) = {
            let mut state = self.state();
            let key: String = normalize_code(code);
            let Some(data) = state.rooms.get_mut(&key) else {
                return Err(RoomError::new(
                    RoomErrorKind::RoomNotFound,
                    format!("no room with code {}", repr_str(code)),
                ));
            };
            let seated: Option<&mut Seat> = options
                .identity
                .as_ref()
                .and_then(|identity| data.members.get_mut(&identity.player_id));
            if let Some(seat) = seated {
                let old: Option<Arc<dyn RoomPeer>> = attach(seat, peer);
                let member: RoomMember = seat.view();
                (data.view(), member, old, false)
            } else {
                if data.state == RoomState::Playing && self.inner.policy.lock_when_playing {
                    return Err(RoomError::new(
                        RoomErrorKind::RoomInMatch,
                        format!("room {} is playing", data.code),
                    ));
                }
                let member: RoomMember = self.seat(
                    &mut state,
                    &key,
                    peer,
                    options.name.as_deref(),
                    options.identity.as_ref(),
                )?;
                (state.rooms[&key].view(), member, None, true)
            }
        };
        if let Some(old) = old {
            close_quietly(old).await;
        }
        let kind: &str = if joined {
            "player_joined"
        } else {
            "player_reconnected"
        };
        let peers: Vec<Arc<dyn RoomPeer>> = self.peers(&room, Some(member.serial));
        emit(peers, &json!({"type": kind, "player": member.public()})).await;
        Ok((room, member))
    }

    /// Put a dropped (or replaced) player back in their seat.
    ///
    /// # Errors
    ///
    /// `resume_rejected` when the room, the seat or the token does not
    /// match (the grace window may have run out).
    pub async fn resume(
        &self,
        code: &str,
        player_id: &str,
        resume_token: &str,
        peer: &Arc<dyn RoomPeer>,
    ) -> Result<(Room, RoomMember), RoomError> {
        let (room, member, old) = {
            let mut state = self.state();
            let seat: Option<&mut RoomData> = state.rooms.get_mut(&normalize_code(code));
            let Some(data) = seat else {
                return Err(resume_rejected());
            };
            let Some(seat) = data.members.get_mut(player_id) else {
                return Err(resume_rejected());
            };
            if !compare_digest(seat.resume_token.as_bytes(), resume_token.as_bytes()) {
                return Err(resume_rejected());
            }
            let old: Option<Arc<dyn RoomPeer>> = attach(seat, peer);
            let member: RoomMember = seat.view();
            (data.view(), member, old)
        };
        if let Some(old) = old {
            close_quietly(old).await;
        }
        let peers: Vec<Arc<dyn RoomPeer>> = self.peers(&room, Some(member.serial));
        emit(
            peers,
            &json!({"type": "player_reconnected", "player": member.public()}),
        )
        .await;
        Ok((room, member))
    }

    fn peers(&self, room: &Room, exclude: Option<u64>) -> Vec<Arc<dyn RoomPeer>> {
        self.state()
            .room(room)
            .map(|data| data.peers(exclude))
            .unwrap_or_default()
    }

    /// Remove a player at once, freeing the slot.
    pub async fn leave(&self, room: &Room, member: &RoomMember) {
        let new_host: Option<String> = {
            let mut state = self.state();
            remove(&mut state, room, member)
        };
        self.announce_removal(room, member, new_host).await;
    }

    /// Note that a connection dropped, keeping the seat for the grace
    /// window.
    ///
    /// Does nothing when `peer` is no longer the seat's connection (the
    /// player already resumed elsewhere).
    pub async fn disconnect(&self, room: &Room, member: &RoomMember, peer: &Arc<dyn RoomPeer>) {
        let grace: f64 = self.inner.policy.reconnect_grace_seconds;
        let removed: Option<Option<String>> = {
            let mut state = self.state();
            let Some(seat) = state
                .room(room)
                .and_then(|data| data.members.get_mut(&member.player_id))
                .filter(|seat| seat.serial == member.serial)
            else {
                return;
            };
            if !seat
                .peer
                .as_ref()
                .is_some_and(|current| peer_is(current, peer))
            {
                return;
            }
            seat.peer = None;
            if grace <= 0.0 {
                Some(remove(&mut state, room, member))
            } else {
                let registry: Self = self.clone();
                let (room, member): (Room, RoomMember) = (room.clone(), member.clone());
                let task = tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_secs_f64(grace)).await;
                    registry.expire(&room, &member).await;
                });
                seat.grace = Some(task.abort_handle());
                None
            }
        };
        if let Some(new_host) = removed {
            self.announce_removal(room, member, new_host).await;
            return;
        }
        let peers: Vec<Arc<dyn RoomPeer>> = self.peers(room, None);
        emit(
            peers,
            &json!({
                "type": "player_disconnected",
                "player_id": member.player_id,
                "slot": member.slot,
                "grace_seconds": grace,
            }),
        )
        .await;
    }

    async fn expire(&self, room: &Room, member: &RoomMember) {
        let new_host: Option<String> = {
            let mut state = self.state();
            let Some(seat) = state
                .room(room)
                .and_then(|data| data.members.get_mut(&member.player_id))
                .filter(|seat| seat.serial == member.serial && seat.peer.is_none())
            else {
                return;
            };
            seat.grace = None;
            remove(&mut state, room, member)
        };
        self.announce_removal(room, member, new_host).await;
    }

    async fn announce_removal(&self, room: &Room, member: &RoomMember, new_host: Option<String>) {
        emit(
            self.peers(room, None),
            &json!({"type": "player_left", "player_id": member.player_id, "slot": member.slot}),
        )
        .await;
        if let Some(host_id) = new_host {
            emit(
                self.peers(room, None),
                &json!({"type": "host_changed", "host_id": host_id}),
            )
            .await;
        }
    }

    /// Move the room between `lobby` and `playing` (host only).
    ///
    /// # Errors
    ///
    /// `not_host` when the caller is not the host.
    pub async fn set_state(
        &self,
        room: &Room,
        member: &RoomMember,
        new_state: RoomState,
    ) -> Result<(), RoomError> {
        let peers: Vec<Arc<dyn RoomPeer>> = {
            let mut state = self.state();
            let data: Option<&mut RoomData> = state.room(room);
            let Some(data) = data.filter(|data| data.host_id.as_deref() == Some(&member.player_id))
            else {
                return Err(RoomError::new(
                    RoomErrorKind::NotHost,
                    "only the host may start or end a match",
                ));
            };
            data.state = new_state;
            data.peers(None)
        };
        emit(
            peers,
            &json!({"type": "room_state", "state": new_state.value()}),
        )
        .await;
        Ok(())
    }

    fn take_token(&self, seat: &mut Seat) -> bool {
        let now: f64 = self.now();
        let policy: &RoomPolicy = &self.inner.policy;
        seat.tokens = f64::from(policy.burst)
            .min(seat.tokens + (now - seat.refilled_at) * policy.messages_per_second);
        seat.refilled_at = now;
        if seat.tokens < 1.0 {
            return false;
        }
        seat.tokens -= 1.0;
        true
    }

    fn check_rate(&self, seat: &mut Seat) -> Result<(), RateRefusal> {
        if self.take_token(seat) {
            return Ok(());
        }
        let now: f64 = self.now();
        if now - seat.warned_at >= 1.0 {
            seat.warned_at = now;
            return Err(RateRefusal::Refused(RoomError::new(
                RoomErrorKind::RateLimited,
                "too many messages; slow down",
            )));
        }
        Err(RateRefusal::Dropped)
    }

    fn rated<T>(
        &self,
        room: &Room,
        member: &RoomMember,
        then: impl FnOnce(&RoomData) -> Result<T, RoomError>,
    ) -> Result<Option<T>, RoomError> {
        let mut state = self.state();
        let Some(data) = state.room(room) else {
            return Err(not_in_room());
        };
        let Some(seat) = data
            .members
            .get_mut(&member.player_id)
            .filter(|seat| seat.serial == member.serial)
        else {
            return Err(not_in_room());
        };
        match self.check_rate(seat) {
            Ok(()) => then(data).map(Some),
            Err(RateRefusal::Dropped) => Ok(None),
            Err(RateRefusal::Refused(error)) => Err(error),
        }
    }

    /// Relay a JSON message, stamped with the sender the server knows.
    ///
    /// Delivered as `{"type": "message", "from": <player_id>, "data": ...}`
    /// to every other connected player, or only to `to`.
    ///
    /// # Errors
    ///
    /// `message_not_allowed` when an allow list is set and `data` is not an
    /// object with an allowed string `type`; `rate_limited` over the rate
    /// limit; `player_not_found` when `to` is not in the room.
    pub async fn relay_json(
        &self,
        room: &Room,
        member: &RoomMember,
        data: Value,
        to: Option<&str>,
    ) -> Result<(), RoomError> {
        if let Some(allowed) = &self.inner.policy.allowed_message_types {
            let kind: Option<&str> = data.get("type").and_then(Value::as_str);
            if !kind.is_some_and(|kind| allowed.contains(kind)) {
                return Err(RoomError::new(
                    RoomErrorKind::MessageNotAllowed,
                    "message type not allowed",
                ));
            }
        }
        let targets: Option<Vec<Arc<dyn RoomPeer>>> =
            self.rated(room, member, |data| match to {
                None => Ok(data.peers(Some(member.serial))),
                Some(to) => data.members.get(to).map_or_else(
                    || {
                        Err(RoomError::new(
                            RoomErrorKind::PlayerNotFound,
                            format!("no player {} in the room", repr_str(to)),
                        ))
                    },
                    |target| Ok(target.peer.clone().into_iter().collect()),
                ),
            })?;
        let message: Value = json!({"type": "message", "from": member.player_id, "data": data});
        emit(targets.unwrap_or_default(), &message).await;
        Ok(())
    }

    /// Relay a binary frame, prefixed with the sender's slot.
    ///
    /// # Errors
    ///
    /// `rate_limited` over the rate limit; `player_not_found` when `slot`
    /// is empty.
    pub async fn relay_bytes(
        &self,
        room: &Room,
        member: &RoomMember,
        slot: u8,
        payload: &[u8],
    ) -> Result<(), RoomError> {
        let targets: Option<Vec<Arc<dyn RoomPeer>>> = self.rated(room, member, |data| {
            if slot == BROADCAST_SLOT {
                return Ok(data.peers(Some(member.serial)));
            }
            data.members
                .values()
                .find(|seat| seat.slot == slot)
                .map(|target| target.peer.clone().into_iter().collect())
                .ok_or_else(|| {
                    RoomError::new(
                        RoomErrorKind::PlayerNotFound,
                        format!("slot {slot} is empty"),
                    )
                })
        })?;
        let mut frame: Vec<u8> = Vec::with_capacity(payload.len() + 1);
        frame.push(member.slot);
        frame.extend_from_slice(payload);
        for peer in &targets.unwrap_or_default() {
            send_bytes_quietly(peer, frame.clone()).await;
        }
        Ok(())
    }
}

/// Python's `code.strip().upper()`.
fn normalize_code(code: &str) -> String {
    crate::python::strip(code).to_uppercase()
}

fn resume_rejected() -> RoomError {
    RoomError::new(RoomErrorKind::ResumeRejected, "no seat to resume")
}

fn not_in_room() -> RoomError {
    RoomError::new(
        RoomErrorKind::NotInRoom,
        "create, join or resume a room first",
    )
}

/// Give a seat a new connection; the one it replaced, to close outside the
/// lock.
fn attach(seat: &mut Seat, peer: &Arc<dyn RoomPeer>) -> Option<Arc<dyn RoomPeer>> {
    if let Some(grace) = seat.grace.take() {
        grace.abort();
    }
    let old: Option<Arc<dyn RoomPeer>> = seat.peer.take().filter(|current| !peer_is(current, peer));
    seat.peer = Some(Arc::clone(peer));
    old
}

/// Drop a seat, close an empty room, hand the host over; the new host's id
/// when it changed.
fn remove(state: &mut State, room: &Room, member: &RoomMember) -> Option<String> {
    let data: &mut RoomData = state.room(room)?;
    if data
        .members
        .get(&member.player_id)
        .is_none_or(|seat| seat.serial != member.serial)
    {
        return None;
    }
    let seat: Seat = data.members.shift_remove(&member.player_id)?;
    if let Some(grace) = seat.grace {
        grace.abort();
    }
    if data.members.is_empty() {
        state.rooms.remove(&room.code);
        return None;
    }
    if data.host_id.as_deref() != Some(&member.player_id) {
        return None;
    }
    let next: &Seat = data
        .members
        .values()
        .min_by_key(|seat| (seat.peer.is_none(), seat.slot))?;
    data.host_id = Some(next.player_id.clone());
    data.host_id.clone()
}
