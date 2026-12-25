//! Input sampling, camera control, the local weapon model, and client-side
//! prediction of the local player.
//!
//! Everything here produces a [`PlayerInput`] — the server stays authoritative
//! over the resulting position. Prediction only decides what *we* draw while
//! the authoritative answer is in flight.

use macroquad::prelude::*;

use shared::math::Vec2;
use shared::maze::Maze;
use shared::protocol::PlayerInput;
use shared::{MOVE_SPEED, TURN_SPEED};

use crate::util::{normalize_angle, resolve_move, shortest_angle_diff, smooth_factor};

/// Rounds per magazine and the reserve a fresh spawn carries.
pub const MAG_SIZE: u32 = 12;
pub const RESERVE_MAX: u32 = 96;
const RELOAD_SECS: f32 = 1.4;
/// Minimum seconds between shots. The server has no fire rate of its own, so
/// this is what stops a 300 fps client from spraying 300 shots a second.
const FIRE_COOLDOWN: f32 = 0.22;
const MUZZLE_FLASH_SECS: f32 = 0.07;

/// Radians of turn per pixel of mouse movement.
const MOUSE_SENSITIVITY: f32 = 0.0032;
/// How fast un-spent mouse motion bleeds away, per second. Without this a
/// single violent flick would keep the view spinning after the mouse stopped.
const MOUSE_DECAY_RATE: f32 = 12.0;

/// Position error above which we give up smoothing and snap to the server.
/// Anything this far out is a teleport (respawn, level change), not drift.
const PREDICTION_SNAP_DISTANCE: f32 = 1.0;
/// How quickly predicted state is pulled back onto the authoritative state.
const RECONCILE_RATE: f32 = 8.0;

/// Local ammunition model.
///
/// **Integration note:** `PlayerState` carries no ammo, so this is entirely
/// client-side. It is honest rather than cosmetic — the client simply does not
/// set `shoot` when the magazine is empty, so what the HUD shows and what the
/// server is asked to do always agree. If Person A later adds ammo to the
/// protocol, delete this and read the authoritative values instead.
pub struct Weapon {
    pub mag: u32,
    pub reserve: u32,
    /// Seconds left in the current reload, 0 when not reloading.
    pub reloading: f32,
    cooldown: f32,
    /// Seconds left on the muzzle flash, for the renderer.
    pub flash: f32,
    was_alive: bool,
}

impl Weapon {
    pub fn new() -> Weapon {
        Weapon {
            mag: MAG_SIZE,
            reserve: RESERVE_MAX,
            reloading: 0.0,
            cooldown: 0.0,
            flash: 0.0,
            was_alive: true,
        }
    }

    pub fn update(&mut self, dt: f32, alive: bool) {
        self.cooldown = (self.cooldown - dt).max(0.0);
        self.flash = (self.flash - dt).max(0.0);

        if self.reloading > 0.0 {
            self.reloading = (self.reloading - dt).max(0.0);
            if self.reloading == 0.0 {
                let wanted = MAG_SIZE - self.mag;
                let moved = wanted.min(self.reserve);
                self.mag += moved;
                self.reserve -= moved;
            }
        }

        // Respawning hands out a fresh loadout.
        if alive && !self.was_alive {
            self.mag = MAG_SIZE;
            self.reserve = RESERVE_MAX;
            self.reloading = 0.0;
        }
        self.was_alive = alive;

        if self.mag == 0 && self.reserve > 0 && self.reloading == 0.0 {
            self.begin_reload();
        }
    }

    /// Consume a round if we are able to fire right now.
    pub fn try_fire(&mut self) -> bool {
        if self.mag == 0 || self.cooldown > 0.0 || self.reloading > 0.0 {
            return false;
        }
        self.mag -= 1;
        self.cooldown = FIRE_COOLDOWN;
        self.flash = MUZZLE_FLASH_SECS;
        true
    }

    pub fn begin_reload(&mut self) {
        if self.reloading == 0.0 && self.reserve > 0 && self.mag < MAG_SIZE {
            self.reloading = RELOAD_SECS;
        }
    }

    /// 0.0 → 1.0 across a reload, for the HUD progress bar.
    pub fn reload_progress(&self) -> f32 {
        if self.reloading == 0.0 {
            1.0
        } else {
            1.0 - self.reloading / RELOAD_SECS
        }
    }
}

