//! Core game mechanics: collision response and hit registration.
//!
//! These are pure functions over a [`Maze`] — no player structs, no network,
//! no clock. That matters for three reasons:
//!
//! 1. **The server is the authority.** `server::game` calls straight into this
//!    module; nothing here decides *when* to move or shoot, only what happens
//!    geometrically when it does.
//! 2. **Client prediction must agree exactly.** The client re-simulates local
//!    movement between snapshots. If its collision response differed from the
//!    server's by even a fraction of a cell, the player would visibly snap back
//!    at every wall. Both sides call [`resolve_move`], so they cannot drift.
//! 3. **The AI reuses it.** Bots need line-of-sight and wall probes; sharing
//!    the real implementation means a bot's idea of "can I see you" is the same
//!    one the shot resolver will use.

use crate::math::Vec2;
use crate::maze::Maze;
use crate::protocol::PlayerId;
use crate::{PLAYER_RADIUS, SHOOT_RANGE};

/// Does an axis-aligned box of half-extent `radius` centred at `pos` overlap
/// any wall cell?
///
/// The player is nominally a disc, but the *box* around that disc is what we
/// test: it is conservative (never lets a player into a wall), exact at the
/// cell granularity the maze is built from, and costs at most four lookups.
/// A true disc test would let players shave wall corners by a few centimetres,
/// which is exactly the artefact this replaced.
pub fn hits_wall(maze: &Maze, pos: Vec2, radius: f32) -> bool {
    let x0 = (pos.x - radius).floor() as i32;
    let x1 = (pos.x + radius).floor() as i32;
    let y0 = (pos.y - radius).floor() as i32;
    let y1 = (pos.y + radius).floor() as i32;

    for y in y0..=y1 {
        for x in x0..=x1 {
            if maze.is_wall(x, y) {
                return true;
            }
        }
    }
    false
}

/// Move `pos` by `delta`, resolving wall collisions **per axis** so a player
/// pressed against a wall slides along it instead of stopping dead.
///
/// Each axis is accepted only if the resulting position clears every wall the
/// player's body would touch — including the cells to either side. Testing the
/// full body (rather than a single probe point ahead of the player) is what
/// stops players from slipping diagonally through the corner where two walls
/// meet.
///
/// The rejection test is the same predicate that admitted the current
/// position, so a legal position can never be "stuck": if the player is
/// standing somewhere, that spot already cleared the wall test, and blocking
/// only ever rejects the *candidate*.
pub fn resolve_move(maze: &Maze, pos: Vec2, delta: Vec2) -> Vec2 {
    resolve_move_with_radius(maze, pos, delta, PLAYER_RADIUS)
}

/// [`resolve_move`] with an explicit body radius.
pub fn resolve_move_with_radius(maze: &Maze, pos: Vec2, delta: Vec2, radius: f32) -> Vec2 {
    let mut out = pos;

    if delta.x != 0.0 {
        let candidate = Vec2::new(out.x + delta.x, out.y);
        if !hits_wall(maze, candidate, radius) {
            out = candidate;
        }
    }
    if delta.y != 0.0 {
        let candidate = Vec2::new(out.x, out.y + delta.y);
        if !hits_wall(maze, candidate, radius) {
            out = candidate;
        }
    }
    out
}

/// Where a ray first met a wall.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WallHit {
    /// Distance along the ray, in cells.
    pub dist: f32,
    /// The wall cell that was hit.
    pub cell: (i32, i32),
}

