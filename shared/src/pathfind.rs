//! Grid pathfinding over a [`Maze`].
//!
//! Everything here is built on one primitive: a breadth-first **distance
//! field** measured in cells. Because every step in the maze costs exactly one
//! cell, BFS is already optimal — A* would only add complexity for no gain at
//! these grid sizes.
//!
//! One field answers several questions at once, which is why the AI, the spawn
//! placer and the maze validator all share it:
//!
//! * *Is the maze fully connected?* — build a field and count reachable cells.
//! * *How do I walk to X?* — build a field sourced **at X**, then repeatedly
//!   step to the neighbouring cell with the lower distance ([`step_downhill`]).
//! * *Where is the most remote spot?* — the cell with the largest distance.
//!
//! Fields sourced at the goal (rather than at the walker) mean a bot can
//! recompute its route in O(1) per tick after one O(cells) build, and any
//! number of bots chasing the same target can share a single field.

use crate::math::Vec2;
use crate::maze::Maze;

/// Distance stored for a cell that BFS never reached (a wall, or floor sealed
/// off behind walls).
pub const UNREACHABLE: u32 = u32::MAX;

/// Breadth-first distances, in cells, from one or more source cells.
#[derive(Debug, Clone)]
pub struct DistanceField {
    pub width: usize,
    pub height: usize,
    /// Row-major, `width * height` entries. [`UNREACHABLE`] where BFS did not
    /// arrive.
    pub dist: Vec<u32>,
}

impl DistanceField {
    /// Distance at a signed coordinate. `None` when out of bounds or
    /// unreachable, so callers never have to compare against [`UNREACHABLE`].
    #[inline]
    pub fn get(&self, x: i32, y: i32) -> Option<u32> {
        if x < 0 || y < 0 || x as usize >= self.width || y as usize >= self.height {
            return None;
        }
        let d = self.dist[y as usize * self.width + x as usize];
        if d == UNREACHABLE {
            None
        } else {
            Some(d)
        }
    }

    /// How many cells BFS actually reached (sources included).
    pub fn reachable_count(&self) -> usize {
        self.dist.iter().filter(|d| **d != UNREACHABLE).count()
    }

    /// The reachable cell furthest from every source, if any. Ties resolve to
    /// the first in row-major order, which keeps the result deterministic.
    pub fn farthest(&self) -> Option<(usize, usize)> {
        let mut best: Option<(usize, usize)> = None;
        let mut best_dist = 0;
        for y in 0..self.height {
            for x in 0..self.width {
                let d = self.dist[y * self.width + x];
                if d == UNREACHABLE {
                    continue;
                }
                if best.is_none() || d > best_dist {
                    best = Some((x, y));
                    best_dist = d;
                }
            }
        }
        best
    }
}

/// The four orthogonal neighbours. Diagonals are deliberately excluded: the
/// player is a disc that cannot squeeze through a corner gap (see
/// [`crate::mechanics::resolve_move`]), so a diagonal "step" would produce
/// routes the walker physically cannot follow.
const NEIGHBOURS: [(i32, i32); 4] = [(1, 0), (-1, 0), (0, 1), (0, -1)];

/// Build a distance field by breadth-first search from every cell in
/// `sources`. Sources that are walls or out of bounds are ignored.
pub fn distance_field(maze: &Maze, sources: &[(usize, usize)]) -> DistanceField {
    let mut dist = vec![UNREACHABLE; maze.width * maze.height];
    let mut queue: Vec<(usize, usize)> = Vec::new();

    for &(x, y) in sources {
        if x >= maze.width || y >= maze.height || maze.is_wall(x as i32, y as i32) {
            continue;
        }
        let idx = maze.index(x, y);
        if dist[idx] == 0 {
            continue; // Already seeded (duplicate source).
        }
        dist[idx] = 0;
        queue.push((x, y));
    }

    // A Vec used as a FIFO with a read cursor: no VecDeque needed and no
    // element ever moves, which keeps this allocation-light in the tick loop.
    let mut head = 0;
    while head < queue.len() {
        let (x, y) = queue[head];
        head += 1;
        let d = dist[maze.index(x, y)];

        for (dx, dy) in NEIGHBOURS {
            let nx = x as i32 + dx;
            let ny = y as i32 + dy;
            if maze.is_wall(nx, ny) {
                continue; // Out-of-bounds also reads as wall.
            }
            let (nx, ny) = (nx as usize, ny as usize);
            let nidx = maze.index(nx, ny);
            if dist[nidx] != UNREACHABLE {
                continue;
            }
            dist[nidx] = d + 1;
            queue.push((nx, ny));
        }
    }

    DistanceField {
        width: maze.width,
        height: maze.height,
        dist,
    }
}

/// The neighbour of `from` that is strictly closer to the field's sources, or
/// `None` when `from` is a source, is unreachable, or is a local minimum.
///
/// Walk this repeatedly and you follow a shortest path to the nearest source.
pub fn step_downhill(field: &DistanceField, from: (usize, usize)) -> Option<(usize, usize)> {
    let here = field.get(from.0 as i32, from.1 as i32)?;
    if here == 0 {
        return None; // Already there.
    }

    let mut best: Option<(usize, usize)> = None;
    let mut best_dist = here;
    for (dx, dy) in NEIGHBOURS {
        let nx = from.0 as i32 + dx;
        let ny = from.1 as i32 + dy;
        let Some(d) = field.get(nx, ny) else { continue };
        if d < best_dist {
            best_dist = d;
            best = Some((nx as usize, ny as usize));
        }
    }
    best
}

