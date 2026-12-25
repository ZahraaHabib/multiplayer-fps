//! Maze grid format and the three built-in difficulty levels.
//!
//! A maze is a rectangular grid of [`Cell`]s stored row-major. The ASCII art
//! below is the authoring format Person C can edit or extend:
//!
//! * `#` — wall
//! * `.` — empty floor
//! * `S` — spawn point (also counts as empty floor)
//!
//! Every row of a level string **must** have the same width, and the outer
//! border should be solid wall so players can never leave the world.
//!
//! Beyond that the grid must be **fully connected**: every open cell reachable
//! from every other. A sealed-off pocket is the one maze defect that looks fine
//! on screen and still ruins a match — players spawned inside it can neither
//! reach nor be reached by anyone, so nobody can ever hit the kill threshold.
//! [`crate::validate_maze`] enforces this, and the server refuses to run a
//! level that fails.

use serde::{Deserialize, Serialize};

use crate::math::Vec2;

/// Character used for a wall cell in the ASCII/text format.
pub const WALL_CHAR: char = '#';
/// Character used for an empty floor cell.
pub const FLOOR_CHAR: char = '.';
/// Character used for a floor cell that is also a spawn point.
pub const SPAWN_CHAR: char = 'S';

/// How many built-in levels there are. Prefer this over calling
/// [`all_levels`] just to read a length — that parses every level to throw the
/// mazes away again, and it runs on the server's hot path at every round end.
pub const LEVEL_COUNT: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Cell {
    Empty,
    Wall,
}