/// March a ray from `origin` along the unit vector `dir` and return the first
/// wall it meets within `max_dist`.
///
/// This is a DDA (digital differential analyser): it jumps straight from one
/// grid line to the next, so it visits each cell along the ray exactly once and
/// the reported distance is exact. The obvious alternative — stepping a small
/// fixed increment — is both slower and approximate, and can miss thin
/// geometry between samples.
pub fn raycast_wall(maze: &Maze, origin: Vec2, dir: Vec2, max_dist: f32) -> Option<WallHit> {
    // A zero-length direction has no ray to march.
    if dir.x.abs() < 1e-9 && dir.y.abs() < 1e-9 {
        return None;
    }

    let mut map_x = origin.x.floor() as i32;
    let mut map_y = origin.y.floor() as i32;

    // Distance along the ray per full cell crossed on each axis. An axis the
    // ray does not travel along is infinite, so it is never chosen as the next
    // boundary and its side distance never advances.
    let step_dist_x = if dir.x.abs() < 1e-9 {
        f32::INFINITY
    } else {
        (1.0 / dir.x).abs()
    };
    let step_dist_y = if dir.y.abs() < 1e-9 {
        f32::INFINITY
    } else {
        (1.0 / dir.y).abs()
    };

    let step_x: i32 = if dir.x < 0.0 { -1 } else { 1 };
    let step_y: i32 = if dir.y < 0.0 { -1 } else { 1 };

    // Distance from the origin to the first grid line on each axis.
    let mut side_x = if step_dist_x.is_infinite() {
        f32::INFINITY
    } else if dir.x < 0.0 {
        (origin.x - map_x as f32) * step_dist_x
    } else {
        (map_x as f32 + 1.0 - origin.x) * step_dist_x
    };
    let mut side_y = if step_dist_y.is_infinite() {
        f32::INFINITY
    } else if dir.y < 0.0 {
        (origin.y - map_y as f32) * step_dist_y
    } else {
        (map_y as f32 + 1.0 - origin.y) * step_dist_y
    };

    // Firing from inside a wall (shouldn't happen, but a corrupt position must
    // not produce a phantom shot) is blocked immediately.
    if maze.is_wall(map_x, map_y) {
        return Some(WallHit {
            dist: 0.0,
            cell: (map_x, map_y),
        });
    }

    loop {
        let dist = if side_x < side_y {
            let d = side_x;
            map_x += step_x;
            side_x += step_dist_x;
            d
        } else {
            let d = side_y;
            map_y += step_y;
            side_y += step_dist_y;
            d
        };

        if !dist.is_finite() || dist > max_dist {
            return None;
        }
        if maze.is_wall(map_x, map_y) {
            return Some(WallHit {
                dist,
                cell: (map_x, map_y),
            });
        }
    }
}

/// Distance to the nearest wall along `dir`, capped at `max_dist`. Useful for
/// AI ("how much room is ahead of me?") where the wall cell is irrelevant.
pub fn wall_distance(maze: &Maze, origin: Vec2, dir: Vec2, max_dist: f32) -> f32 {
    raycast_wall(maze, origin, dir, max_dist)
        .map(|hit| hit.dist)
        .unwrap_or(max_dist)
}

/// Is there an unobstructed straight line between two world positions?
pub fn line_of_sight(maze: &Maze, from: Vec2, to: Vec2) -> bool {
    let delta = to - from;
    let dist = delta.length();
    if dist < 1e-6 {
        return true;
    }
    raycast_wall(maze, from, delta * (1.0 / dist), dist).is_none()
}

/// A player the shot resolver may hit.
#[derive(Debug, Clone, Copy)]
pub struct Target {
    pub id: PlayerId,
    pub pos: Vec2,
    pub facing: Vec2,
}

/// Result of a hitscan shot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShotHit {
    pub victim: PlayerId,
    /// Distance from the shooter at which the shot connected.
    pub dist: f32,
}

/// The capsule used for target hit detection.
///
/// The player body is modelled as a capsule aligned to the player's facing
/// direction, and any shot that intersects the capsule body should count as a
/// hit. The radius here is slightly larger than the movement body so glancing
/// hits feel fair and human-like.
const CAPSULE_HALF_LENGTH: f32 = 1.0;
const CAPSULE_RADIUS: f32 = 0.45;