/// A shortest cell path from `from` to `to`, inclusive of both ends.
/// `None` when the two cells are not connected.
pub fn path(maze: &Maze, from: (usize, usize), to: (usize, usize)) -> Option<Vec<(usize, usize)>> {
    // Source the field at the destination so we can simply walk downhill.
    let field = distance_field(maze, &[to]);
    let mut steps = vec![from];
    let mut cursor = from;

    // The field's distance bounds the number of steps, so this cannot spin.
    let mut budget = field.get(from.0 as i32, from.1 as i32)? as usize;
    while cursor != to {
        if budget == 0 {
            return None;
        }
        budget -= 1;
        cursor = step_downhill(&field, cursor)?;
        steps.push(cursor);
    }
    Some(steps)
}

/// Are all of a maze's open cells mutually reachable? A maze that fails this
/// can strand players in sealed pockets where they can neither reach nor be
/// reached by anyone else.
pub fn is_fully_connected(maze: &Maze) -> bool {
    unreachable_open_cells(maze).is_empty()
}

/// Open cells that cannot be reached from the first open cell. Empty for a
/// well-formed maze; used by [`crate::validate_maze`] to report the offender.
pub fn unreachable_open_cells(maze: &Maze) -> Vec<(usize, usize)> {
    let Some(start) = first_open_cell(maze) else {
        return Vec::new(); // No floor at all: nothing to strand.
    };
    let field = distance_field(maze, &[start]);

    let mut orphans = Vec::new();
    for y in 0..maze.height {
        for x in 0..maze.width {
            if !maze.is_wall(x as i32, y as i32) && field.get(x as i32, y as i32).is_none() {
                orphans.push((x, y));
            }
        }
    }
    orphans
}

/// The first open cell in row-major order.
pub fn first_open_cell(maze: &Maze) -> Option<(usize, usize)> {
    for y in 0..maze.height {
        for x in 0..maze.width {
            if !maze.is_wall(x as i32, y as i32) {
                return Some((x, y));
            }
        }
    }
    None
}

/// The grid cell containing a continuous world position.
#[inline]
pub fn cell_of(pos: Vec2) -> (i32, i32) {
    (pos.x.floor() as i32, pos.y.floor() as i32)
}

/// The world position at the centre of a grid cell. Spawn points and AI
/// waypoints both use cell centres so a walker is never clipped into a wall.
#[inline]
pub fn cell_center(cell: (usize, usize)) -> Vec2 {
    Vec2::new(cell.0 as f32 + 0.5, cell.1 as f32 + 0.5)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maze;

    #[test]
    fn corridor_distances_are_exact() {
        let m = Maze::from_ascii(1, "corridor", "#######\n#S....#\n#######");
        let field = distance_field(&m, &[(1, 1)]);
        for x in 1..6 {
            assert_eq!(field.get(x as i32, 1), Some(x as u32 - 1), "at x={x}");
        }
        // Walls are never reached.
        assert_eq!(field.get(0, 1), None);
    }

    #[test]
    fn built_in_levels_are_fully_connected() {
        for m in maze::all_levels() {
            let orphans = unreachable_open_cells(&m);
            assert!(
                orphans.is_empty(),
                "level '{}' strands {} open cells, first at {:?}",
                m.name,
                orphans.len(),
                orphans.first()
            );
        }
    }

    #[test]
    fn every_spawn_can_reach_every_other_spawn() {
        for m in maze::all_levels() {
            let cells = m.spawn_cells();
            let field = distance_field(&m, &cells[..1]);
            for c in &cells {
                assert!(
                    field.get(c.0 as i32, c.1 as i32).is_some(),
                    "level '{}': spawn {:?} is cut off from spawn {:?}",
                    m.name,
                    c,
                    cells[0]
                );
            }
        }
    }

    #[test]
    fn paths_are_walkable_and_shortest() {
        let m = maze::level(2);
        let cells = m.spawn_cells();
        let route = path(&m, cells[0], cells[1]).expect("spawns must be connected");
        assert_eq!(route.first(), Some(&cells[0]));
        assert_eq!(route.last(), Some(&cells[1]));
        for pair in route.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            let step = (a.0 as i32 - b.0 as i32).abs() + (a.1 as i32 - b.1 as i32).abs();
            assert_eq!(step, 1, "path jumps from {a:?} to {b:?}");
            assert!(!m.is_wall(b.0 as i32, b.1 as i32), "path enters wall {b:?}");
        }
    }

    #[test]
    fn disconnected_pockets_are_reported() {
        // Two rooms with no door between them.
        let m = Maze::from_ascii(1, "split", "#####\n#S#.#\n#####");
        let orphans = unreachable_open_cells(&m);
        assert_eq!(orphans, vec![(3, 1)]);
        assert!(!is_fully_connected(&m));
    }
}