impl Cell {
    pub fn is_wall(self) -> bool {
        matches!(self, Cell::Wall)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Maze {
    pub width: usize,
    pub height: usize,
    /// Row-major grid, length == width * height.
    pub cells: Vec<Cell>,
    /// Suggested spawn points (cell centers) in world coordinates.
    pub spawns: Vec<Vec2>,
    /// Human-facing difficulty label (0-based level index + 1).
    pub level: u8,
    pub name: String,
}

impl Maze {
    /// Parse a maze from ASCII art. Panics on malformed input because the
    /// built-in levels are compile-time constants we fully control.
    ///
    /// Use [`Maze::try_from_ascii`] for anything loaded at runtime.
    pub fn from_ascii(level: u8, name: &str, art: &str) -> Maze {
        match Maze::try_from_ascii(level, name, art) {
            Ok(maze) => maze,
            Err(e) => panic!("maze '{name}': {e}"),
        }
    }

    /// Parse a maze from ASCII art, reporting problems instead of panicking.
    ///
    /// Blank lines are ignored so level constants can start and end with a
    /// newline for readability.
    pub fn try_from_ascii(level: u8, name: &str, art: &str) -> Result<Maze, String> {
        let rows: Vec<&str> = art.lines().filter(|l| !l.trim().is_empty()).collect();
        let height = rows.len();
        if height == 0 {
            return Err("maze is empty".to_string());
        }
        let width = rows[0].chars().count();
        if width == 0 {
            return Err("maze rows are empty".to_string());
        }

        let mut cells = Vec::with_capacity(width * height);
        let mut spawns = Vec::new();

        for (y, row) in rows.iter().enumerate() {
            let row_width = row.chars().count();
            if row_width != width {
                return Err(format!(
                    "row {y} has width {row_width} but expected {width}"
                ));
            }
            for (x, ch) in row.chars().enumerate() {
                let cell = match ch {
                    WALL_CHAR => Cell::Wall,
                    FLOOR_CHAR => Cell::Empty,
                    SPAWN_CHAR => {
                        // Spawn at the center of the cell.
                        spawns.push(Vec2::new(x as f32 + 0.5, y as f32 + 0.5));
                        Cell::Empty
                    }
                    other => {
                        return Err(format!(
                            "invalid char '{other}' at ({x},{y}) — expected one of \
                             '{WALL_CHAR}', '{FLOOR_CHAR}', '{SPAWN_CHAR}'"
                        ))
                    }
                };
                cells.push(cell);
            }
        }

        if spawns.is_empty() {
            return Err(format!(
                "no spawn points (mark some with '{SPAWN_CHAR}')"
            ));
        }

        Ok(Maze {
            width,
            height,
            cells,
            spawns,
            level,
            name: name.to_string(),
        })
    }

    /// Render back to the ASCII art format, newline-terminated per row. The
    /// inverse of [`Maze::try_from_ascii`].
    pub fn to_ascii(&self) -> String {
        let spawn_cells = self.spawn_cells();
        let mut out = String::with_capacity((self.width + 1) * self.height);
        for y in 0..self.height {
            for x in 0..self.width {
                let ch = if self.cells[self.index(x, y)].is_wall() {
                    WALL_CHAR
                } else if spawn_cells.contains(&(x, y)) {
                    SPAWN_CHAR
                } else {
                    FLOOR_CHAR
                };
                out.push(ch);
            }
            out.push('\n');
        }
        out
    }

    #[inline]
    pub fn index(&self, x: usize, y: usize) -> usize {
        y * self.width + x
    }

    /// Is the cell at integer grid coordinates a wall? Out-of-bounds counts as
    /// wall so the world is effectively sealed.
    #[inline]
    pub fn is_wall(&self, x: i32, y: i32) -> bool {
        if x < 0 || y < 0 || x as usize >= self.width || y as usize >= self.height {
            return true;
        }
        self.cells[self.index(x as usize, y as usize)].is_wall()
    }

    /// Is a continuous world position inside a wall cell?
    #[inline]
    pub fn is_wall_at(&self, pos: Vec2) -> bool {
        self.is_wall(pos.x.floor() as i32, pos.y.floor() as i32)
    }

    /// The grid cells the spawn points sit in, in the same order as
    /// [`Maze::spawns`]. Pathfinding and the editor work in cells, the
    /// simulation works in world coordinates; this is the bridge.
    pub fn spawn_cells(&self) -> Vec<(usize, usize)> {
        self.spawns
            .iter()
            .map(|s| (s.x.floor().max(0.0) as usize, s.y.floor().max(0.0) as usize))
            .collect()
    }

    /// Every open (non-wall) cell, row-major.
    pub fn open_cells(&self) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        for y in 0..self.height {
            for x in 0..self.width {
                if !self.cells[self.index(x, y)].is_wall() {
                    out.push((x, y));
                }
            }
        }
        out
    }
}

/// Returns the three built-in levels in increasing difficulty order.
pub fn all_levels() -> Vec<Maze> {
    (0..LEVEL_COUNT).map(level).collect()
}

/// Load a single level by 0-based index. Indices past the last level clamp to
/// the hardest one so the server can keep "progressing" safely.
pub fn level(index: usize) -> Maze {
    match index {
        0 => Maze::from_ascii(1, "Rookie Ring", LEVEL_1),
        1 => Maze::from_ascii(2, "Twisted Halls", LEVEL_2),
        _ => Maze::from_ascii(3, "Labyrinth", LEVEL_3),
    }
}

/// Level 1 — open arena, few dead ends. Easy to navigate and find opponents.
const LEVEL_1: &str = "
################
#S....#....S...#
#.###.#.###.##.#
#.#...#...#....#
#.#.#####.#.##.#
#...#...#...#..#
###.#.#.#.###.##
#...#.#.#...#..#
#.###.#.###.#.##
#...#...#...#..#
#.#.###.###.#.##
#.#...#.....#..#
#.###.#####.##.#
#S..#.......#.S#
#.############.#
################
";

/// Level 2 — tighter corridors, more branching, more dead ends.
const LEVEL_2: &str = "
####################
#S...#.....#......S#
#.##.#.###.#.####.##
#.#..#...#.#....#..#
#.#.####.#.####.##.#
#.#....#.#....#....#
#.####.#.####.####.#
#....#.#....#....#.#
####.#.####.####.#.#
#S...#.........#..S#
#.######.#.####.##.#
#......#.#.#....#..#
######.#.#.#.##.##.#
#....#.#.#.#..#....#
#.##.#.#.#.####.##.#
#.#..#.#.#....#.#..#
#.#.####.####...#.##
#.#..........#.#...#
#S############.###S#
####################
";

/// Level 3 — dense labyrinth, many dead ends, long winding paths.
///
/// The short one-cell stubs off the main corridors are deliberate: they are
/// what make this level *feel* like a maze rather than a large arena. Level 2
/// is only slightly smaller, but a wrong turn here costs a walk back.
const LEVEL_3: &str = "
########################
#S...#.....#.....#....S#
#.##.#.#.#.#.###.#.###.#
#.#..#.#.#.#.#.#.#...#.#
#.#.##.#.#.#.#.#.###.#.#
#.#....#.#...#.#...#.#.#
#.####.#.####..###.#.#.#
#....#.#.....#...#.#.#.#
####.#.#####.###.#.#.#.#
#S...#.....#...#.#...#S#
#.###.###.#.##.#.####..#
#.#.....#.#..#.#.....#.#
#.#.###.#.##.#.#####.#.#
#.#.#.#.#..#.#.....#.#.#
#.#.#.#.##.#.#####.#.#.#
#...#.#..#.#.....#.#...#
###.#.##.#.#####.#.###.#
#...#..#.#.....#.#...#.#
#.##.#.#.#####.#..##.#.#
#.#....#.....#.#.#...#.#
#.#.###.####.#.#.#.##..#
#S#..........#...#...#S#
#.####################.#
########################
";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pathfind;

    #[test]
    fn all_levels_parse_and_have_spawns() {
        let levels = all_levels();
        assert_eq!(levels.len(), LEVEL_COUNT);
        for (i, m) in levels.iter().enumerate() {
            assert!(m.width > 0 && m.height > 0, "level {i} has zero size");
            assert_eq!(m.cells.len(), m.width * m.height);
            assert!(!m.spawns.is_empty(), "level {i} has no spawns");
            assert_eq!(m.level as usize, i + 1);
        }
    }

    #[test]
    fn spawns_are_on_empty_floor() {
        for m in all_levels() {
            for s in &m.spawns {
                assert!(
                    !m.is_wall_at(*s),
                    "level '{}' spawn {:?} is inside a wall",
                    m.name,
                    s
                );
            }
        }
    }