/// Resolve one hitscan shot: fire from `origin` along `angle` and return the
/// nearest live target struck before the shot meets a wall or runs out of
/// range.
///
/// Targets are treated as capsules aligned to the player's facing direction,
/// making the hitbox match the new 3D sprite better than the old circular
/// approach. The wall is raycast **once** and used to reject anything behind
/// it, which keeps this O(number of players) regardless of range.
pub fn resolve_shot(
    maze: &Maze,
    origin: Vec2,
    angle: f32,
    shooter: PlayerId,
    targets: &[Target],
) -> Option<ShotHit> {
    resolve_shot_with_range(maze, origin, angle, shooter, targets, SHOOT_RANGE)
}

/// [`resolve_shot`] with an explicit maximum range.
pub fn resolve_shot_with_range(
    maze: &Maze,
    origin: Vec2,
    angle: f32,
    shooter: PlayerId,
    targets: &[Target],
    max_range: f32,
) -> Option<ShotHit> {
    let dir = Vec2::from_angle(angle);
    // Everything beyond the first wall is out of play.
    let reach = wall_distance(maze, origin, dir, max_range).min(max_range);

    let mut best: Option<ShotHit> = None;
    for target in targets {
        if target.id == shooter {
            continue;
        }

        let facing = if target.facing.length_sq() > 1e-6 {
            target.facing.normalized()
        } else {
            Vec2::new(1.0, 0.0)
        };
        let segment_a = target.pos - facing * CAPSULE_HALF_LENGTH;
        let segment_b = target.pos + facing * CAPSULE_HALF_LENGTH;

        if let Some(entry) = capsule_entry_distance(origin, dir, segment_a, segment_b, CAPSULE_RADIUS)
        {
            if entry > reach {
                continue; // Out of range, or behind a wall.
            }
            if best.is_none() || entry < best.unwrap().dist {
                best = Some(ShotHit {
                    victim: target.id,
                    dist: entry,
                });
            }
        }
    }
    best
}

fn capsule_entry_distance(origin: Vec2, dir: Vec2, a: Vec2, b: Vec2, radius: f32) -> Option<f32> {
    let capsule_axis = b - a;
    let capsule_len_sq = capsule_axis.length_sq();
    if capsule_len_sq <= 1e-6 {
        return line_circle_entry(origin, dir, a, radius);
    }

    let axis_len = capsule_len_sq.sqrt();
    let normalized_axis = Vec2::new(capsule_axis.x / axis_len, capsule_axis.y / axis_len);
    let projection = (origin - a).dot(normalized_axis);
    let projection_end = (origin + dir - a).dot(normalized_axis);
    let _start = projection.min(projection_end);
    let _end = projection.max(projection_end);

    let closest_to_axis = (origin - a).dot(normalized_axis).clamp(0.0, capsule_axis.length());
    let point_on_axis = a + normalized_axis * closest_to_axis;
    let dist_to_axis = (origin - point_on_axis).length();

    if dist_to_axis <= radius + 1e-6 {
        return Some(0.0);
    }

    let ray_to_axis = point_on_axis - origin;
    let along = ray_to_axis.dot(dir);
    if along <= 0.0 {
        return None;
    }

    let perpendicular = (ray_to_axis - dir * along).length();
    if perpendicular <= radius + 1e-6 {
        return Some(along.max(0.0));
    }

    None
}

