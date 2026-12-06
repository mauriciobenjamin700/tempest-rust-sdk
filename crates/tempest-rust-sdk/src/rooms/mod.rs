//! Online multiplayer rooms: a relay server for games, behind the `rooms`
//! feature. Python's `rooms`.
//!
//! The server groups players into rooms joined by a short code, tells them
//! who the host is, relays their messages (JSON or opaque game bytes)
//! stamped with the sender it knows, and keeps a dropped player's seat for
//! a grace window. It never simulates the game: authority stays with the
//! clients.
//!
//! - [`RoomRegistry`] + [`RoomPolicy`]: the rooms, in this process.
//! - [`RoomSession`]: the protocol of one connection, over any
//!   [`RoomPeer`].
//! - [`serve_game_rooms_tcp`]: the protocol over raw TCP.
//!
//! The WebSocket endpoint (Python's `make_game_room_router`) arrives with
//! the `websockets` port (D50): a transport is a [`RoomPeer`] plus a read
//! loop that feeds a [`RoomSession`].

mod errors;
mod model;
mod registry;
mod session;
mod tcp;

pub use errors::{RoomError, RoomErrorKind};
pub use model::{
    BROADCAST_SLOT, IdentityResolver, IdentityResolverFuture, REPLACED_CLOSE_CODE,
    ROOM_CODE_ALPHABET, Room, RoomIdentity, RoomMember, RoomPeer, RoomPeerError, RoomPeerFuture,
    RoomPolicy, RoomPolicyError, RoomState,
};
pub use registry::{RoomClock, RoomRegistry, RoomRegistryOptions, SeatOptions};
pub use session::{RoomSession, hello_message, ping_message};
pub use tcp::{
    DEFAULT_MAX_FRAME_BYTES, FRAME_BINARY, FRAME_HEADER_SIZE, FRAME_JSON, FrameTooLargeError,
    ReadFrameError, ServeGameRoomsError, TcpRoomPeer, TcpRoomServer, TcpRoomServerOptions,
    encode_frame, read_frame, serve_game_rooms_tcp,
};