/// Mouse look on top of a protocol that only carries *turn intent*.
///
/// `PlayerInput::turn` is clamped to [-1, 1] and scaled by `TURN_SPEED * dt`,
/// so one frame can only ever rotate by a fixed maximum. A fast flick asks for
/// far more rotation than that, and naively clamping would silently throw the
/// remainder away — the classic "mouse feels like it has a speed limit" bug.
///
/// Instead we bank the requested rotation and spend it over as many frames as
/// it takes, which turns the clamp into a rate limit rather than a loss.
pub struct MouseLook {
    last_x: f32,
    /// Radians of rotation requested but not yet spent.
    pending: f32,
    pub grabbed: bool,
}

impl MouseLook {
    pub fn new() -> MouseLook {
        MouseLook {
            last_x: mouse_position().0,
            pending: 0.0,
            grabbed: false,
        }
    }

    /// Capture the cursor so the player can keep turning past the window edge.
    pub fn set_grabbed(&mut self, grabbed: bool) {
        if self.grabbed == grabbed {
            return;
        }
        self.grabbed = grabbed;
        set_cursor_grab(grabbed);
        show_mouse(!grabbed);
        // Re-baseline so the jump caused by grabbing is not read as a flick.
        self.last_x = mouse_position().0;
        self.pending = 0.0;
    }

    /// Turn intent in [-1, 1] contributed by the mouse this frame.
    pub fn turn_intent(&mut self, dt: f32) -> f32 {
        let x = mouse_position().0;
        let dx = x - self.last_x;
        self.last_x = x;

        if self.grabbed {
            self.pending += dx * MOUSE_SENSITIVITY;
        }

        let max_turn = TURN_SPEED * dt.max(1e-4);
        let spend = self.pending.clamp(-max_turn, max_turn);
        self.pending -= spend;
        self.pending -= self.pending * smooth_factor(MOUSE_DECAY_RATE, dt);

        (spend / max_turn).clamp(-1.0, 1.0)
    }
}

/// Runs the same movement integration as the server against the inputs we just
/// sent, so the local view responds immediately instead of after a round trip.
///
/// **Integration note:** this is prediction *without* replay. True replay needs
/// the server to tell us which input sequence a snapshot reflects; the protocol
/// has no such field today (see `PlayerState`). Until it does, we correct by
/// easing the predicted pose onto the authoritative one, which hides jitter but
/// will drift slightly under sustained packet loss.
pub struct LocalPrediction {
    pub enabled: bool,
    predicted_pos: Vec2,
    predicted_angle: f32,
    initialized: bool,
}

impl LocalPrediction {
    pub fn new(enabled: bool) -> LocalPrediction {
        LocalPrediction {
            enabled,
            predicted_pos: Vec2::ZERO,
            predicted_angle: 0.0,
            initialized: false,
        }
    }

    pub fn toggle(&mut self) {
        self.enabled = !self.enabled;
        self.initialized = false;
    }

    /// Forget the predicted pose — call when the world changes underneath us.
    pub fn reset(&mut self) {
        self.initialized = false;
    }

    pub fn integrate(&mut self, input: PlayerInput, dt: f32, maze: &Maze, alive: bool) {
        if !self.enabled || !self.initialized {
            return;
        }
        // Rotation is allowed while dead (matching the server), movement isn't.
        self.predicted_angle =
            normalize_angle(self.predicted_angle + input.turn.clamp(-1.0, 1.0) * TURN_SPEED * dt);
        if !alive {
            return;
        }

        let dir = Vec2::from_angle(self.predicted_angle);
        let right = Vec2::from_angle(self.predicted_angle + std::f32::consts::FRAC_PI_2);
        let mut wish = dir * input.forward.clamp(-1.0, 1.0) + right * input.strafe.clamp(-1.0, 1.0);
        if wish.length_sq() > 1.0 {
            wish = wish.normalized();
        }
        let delta = wish * (MOVE_SPEED * dt);
        self.predicted_pos = resolve_move(maze, self.predicted_pos, delta);
    }