    #[test]
    fn border_is_sealed() {
        // Out-of-bounds must read as wall so players can't escape.
        let m = level(0);
        assert!(m.is_wall(-1, 5));
        assert!(m.is_wall(m.width as i32, 5));
        assert!(m.is_wall(5, -1));
        assert!(m.is_wall(5, m.height as i32));
    }

    #[test]
    fn every_level_is_one_connected_space() {
        // Regression guard. Levels 2 and 3 originally shipped with walled-off
        // regions: level 2 split its six spawns across two components, so half
        // the players could never reach the other half.
        for m in all_levels() {
            let orphans = pathfind::unreachable_open_cells(&m);
            assert!(
                orphans.is_empty(),
                "level '{}' has {} unreachable open cells, first at {:?}",
                m.name,
                orphans.len(),
                orphans.first()
            );
        }
    }

    /// Open cells with at most one open orthogonal neighbour.
    fn dead_ends(maze: &Maze) -> usize {
        maze.open_cells()
            .into_iter()
            .filter(|&(x, y)| {
                [(1, 0), (-1, 0), (0, 1), (0, -1)]
                    .iter()
                    .filter(|(dx, dy)| !maze.is_wall(x as i32 + dx, y as i32 + dy))
                    .count()
                    <= 1
            })
            .count()
    }

    /// The longest walk between any two spawn points, in cells.
    ///
    /// Measured spawn-to-spawn rather than as the whole grid's eccentricity:
    /// what matters for play is how far apart the level can put two *players*,
    /// and eccentricity is skewed by whichever remote corner happens to sit
    /// furthest from the arbitrary cell you measure from.
    fn longest_spawn_walk(maze: &Maze) -> u32 {
        let cells = maze.spawn_cells();
        let mut longest = 0;
        for (i, from) in cells.iter().enumerate() {
            let field = pathfind::distance_field(maze, &[*from]);
            for to in cells.iter().skip(i + 1) {
                if let Some(d) = field.get(to.0 as i32, to.1 as i32) {
                    longest = longest.max(d);
                }
            }
        }
        longest
    }

    #[test]
    fn levels_get_harder() {
        // The progression the README advertises, asserted rather than assumed.
        // Three independent measures, because any one of them alone is easy to
        // satisfy by accident: a level can be big and trivial, or small and
        // gnarly. Size, dead ends and walking distance together are what make
        // level 3 genuinely harder than level 1.
        let levels = all_levels();
        for pair in levels.windows(2) {
            let (easier, harder) = (&pair[0], &pair[1]);

            assert!(
                harder.width * harder.height > easier.width * easier.height,
                "'{}' should be larger than '{}'",
                harder.name,
                easier.name
            );
            assert!(
                dead_ends(harder) > dead_ends(easier),
                "'{}' has {} dead ends, '{}' has {} — difficulty should rise",
                harder.name,
                dead_ends(harder),
                easier.name,
                dead_ends(easier)
            );
            assert!(
                longest_spawn_walk(harder) > longest_spawn_walk(easier),
                "'{}' should make you walk further than '{}' ({} vs {} cells)",
                harder.name,
                easier.name,
                longest_spawn_walk(harder),
                longest_spawn_walk(easier)
            );
        }
    }

    #[test]
    fn levels_have_enough_spawns_to_be_worth_playing() {
        for m in all_levels() {
            assert!(
                m.spawns.len() >= 4,
                "level '{}' only has {} spawns",
                m.name,
                m.spawns.len()
            );
        }
    }

    #[test]
    fn ascii_round_trips() {
        for original in all_levels() {
            let art = original.to_ascii();
            let parsed = Maze::try_from_ascii(original.level, &original.name, &art).unwrap();
            assert_eq!(parsed.cells, original.cells, "'{}'", original.name);
            assert_eq!(parsed.spawns, original.spawns, "'{}'", original.name);
        }
    }

    #[test]
    fn try_from_ascii_reports_instead_of_panicking() {
        assert!(Maze::try_from_ascii(1, "ragged", "###\n#S\n###").is_err());
        assert!(Maze::try_from_ascii(1, "bad glyph", "###\n#Z#\n###").is_err());
        assert!(Maze::try_from_ascii(1, "no spawn", "###\n#.#\n###").is_err());
        assert!(Maze::try_from_ascii(1, "empty", "   \n\n").is_err());
        assert!(Maze::try_from_ascii(1, "fine", "###\n#S#\n###").is_ok());
    }

    #[test]
    fn level_index_clamps_to_the_hardest() {
        assert_eq!(level(LEVEL_COUNT).name, level(LEVEL_COUNT - 1).name);
        assert_eq!(level(999).name, level(LEVEL_COUNT - 1).name);
    }

    #[test]
    fn spawn_cells_match_spawn_positions() {
        for m in all_levels() {
            for (cell, pos) in m.spawn_cells().iter().zip(m.spawns.iter()) {
                assert_eq!(*cell, (pos.x as usize, pos.y as usize));
                assert!(!m.is_wall(cell.0 as i32, cell.1 as i32));
            }
        }
    }
}
