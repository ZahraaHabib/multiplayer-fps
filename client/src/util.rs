//! Small helpers shared by the client modules.
//!
//! Nothing here talks to the network or to macroquad — it is pure math and
//! clock handling so it can be reasoned about (and unit tested) on its own.

use std::f32::consts::TAU;
use std::time::{SystemTime, UNIX_EPOCH};

use shared::math::Vec2;
use shared::maze::Maze;
use shared::mechanics;

/// Wall-clock milliseconds since the Unix epoch, used for ping timestamps.
pub fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Fold an angle into `[0, 2π)` so it never grows without bound.
pub fn normalize_angle(angle: f32) -> f32 {
    angle.rem_euclid(TAU)
}

/// Signed shortest rotation from `source` to `target`, in `(-π, π]`.
pub fn shortest_angle_diff(target: f32, source: f32) -> f32 {
    let mut diff = (target - source).rem_euclid(TAU);
    if diff > std::f32::consts::PI {
        diff -= TAU;
    }
    diff
}

/// Frame-rate independent smoothing weight.
///
/// A naive `value += error * 0.2` converges five times faster at 300 fps than
/// at 60 fps, which makes reconciliation feel different on every machine.
/// `smooth_factor(rate, dt)` is the fraction of the remaining error to close
/// this frame so that the error decays as `e^(-rate * t)` regardless of frame
/// rate.
pub fn smooth_factor(rate: f32, dt: f32) -> f32 {
    1.0 - (-rate * dt).exp()
}

/// Move `pos` by `delta`, resolving wall collisions per-axis so the player
/// slides along walls instead of sticking.
///
/// Client prediction is only stable while both sides agree on collision
/// response, so this must match the server exactly. It used to do that by
/// keeping a hand-copied duplicate of `server::game::resolve_move` in sync —
/// which is a bug waiting to happen the first time one side is tuned. Both now
/// call the single implementation in [`shared::mechanics`], so they cannot
/// drift apart.
pub fn resolve_move(maze: &Maze, pos: Vec2, delta: Vec2) -> Vec2 {
    mechanics::resolve_move(maze, pos, delta)
}

/// Accept a bare IP ("192.168.1.10") as well as a full "IP:PORT", defaulting to
/// the server's advertised port. The spec's startup flow only asks for an IP
/// address, so this keeps that input working.
pub fn normalize_addr(input: &str) -> String {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    // Bracketed IPv6 ("[::1]:34254") or an explicit "host:port".
    let has_port = if trimmed.starts_with('[') {
        trimmed.rsplit_once("]:").is_some()
    } else {
        trimmed.matches(':').count() == 1
    };
    if has_port {
        trimmed.to_string()
    } else {
        format!("{trimmed}:{}", crate::DEFAULT_PORT)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortest_diff_takes_the_short_way_round() {
        let eps = 1e-4;
        // 350° -> 10° is +20°, not -340°.
        let d = shortest_angle_diff(10f32.to_radians(), 350f32.to_radians());
        assert!((d - 20f32.to_radians()).abs() < eps, "got {d}");

        let d = shortest_angle_diff(350f32.to_radians(), 10f32.to_radians());
        assert!((d + 20f32.to_radians()).abs() < eps, "got {d}");
    }

    #[test]
    fn smoothing_is_frame_rate_independent() {
        // Closing the same wall-clock second in 60 small steps or 240 tiny
        // steps must leave (nearly) the same residual error.
        fn residual(steps: u32) -> f32 {
            let dt = 1.0 / steps as f32;
            let mut err = 1.0f32;
            for _ in 0..steps {
                err -= err * smooth_factor(5.0, dt);
            }
            err
        }
        assert!((residual(60) - residual(240)).abs() < 0.01);
    }

    #[test]
    fn addresses_get_a_default_port() {
        assert_eq!(normalize_addr("127.0.0.1"), "127.0.0.1:34254");
        assert_eq!(normalize_addr(" 10.0.0.4:9000 "), "10.0.0.4:9000");
        assert_eq!(normalize_addr("[::1]:34254"), "[::1]:34254");
    }
}
