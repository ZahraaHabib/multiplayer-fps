//! Shared types for the Maze Wars clone.
//!
//! This crate is the contract between the server (Person A), the client
//! (Person B) and the level content and game rules (Person C). It defines:
//!
//! * [`protocol`] — every UDP message that flows between client and server,
//!   plus the framing/serialization helpers.
//! * [`maze`] — the maze grid format and the built-in difficulty levels.
//! * [`math`] — a tiny 2D vector type used for positions and directions.
//! * [`mechanics`] — collision response and hit registration, as pure
//!   functions the server drives and the client re-uses for prediction.
//! * [`pathfind`] — grid BFS: routing for the AI, spread for spawn placement,
//!   connectivity for validation.
//! * [`mazegen`] — procedural maze generation parameterised by difficulty.
//! * [`level_file`] — reading and writing mazes as plain text.
//! * [`rng`] — a small deterministic RNG so generated content is reproducible.
//! * [`validation`] — the invariants a maze must satisfy to be playable.

pub mod level_file;
pub mod math;
pub mod maze;
// Named `mazegen` rather than `gen`: `gen` becomes a reserved keyword in the
// 2024 edition, and a module you cannot name is a migration you cannot make.
pub mod mazegen;
pub mod mechanics;
pub mod pathfind;
pub mod protocol;
pub mod rng;
pub mod validation;

pub use math::Vec2;
pub use maze::{Cell, Maze, LEVEL_COUNT};
pub use protocol::{ClientMessage, ServerMessage};
pub use rng::Rng;
pub use validation::validate_maze;

/// Maximum number of players the server will host at once.
/// The project requires a minimum of 10; we allow more headroom.
pub const MAX_PLAYERS: usize = 32;

/// Fixed simulation tick rate of the authoritative server (Hz).
pub const TICK_RATE: u32 = 60;

/// Full player health. A single hit deals [`SHOOT_DAMAGE`].
pub const MAX_HEALTH: u8 = 100;

/// Damage dealt by one successful hit.
///
/// The old circular body was a single-pixel sprite; the new capsule body uses
/// a larger hit area, so a single shot is no longer enough to kill instantly.
pub const SHOOT_DAMAGE: u8 = 25;

/// How far (in maze cells) a shot can travel before fizzling out.
pub const SHOOT_RANGE: f32 = 64.0;

/// Minimum seconds between two shots from the same player.
///
/// Without this the fire rate is capped only by how often a client chooses to
/// set the shoot flag, which on a 60 Hz tick means 60 kills per second from a
/// modified client. The server owns the cooldown so no client can opt out.
pub const SHOOT_COOLDOWN_SECS: f32 = 0.35;

/// Movement speed in cells per second.
pub const MOVE_SPEED: f32 = 3.0;

/// Rotation speed in radians per second.
pub const TURN_SPEED: f32 = 2.5;

/// Radius (in cells) used for player-vs-player hit detection and for the
/// player's body when resolving wall collisions. Must stay below 0.5 or a
/// player would not fit down a one-cell corridor.
pub const PLAYER_RADIUS: f32 = 0.30;

/// Seconds without any packet before the server drops a client.
pub const CLIENT_TIMEOUT_SECS: f32 = 10.0;

/// Seconds a killed player waits before respawning.
pub const RESPAWN_SECS: f32 = 3.0;

/// Seconds after respawning during which a player cannot be hit.
///
/// Spawn points are reused, so without a brief grace period a player who
/// respawns in view of the shooter who just killed them is killed again before
/// they can react.
pub const SPAWN_PROTECT_SECS: f32 = 1.5;

/// Kills needed to win the current level and advance to the next one.
pub const KILLS_TO_WIN: u32 = 5;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_player_fits_down_a_corridor() {
        // Corridors are one cell wide; a body wider than the cell would wedge
        // every maze shut.
        assert!(PLAYER_RADIUS < 0.5, "PLAYER_RADIUS must leave clearance");
    }

    #[test]
    fn full_health_dies_in_four_hits() {
        assert_eq!(MAX_HEALTH / SHOOT_DAMAGE, 4);
        assert_eq!(MAX_HEALTH % SHOOT_DAMAGE, 0);
    }

    #[test]
    fn spawn_protection_ends_before_it_could_shield_a_camper() {
        assert!(SPAWN_PROTECT_SECS < RESPAWN_SECS);
    }
}
