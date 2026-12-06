//! Refusals a game room server answers with, each with a stable `code`:
//! Python's `rooms/errors.py`.
//!
//! A client dispatches on `code` (sent as `{"type": "error", "code": ...}`),
//! never on the message, which is for a log or a developer.

use std::fmt;

/// Which refusal a [`RoomError`] is: one variant per Python exception class
/// (`RoomNotFoundError` is [`RoomErrorKind::RoomNotFound`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RoomErrorKind {
    /// No room has that code (or it closed).
    RoomNotFound,
    /// Every slot of the room is taken.
    RoomFull,
    /// The room is playing and does not take new players.
    RoomInMatch,
    /// The server already holds its maximum number of rooms.
    ServerFull,
    /// The client speaks another protocol version than the server.
    ProtocolVersion,
    /// Only the room's host may do that.
    NotHost,
    /// The connection has not created, joined or resumed a room yet.
    NotInRoom,
    /// The connection is already in a room; leave it first.
    AlreadyInRoom,
    /// The addressed player is not in the room.
    PlayerNotFound,
    /// The resume token does not match, or the grace window ran out.
    ResumeRejected,
    /// The player sent more messages than the policy allows.
    RateLimited,
    /// The relayed message's `type` is not on the policy's allow list.
    MessageNotAllowed,
    /// The server requires an identity token and none (or a bad one) came.
    Unauthorized,
    /// The frame is not a message the protocol defines.
    BadRequest,
}

impl RoomErrorKind {
    /// The stable identifier the client dispatches on.
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Self::RoomNotFound => "room_not_found",
            Self::RoomFull => "room_full",
            Self::RoomInMatch => "room_in_match",
            Self::ServerFull => "server_full",
            Self::ProtocolVersion => "version_mismatch",
            Self::NotHost => "not_host",
            Self::NotInRoom => "not_in_room",
            Self::AlreadyInRoom => "already_in_room",
            Self::PlayerNotFound => "player_not_found",
            Self::ResumeRejected => "resume_rejected",
            Self::RateLimited => "rate_limited",
            Self::MessageNotAllowed => "message_not_allowed",
            Self::Unauthorized => "unauthorized",
            Self::BadRequest => "bad_request",
        }
    }
}

/// A request the room server refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomError {
    /// Which refusal it is.
    pub kind: RoomErrorKind,
    /// Human-readable description.
    pub message: String,
}

impl RoomError {
    /// Build a refusal.
    #[must_use]
    pub fn new(kind: RoomErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    /// The stable identifier the client dispatches on.
    #[must_use]
    pub fn code(&self) -> &'static str {
        self.kind.code()
    }
}

impl fmt::Display for RoomError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for RoomError {}