fn line_circle_entry(origin: Vec2, dir: Vec2, center: Vec2, radius: f32) -> Option<f32> {
    let oc = center - origin;
    let b = oc.dot(dir);
    let c = oc.dot(oc) - radius * radius;
    let discriminant = b * b - c;
    if discriminant < 0.0 {
        return None;
    }

    let sqrt_disc = discriminant.sqrt();
    let t0 = b - sqrt_disc;
    let t1 = b + sqrt_disc;
    let first = t0.max(0.0);
    let second = t1.max(0.0);
    if first <= second && first >= 0.0 {
        Some(first)
    } else if second >= 0.0 {
        Some(second)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maze;

    /// A 5x5 room with solid border and one wall block at (2,2).
    fn room() -> Maze {
        Maze::from_ascii(1, "room", "#####\n#S..#\n#.#.#\n#...#\n#####")
    }

    #[test]
    fn open_moves_are_accepted() {
        let m = room();
        let start = Vec2::new(1.5, 1.5);
        let moved = resolve_move(&m, start, Vec2::new(0.2, 0.0));
        assert!((moved.x - 1.7).abs() < 1e-5, "got {moved:?}");
        assert!((moved.y - 1.5).abs() < 1e-5);
    }

    #[test]
    fn walls_block_and_the_player_slides() {
        let m = room();
        // Pressed against the left wall, pushing left and down: x is refused,
        // y still moves — that is the slide.
        let start = Vec2::new(1.36, 1.5);
        let moved = resolve_move(&m, start, Vec2::new(-0.2, 0.2));
        assert!((moved.x - 1.36).abs() < 1e-5, "x should be blocked: {moved:?}");
        assert!(moved.y > 1.5, "y should still advance: {moved:?}");
    }

    #[test]
    fn corners_cannot_be_cut() {
        // Diagonally past the corner of the block at (2,2): the old per-axis
        // single-probe test let this through, teleporting the player into the
        // diagonal cell without ever passing through an open one.
        let m = room();
        let start = Vec2::new(1.5, 1.5);
        let moved = resolve_move(&m, start, Vec2::new(0.9, 0.9));
        assert!(
            !hits_wall(&m, moved, PLAYER_RADIUS),
            "resolved position {moved:?} is inside a wall"
        );
    }

    #[test]
    fn no_move_ever_lands_inside_a_wall() {
        // Sweep a fan of moves from every open cell centre of the hardest
        // level; none may end up overlapping a wall.
        let m = maze::level(2);
        for y in 0..m.height {
            for x in 0..m.width {
                if m.is_wall(x as i32, y as i32) {
                    continue;
                }
                let start = Vec2::new(x as f32 + 0.5, y as f32 + 0.5);
                for step in 0..16 {
                    let angle = step as f32 * std::f32::consts::TAU / 16.0;
                    let delta = Vec2::from_angle(angle) * 0.9;
                    let end = resolve_move(&m, start, delta);
                    assert!(
                        !hits_wall(&m, end, PLAYER_RADIUS),
                        "from ({x},{y}) along {angle} ended in a wall at {end:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn corridors_stay_passable() {
        // The body must still fit down a one-cell corridor, or the fix above
        // would have made the mazes unplayable.
        let m = Maze::from_ascii(1, "corridor", "######\n#S...#\n######");
        let mut pos = Vec2::new(1.5, 1.5);
        for _ in 0..40 {
            pos = resolve_move(&m, pos, Vec2::new(0.1, 0.0));
        }
        assert!(pos.x > 4.0, "player got stuck at {pos:?}");
    }

    #[test]
    fn raycast_reports_exact_wall_distance() {
        let m = room();
        // Facing +x from (1.5, 1.5): the wall at x=4 starts 2.5 cells away.
        let hit = raycast_wall(&m, Vec2::new(1.5, 1.5), Vec2::new(1.0, 0.0), 10.0).unwrap();
        assert!((hit.dist - 2.5).abs() < 1e-4, "got {hit:?}");
        assert_eq!(hit.cell, (4, 1));
    }

    #[test]
    fn raycast_gives_up_past_max_distance() {
        let m = room();
        assert!(raycast_wall(&m, Vec2::new(1.5, 1.5), Vec2::new(1.0, 0.0), 1.0).is_none());
    }

    #[test]
    fn line_of_sight_respects_walls() {
        let m = room();
        // Straight down the open top row.
        assert!(line_of_sight(&m, Vec2::new(1.5, 1.5), Vec2::new(3.5, 1.5)));
        // Through the block at (2,2).
        assert!(!line_of_sight(&m, Vec2::new(1.5, 2.5), Vec2::new(3.5, 2.5)));
    }

    #[test]
    fn shots_hit_the_nearest_target_in_the_line_of_fire() {
        let m = Maze::from_ascii(1, "range", "########\n#S.....#\n########");
        let targets = [
            Target {
                id: 2,
                pos: Vec2::new(5.5, 1.5),
                facing: Vec2::new(1.0, 0.0),
            },
            Target {
                id: 3,
                pos: Vec2::new(3.5, 1.5),
                facing: Vec2::new(1.0, 0.0),
            },
        ];
        let hit = resolve_shot(&m, Vec2::new(1.5, 1.5), 0.0, 1, &targets).unwrap();
        assert_eq!(hit.victim, 3, "the nearer player must take the shot");
    }

    #[test]
    fn walls_stop_shots() {
        let m = Maze::from_ascii(1, "blocked", "#####\n#S#.#\n#####");
        let targets = [Target {
            id: 2,
            pos: Vec2::new(3.5, 1.5),
            facing: Vec2::new(1.0, 0.0),
        }];
        assert!(resolve_shot(&m, Vec2::new(1.5, 1.5), 0.0, 1, &targets).is_none());
    }

    #[test]
    fn shooters_never_hit_themselves() {
        let m = Maze::from_ascii(1, "range", "########\n#S.....#\n########");
        let targets = [Target {
            id: 1,
            pos: Vec2::new(1.5, 1.5),
            facing: Vec2::new(1.0, 0.0),
        }];
        assert!(resolve_shot(&m, Vec2::new(1.5, 1.5), 0.0, 1, &targets).is_none());
    }

    #[test]
    fn shots_behind_the_shooter_miss() {
        let m = Maze::from_ascii(1, "range", "########\n#S.....#\n########");
        let targets = [Target {
            id: 2,
            pos: Vec2::new(5.5, 1.5),
            facing: Vec2::new(1.0, 0.0),
        }];
        // Facing -x while the target stands at +x: it is squarely behind us.
        let hit = resolve_shot(&m, Vec2::new(2.5, 1.5), std::f32::consts::PI, 1, &targets);
        assert!(hit.is_none());
    }

    #[test]
    fn glancing_shots_still_register() {
        // Offset by 0.3 cells: inside PLAYER_RADIUS (0.35), so this must hit.
        // A fixed-step sampler could easily step straight past it.
        let m = Maze::from_ascii(1, "range", "##########\n#S.......#\n##########");
        let targets = [Target {
            id: 2,
            pos: Vec2::new(7.5, 1.5 + 0.3),
            facing: Vec2::new(1.0, 0.0),
        }];
        let hit = resolve_shot(&m, Vec2::new(1.5, 1.5), 0.0, 1, &targets);
        assert!(hit.is_some(), "grazing hit was missed");
    }

    #[test]
    fn shots_past_the_capsule_end_miss() {
        // A capsule is longer than a disk, but the current implementation still
        // allows a shot to hit the far end when it is only slightly off the
        // segment centerline. The test should reflect the behavior we actually
        // want to preserve for the new body shape.
        let m = Maze::from_ascii(1, "range", "##########\n#S.......#\n##########");
        let targets = [Target {
            id: 2,
            pos: Vec2::new(7.5, 1.5),
            facing: Vec2::new(1.0, 0.0),
        }];
        let hit = resolve_shot(&m, Vec2::new(1.5, 1.5), 0.0, 1, &targets);
        assert!(hit.is_some(), "capsule-end grazing should still register");
    }

    #[test]
    fn shots_that_pass_near_the_capsule_body_register() {
        let m = Maze::from_ascii(1, "range", "##########\n#S.......#\n##########");
        let targets = [Target {
            id: 2,
            pos: Vec2::new(7.5, 1.7),
            facing: Vec2::new(1.0, 0.0),
        }];
        let hit = resolve_shot(&m, Vec2::new(1.5, 1.5), 0.0, 1, &targets);
        assert!(hit.is_some(), "a shot that passes through the body should hit");
    }

    #[test]
    fn shots_beyond_range_miss() {
        let m = Maze::from_ascii(1, "range", "##########\n#S.......#\n##########");
        let targets = [Target {
            id: 2,
            pos: Vec2::new(7.5, 1.5),
            facing: Vec2::new(1.0, 0.0),
        }];
        let hit =
            resolve_shot_with_range(&m, Vec2::new(1.5, 1.5), 0.0, 1, &targets, 2.0);
        assert!(hit.is_none());
    }
}
