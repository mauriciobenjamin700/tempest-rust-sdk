//! The room protocol, shared by every transport: Python's
//! `rooms/session.py`.
//!
//! One [`RoomSession`] per connection. It reads control messages (JSON
//! objects with a `type`) and binary relay frames, drives the
//! [`RoomRegistry`], and answers a refusal with
//! `{"type": "error", "code": ..., "message": ..., "request": <type>}`
//! instead of dropping the connection.
//!
//! Client to server: `create {name?, version?, token?}`, `join {code,
//! name?, version?, token?}`, `resume {code, player_id, resume_token}`,
//! `send {data, to?}`, `start`, `end`, `leave`, `echo {t?}`; binary frames
//! `[u8 destination slot | 0xFF for everyone else][payload]`.
//!
//! Server to client: `hello`, `welcome {player_id, resume_token, slot,
//! resumed, room}`, `left {code}`, `player_joined`, `player_left`,
//! `player_disconnected`, `player_reconnected`, `host_changed {host_id}`,
//! `room_state {state}`, `message {from, data}`, `echo {t}`, `error {code,
//! message, request}`, `ping`; binary frames `[u8 sender slot][payload]`.

use std::sync::Arc;

use serde_json::{Map, Value, json};

use super::errors::{RoomError, RoomErrorKind};
use super::model::{Room, RoomIdentity, RoomMember, RoomPeer, RoomState};
use super::registry::{RoomRegistry, SeatOptions};
use crate::python::repr_str;

/// The first message a connection receives: the protocol version, the room
/// size, the grace window, the heartbeat cadence (`heartbeat_seconds`; the
/// client's own watchdog should allow a few of these) and whether a token
/// is required.
#[must_use]
pub fn hello_message(registry: &RoomRegistry, heartbeat_seconds: f64) -> Value {
    let policy = registry.policy();
    json!({
        "type": "hello",
        "protocol_version": policy.protocol_version,
        "max_players": policy.max_players,
        "reconnect_grace_seconds": policy.reconnect_grace_seconds,
        "heartbeat_seconds": heartbeat_seconds,
        "requires_identity": registry.requires_identity(),
    })
}

/// The heartbeat ping of the room protocol, the same on every transport:
/// `{"type": "ping"}`.
#[must_use]
pub fn ping_message() -> Value {
    json!({"type": "ping"})
}

fn bad_request(message: impl Into<String>) -> RoomError {
    RoomError::new(RoomErrorKind::BadRequest, message)
}

fn text(message: &Map<String, Value>, key: &str) -> Option<String> {
    message.get(key).and_then(Value::as_str).map(str::to_owned)
}

/// The protocol state of one connection.
pub struct RoomSession {
    registry: RoomRegistry,
    peer: Arc<dyn RoomPeer>,
    room: Option<Room>,
    member: Option<RoomMember>,
    identity: Option<RoomIdentity>,
}

impl std::fmt::Debug for RoomSession {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RoomSession")
            .field("room", &self.room.as_ref().map(|room| &room.code))
            .field("member", &self.member)
            .field("identity", &self.identity)
            .finish_non_exhaustive()
    }
}

impl RoomSession {
    /// Start a session.
    ///
    /// `identity` is one already resolved at the handshake (a WebSocket
    /// `?token=`); `None` resolves the `token` field of `create` / `join`
    /// when the registry requires one.
    #[must_use]
    pub fn new(
        registry: RoomRegistry,
        peer: Arc<dyn RoomPeer>,
        identity: Option<RoomIdentity>,
    ) -> Self {
        Self {
            registry,
            peer,
            room: None,
            member: None,
            identity,
        }
    }

    /// The room the connection is in, as it was when it entered.
    #[must_use]
    pub fn room(&self) -> Option<&Room> {
        self.room.as_ref()
    }

    /// The connection's seat, as it was when it entered.
    #[must_use]
    pub fn member(&self) -> Option<&RoomMember> {
        self.member.as_ref()
    }

    /// Handle one text frame, expected to be a JSON object.
    pub async fn handle_text(&mut self, raw: &str) {
        match serde_json::from_str::<Value>(raw) {
            Ok(message) => self.handle_json(message).await,
            Err(_) => self.refuse(&bad_request("frame is not JSON"), None).await,
        }
    }

    /// Handle one decoded control message.
    pub async fn handle_json(&mut self, message: Value) {
        let Value::Object(message) = message else {
            return self
                .refuse(&bad_request("message needs a string 'type'"), None)
                .await;
        };
        let Some(kind) = message
            .get("type")
            .and_then(Value::as_str)
            .map(str::to_owned)
        else {
            return self
                .refuse(&bad_request("message needs a string 'type'"), None)
                .await;
        };
        let outcome: Result<(), RoomError> = match kind.as_str() {
            "create" => self.create(&message).await,
            "join" => self.join(&message).await,
            "resume" => self.resume(&message).await,
            "send" => self.send(message).await,
            "start" => self.set_state(RoomState::Playing).await,
            "end" => self.set_state(RoomState::Lobby).await,
            "leave" => self.leave().await,
            "echo" => {
                let t: Value = message.get("t").cloned().unwrap_or(Value::Null);
                let _ = self.peer.send_json(json!({"type": "echo", "t": t})).await;
                Ok(())
            }
            other => Err(bad_request(format!("unknown type {}", repr_str(other)))),
        };
        if let Err(error) = outcome {
            self.refuse(&error, Some(&kind)).await;
        }
    }