    pub fn reconcile(&mut self, auth_pos: Vec2, auth_angle: f32, dt: f32) {
        if !self.enabled || !self.initialized {
            self.predicted_pos = auth_pos;
            self.predicted_angle = auth_angle;
            self.initialized = true;
            return;
        }

        let k = smooth_factor(RECONCILE_RATE, dt);
        if (auth_pos - self.predicted_pos).length() > PREDICTION_SNAP_DISTANCE {
            self.predicted_pos = auth_pos;
        } else {
            self.predicted_pos = self.predicted_pos + (auth_pos - self.predicted_pos) * k;
        }

        let d_ang = shortest_angle_diff(auth_angle, self.predicted_angle);
        self.predicted_angle = normalize_angle(self.predicted_angle + d_ang * k);
    }

    /// The pose to render this frame.
    pub fn render_pose(&self, auth_pos: Vec2, auth_angle: f32) -> (Vec2, f32) {
        if self.enabled && self.initialized {
            (self.predicted_pos, self.predicted_angle)
        } else {
            (auth_pos, auth_angle)
        }
    }
}

/// Everything that persists between frames on the input side.
pub struct Controls {
    pub mouse: MouseLook,
    pub weapon: Weapon,
    pub predictor: LocalPrediction,
}

impl Controls {
    pub fn new() -> Controls {
        Controls {
            mouse: MouseLook::new(),
            weapon: Weapon::new(),
            predictor: LocalPrediction::new(true),
        }
    }
}

/// Sample the keyboard and mouse into one input frame.
///
/// While `paused` we still return a (neutral) input so the caller keeps
/// sending packets — going quiet for `CLIENT_TIMEOUT_SECS` would get us
/// dropped by the server mid-menu.
pub fn gather_input(controls: &mut Controls, dt: f32, alive: bool, paused: bool) -> PlayerInput {
    controls.weapon.update(dt, alive);

    if paused {
        // Keep the mouse baseline current so resuming does not jerk the view.
        controls.mouse.turn_intent(dt);
        return PlayerInput {
            dt,
            ..PlayerInput::default()
        };
    }

    let mut forward = 0.0;
    if is_key_down(KeyCode::W) || is_key_down(KeyCode::Up) {
        forward += 1.0;
    }
    if is_key_down(KeyCode::S) || is_key_down(KeyCode::Down) {
        forward -= 1.0;
    }

    let mut strafe = 0.0;
    if is_key_down(KeyCode::D) {
        strafe += 1.0;
    }
    if is_key_down(KeyCode::A) {
        strafe -= 1.0;
    }

    let mut turn = 0.0;
    if is_key_down(KeyCode::Right) || is_key_down(KeyCode::E) {
        turn += 1.0;
    }
    if is_key_down(KeyCode::Left) || is_key_down(KeyCode::Q) {
        turn -= 1.0;
    }
    turn = (turn + controls.mouse.turn_intent(dt)).clamp(-1.0, 1.0);

    if is_key_pressed(KeyCode::R) {
        controls.weapon.begin_reload();
    }

    let wants_fire = is_mouse_button_pressed(MouseButton::Left) || is_key_pressed(KeyCode::Space);
    let shoot = alive && wants_fire && controls.weapon.try_fire();

    PlayerInput {
        forward,
        strafe,
        turn,
        shoot,
        dt,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weapon_empties_then_auto_reloads() {
        let mut w = Weapon::new();
        for _ in 0..MAG_SIZE {
            assert!(w.try_fire(), "should fire a full magazine");
            w.cooldown = 0.0; // Ignore the fire rate for this test.
        }
        assert_eq!(w.mag, 0);
        assert!(!w.try_fire(), "empty magazine must not fire");

        w.update(0.0, true); // Kicks off the auto-reload.
        assert!(w.reloading > 0.0);
        w.update(RELOAD_SECS, true);
        assert_eq!(w.mag, MAG_SIZE);
        assert_eq!(w.reserve, RESERVE_MAX - MAG_SIZE);
    }

    #[test]
    fn fire_rate_is_capped_regardless_of_frame_rate() {
        let mut w = Weapon::new();
        assert!(w.try_fire());
        w.update(1.0 / 300.0, true);
        assert!(!w.try_fire(), "a 300 fps client must not fire every frame");
        w.update(FIRE_COOLDOWN, true);
        assert!(w.try_fire());
    }

    #[test]
    fn respawn_restores_the_loadout() {
        let mut w = Weapon::new();
        w.mag = 1;
        w.reserve = 0;
        w.update(0.016, false);
        w.update(0.016, true);
        assert_eq!(w.mag, MAG_SIZE);
        assert_eq!(w.reserve, RESERVE_MAX);
    }
}
