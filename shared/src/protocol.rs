//! UDP wire protocol between client and server.
//!
//! # Framing
//!
//! Every datagram is a single bincode-encoded [`ClientMessage`] or
//! [`ServerMessage`]. UDP already delimits datagrams, so we do not need a
//! length prefix — one packet in, one message out.
//!
//! # Reliability
//!
//! UDP can drop, duplicate or reorder packets. We handle this pragmatically:
//!
//! * **Connect / ConnectAck / Disconnect** are *reliability-sensitive*. The
//!   client keeps re-sending [`ClientMessage::Connect`] until it receives a
//!   [`ServerMessage::ConnectAck`]. Both are idempotent, so duplicates are
//!   harmless.
//! * **Input** carries a monotonically increasing `seq`. The server ignores an
//!   input whose `seq` is not newer than the last one it processed for that
//!   player, which discards stale/reordered packets.
//! * **StateUpdate** carries a `tick`. The client renders only the newest tick
//!   it has seen and drops anything older. Lost updates simply mean the client
//!   waits ~16 ms for the next one — no retransmit needed.
//! * **Ping / Pong** echo a client timestamp for round-trip-time measurement.

use serde::{Deserialize, Serialize};

use crate::math::Vec2;
use crate::maze::Maze;

/// Unique per-session identifier the server assigns to each connected player.
pub type PlayerId = u32;

/// Messages sent from a client to the server.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ClientMessage {
    /// Request to join the game with a chosen display name.
    Connect { name: String },

    /// A gameplay input sample. `seq` strictly increases per client.
    Input {
        seq: u32,
        input: PlayerInput,
    },

    /// Latency probe. `client_time_ms` is echoed back in [`ServerMessage::Pong`].
    Ping { client_time_ms: u64 },

    /// Graceful leave. Sent (a few times, best-effort) on quit.
    Disconnect,
}

/// Messages sent from the server to a client.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ServerMessage {
    /// Sent in response to a successful [`ClientMessage::Connect`]. Carries the
    /// assigned id and the full maze so the client can build its world.
    ConnectAck {
        player_id: PlayerId,
        maze: Maze,
        tick_rate: u32,
    },

    /// The server rejected the connection (e.g. it is full).
    ConnectDenied { reason: String },

    /// Authoritative world snapshot for one simulation tick.
    StateUpdate {
        tick: u64,
        players: Vec<PlayerState>,
        events: Vec<GameEvent>,
    },

    /// Reply to [`ClientMessage::Ping`].
    Pong { client_time_ms: u64 },

    /// The server dropped this client (timeout, kick, or shutdown).
    Kicked { reason: String },
}

/// One sample of a player's intent for a frame. All fields are relative so the
/// server stays authoritative over the resulting position.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct PlayerInput {
    /// Forward/back intent in [-1, 1].
    pub forward: f32,
    /// Strafe left/right intent in [-1, 1].
    pub strafe: f32,
    /// Turn intent in [-1, 1] (negative = left, positive = right).
    pub turn: f32,
    /// True on the frame the fire button was pressed.
    pub shoot: bool,
    /// Seconds this input represents (client frame delta), clamped by server.
    pub dt: f32,
}

/// Per-player state broadcast in every [`ServerMessage::StateUpdate`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlayerState {
    pub id: PlayerId,
    pub name: String,
    pub pos: Vec2,
    /// Facing direction in radians.
    pub angle: f32,
    pub health: u8,
    pub kills: u32,
    pub deaths: u32,
    /// False while dead and waiting to respawn.
    pub alive: bool,
}

/// Discrete things that happened during a tick, for client feedback (sounds,
/// kill feed, muzzle flashes).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum GameEvent {
    PlayerJoined { id: PlayerId, name: String },
    PlayerLeft { id: PlayerId },
    /// `shooter` hit `victim`. Either may be the same player only for self-info.
    PlayerHit { shooter: PlayerId, victim: PlayerId },
    PlayerKilled { killer: PlayerId, victim: PlayerId },
    PlayerRespawned { id: PlayerId },
    /// `winner` reached the kill threshold for the current level.
    /// Always immediately followed by a `LevelChanged` for the next round.
    MatchWon { winner: PlayerId },
    /// The active level changed (progression).
    LevelChanged { level: u8, name: String },
    /// `id` fired, from `pos` facing `angle` — broadcast for *every* shot,
    /// hit or miss, so clients can place the gunshot in space.
    ///
    /// New variants must be appended here rather than inserted above: bincode
    /// encodes the variant index, so reordering silently changes the meaning of
    /// every event on the wire.
    PlayerShot { id: PlayerId, pos: Vec2, angle: f32 },
}

/// Encode any serializable message into a datagram payload.
pub fn encode<T: Serialize>(msg: &T) -> Vec<u8> {
    bincode::serialize(msg).expect("serialization should not fail for protocol types")
}

/// Decode a datagram payload. Returns `None` on malformed input rather than
/// panicking — a hostile or corrupt packet must never crash the server.
pub fn decode<T: for<'de> Deserialize<'de>>(bytes: &[u8]) -> Option<T> {
    bincode::deserialize(bytes).ok()
}