    /// Handle one binary relay frame, `[u8 destination slot][payload]`.
    pub async fn handle_binary(&mut self, data: &[u8]) {
        let outcome: Result<(), RoomError> = match (self.seated(), data.split_first()) {
            (Err(error), _) => Err(error),
            (Ok(_), None) => Err(bad_request("binary frame needs a destination slot")),
            (Ok((room, member)), Some((slot, payload))) => {
                self.registry
                    .relay_bytes(&room, &member, *slot, payload)
                    .await
            }
        };
        if let Err(error) = outcome {
            self.refuse(&error, Some("binary")).await;
        }
    }

    /// Report that the connection dropped (the seat waits for a resume).
    ///
    /// The bookkeeping runs in its own task, awaited here: a transport
    /// calls this while it is being torn down, often by cancellation, and
    /// the seat must not stay marked connected to a dead peer.
    pub async fn close(&mut self) {
        let (Some(room), Some(member)) = (self.room.take(), self.member.take()) else {
            return;
        };
        let registry: RoomRegistry = self.registry.clone();
        let peer: Arc<dyn RoomPeer> = Arc::clone(&self.peer);
        let _ = tokio::spawn(async move { registry.disconnect(&room, &member, &peer).await }).await;
    }

    /// Answer a refusal without closing the connection.
    pub async fn refuse(&self, error: &RoomError, request: Option<&str>) {
        let _ = self
            .peer
            .send_json(json!({
                "type": "error",
                "code": error.code(),
                "message": error.message,
                "request": request,
            }))
            .await;
    }

    fn seated(&self) -> Result<(Room, RoomMember), RoomError> {
        match (&self.room, &self.member) {
            (Some(room), Some(member)) => Ok((room.clone(), member.clone())),
            _ => Err(RoomError::new(
                RoomErrorKind::NotInRoom,
                "create, join or resume a room first",
            )),
        }
    }

    fn not_seated(&self) -> Result<(), RoomError> {
        if self.room.is_some() {
            return Err(RoomError::new(
                RoomErrorKind::AlreadyInRoom,
                "leave the current room first",
            ));
        }
        Ok(())
    }

    async fn identity_for(
        &mut self,
        message: &Map<String, Value>,
    ) -> Result<Option<RoomIdentity>, RoomError> {
        if self.identity.is_none() && self.registry.requires_identity() {
            self.identity = self
                .registry
                .identify(message.get("token").and_then(Value::as_str))
                .await?;
        }
        Ok(self.identity.clone())
    }

    async fn welcome(&mut self, room: Room, member: RoomMember, resumed: bool) {
        let message: Value = json!({
            "type": "welcome",
            "player_id": member.player_id,
            "resume_token": member.resume_token,
            "slot": member.slot,
            "resumed": resumed,
            "room": room.snapshot(),
        });
        self.room = Some(room);
        self.member = Some(member);
        let _ = self.peer.send_json(message).await;
    }

    async fn create(&mut self, message: &Map<String, Value>) -> Result<(), RoomError> {
        self.not_seated()?;
        let identity: Option<RoomIdentity> = self.identity_for(message).await?;
        let (room, member) = self
            .registry
            .create(
                &self.peer,
                SeatOptions {
                    name: text(message, "name"),
                    version: text(message, "version"),
                    identity,
                },
            )
            .await?;
        self.welcome(room, member, false).await;
        Ok(())
    }

    async fn join(&mut self, message: &Map<String, Value>) -> Result<(), RoomError> {
        self.not_seated()?;
        let Some(code) = text(message, "code").filter(|code| !code.is_empty()) else {
            return Err(bad_request("join needs a 'code'"));
        };
        let identity: Option<RoomIdentity> = self.identity_for(message).await?;
        let (room, member) = self
            .registry
            .join(
                &code,
                &self.peer,
                SeatOptions {
                    name: text(message, "name"),
                    version: text(message, "version"),
                    identity,
                },
            )
            .await?;
        self.welcome(room, member, false).await;
        Ok(())
    }

    async fn resume(&mut self, message: &Map<String, Value>) -> Result<(), RoomError> {
        self.not_seated()?;
        let fields: [Option<String>; 3] = ["code", "player_id", "resume_token"]
            .map(|key| text(message, key).filter(|value| !value.is_empty()));
        let [Some(code), Some(player_id), Some(token)] = fields else {
            return Err(bad_request(
                "resume needs 'code', 'player_id', 'resume_token'",
            ));
        };
        let (room, member) = self
            .registry
            .resume(&code, &player_id, &token, &self.peer)
            .await?;
        self.welcome(room, member, true).await;
        Ok(())
    }

    async fn send(&mut self, mut message: Map<String, Value>) -> Result<(), RoomError> {
        let (room, member) = self.seated()?;
        let Some(data) = message.remove("data") else {
            return Err(bad_request("send needs 'data'"));
        };
        let to: Option<String> = match message.get("to") {
            None | Some(Value::Null) => None,
            Some(Value::String(to)) => Some(to.clone()),
            Some(_) => return Err(bad_request("'to' must be a player id")),
        };
        self.registry
            .relay_json(&room, &member, data, to.as_deref())
            .await
    }

    async fn set_state(&mut self, state: RoomState) -> Result<(), RoomError> {
        let (room, member) = self.seated()?;
        self.registry.set_state(&room, &member, state).await
    }

    async fn leave(&mut self) -> Result<(), RoomError> {
        let (room, member) = self.seated()?;
        self.room = None;
        self.member = None;
        self.registry.leave(&room, &member).await;
        let _ = self
            .peer
            .send_json(json!({"type": "left", "code": room.code}))
            .await;
        Ok(())
    }
}
