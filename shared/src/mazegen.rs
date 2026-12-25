//! Procedural maze generation, parameterised by difficulty.
//!
//! # The grid convention
//!
//! Generation works on a *logical* grid of rooms that is then blown up into the
//! playable cell grid: logical room `(cx, cy)` lives at cell `(2cx+1, 2cy+1)`,
//! and the cell between two adjacent rooms is the wall that may be knocked out
//! to join them. That is why generated mazes always have odd dimensions and an
//! automatically sealed border — the outermost ring of cells is never a room
//! and never a joinable wall, so [`crate::validate_maze`] passes by
//! construction.
//!
//! # Difficulty
//!
//! A raw maze from either algorithm below is *perfect*: exactly one route
//! between any two points, and dead ends everywhere. That is a great hard level
//! and a miserable easy one — in a deathmatch, a perfect maze means players
//! wander without meeting. Two post-passes turn the difficulty dial:
//!
//! * **Braiding** ([`GenParams::braid`]) removes dead ends by punching one
//!   extra opening at each. Higher braid = fewer dead ends = easier.
//! * **Extra openings** ([`GenParams::extra_openings`]) knocks out additional
//!   walls at random, creating loops. More loops = more routes between any two
//!   rooms = easier to find opponents and harder to get cornered.
//!
//! Neither pass can disconnect the maze — both only ever *remove* walls — so
//! the connectivity guaranteed by the carving algorithm survives.

use crate::math::Vec2;
use crate::maze::{Cell, Maze};
use crate::pathfind;
use crate::rng::Rng;
use crate::validation::validate_maze;

/// Which carving algorithm to use. Both produce a perfect maze; they differ in
/// character, which is why both are offered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Algorithm {
    /// Depth-first carving with backtracking. Produces long, winding corridors
    /// and few junctions — it feels like a classic labyrinth.
    RecursiveBacktracker,
    /// Randomised Prim's. Grows from a frontier, producing short passages and
    /// many short branches — busier and more open-feeling than the above.
    Prim,
}

/// Everything the generator needs. Build one by hand for full control, or use
/// [`Difficulty::params`] for a sensible preset.
#[derive(Debug, Clone)]
pub struct GenParams {
    /// Total width in cells including the border. Forced odd (rounded up).
    pub width: usize,
    /// Total height in cells including the border. Forced odd (rounded up).
    pub height: usize,
    /// Seed for the deterministic RNG: same seed, same maze, every time.
    pub seed: u64,
    /// Fraction of dead ends to open up, in `[0, 1]`. 0 keeps every dead end
    /// (hardest), 1 removes essentially all of them (easiest).
    pub braid: f32,
    /// Probability of knocking out each remaining interior wall to create a
    /// loop, in `[0, 1]`. Higher means a higher branching factor.
    pub extra_openings: f32,
    /// How many spawn points to place. Clamped to the number of open cells.
    pub spawns: usize,
    /// Difficulty label carried on the resulting [`Maze`].
    pub level: u8,
    /// Display name carried on the resulting [`Maze`].
    pub name: String,
    pub algorithm: Algorithm,
}

impl GenParams {
    /// A minimal, valid parameter set you can adjust field by field.
    pub fn new(width: usize, height: usize, seed: u64) -> GenParams {
        GenParams {
            width,
            height,
            seed,
            braid: 0.5,
            extra_openings: 0.1,
            spawns: 4,
            level: 1,
            name: "Generated".to_string(),
            algorithm: Algorithm::RecursiveBacktracker,
        }
    }

    pub fn with_name(mut self, name: &str) -> GenParams {
        self.name = name.to_string();
        self
    }

    pub fn with_level(mut self, level: u8) -> GenParams {
        self.level = level;
        self
    }

    pub fn with_algorithm(mut self, algorithm: Algorithm) -> GenParams {
        self.algorithm = algorithm;
        self
    }
}

/// The three difficulty presets, matching the tone of the three built-in
/// hand-authored levels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Difficulty {
    Easy,
    Normal,
    Hard,
}

/// The presets in increasing order, so a server can cycle through them the way
/// it cycles through the built-in levels.
pub const DIFFICULTIES: [Difficulty; 3] = [Difficulty::Easy, Difficulty::Normal, Difficulty::Hard];

impl Difficulty {
    /// Position in [`DIFFICULTIES`].
    pub fn index(self) -> usize {
        match self {
            Difficulty::Easy => 0,
            Difficulty::Normal => 1,
            Difficulty::Hard => 2,
        }
    }

    /// Wraps, so incrementing past the hardest starts over at the easiest.
    pub fn from_index(index: usize) -> Difficulty {
        DIFFICULTIES[index % DIFFICULTIES.len()]
    }

    /// Parse a difficulty from a command-line style string.
    pub fn parse(s: &str) -> Option<Difficulty> {
        match s.trim().to_ascii_lowercase().as_str() {
            "easy" | "1" => Some(Difficulty::Easy),
            "normal" | "medium" | "2" => Some(Difficulty::Normal),
            "hard" | "3" => Some(Difficulty::Hard),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Difficulty::Easy => "easy",
            Difficulty::Normal => "normal",
            Difficulty::Hard => "hard",
        }
    }

    /// Preset parameters. The progression is deliberate: the maze grows, dead
    /// ends survive, and loops disappear.
    pub fn params(self, seed: u64) -> GenParams {
        match self {
            Difficulty::Easy => GenParams {
                width: 17,
                height: 17,
                seed,
                braid: 0.9,
                extra_openings: 0.30,
                spawns: 4,
                level: 1,
                name: "Generated — Easy".to_string(),
                algorithm: Algorithm::Prim,
            },
            Difficulty::Normal => GenParams {
                width: 21,
                height: 21,
                seed,
                braid: 0.45,
                extra_openings: 0.12,
                spawns: 6,
                level: 2,
                name: "Generated — Normal".to_string(),
                algorithm: Algorithm::RecursiveBacktracker,
            },
            Difficulty::Hard => GenParams {
                width: 27,
                height: 27,
                seed,
                braid: 0.10,
                extra_openings: 0.02,
                spawns: 8,
                level: 3,
                name: "Generated — Hard".to_string(),
                algorithm: Algorithm::RecursiveBacktracker,
            },
        }
    }
}

/// Generate a maze. The result is guaranteed to satisfy
/// [`crate::validate_maze`]: sealed border, spawns on open floor, and every
/// open cell reachable from every other.
///
/// Panics only if the generator itself produced an invalid maze, which would be
/// a bug in this module rather than bad input — every parameter is clamped
/// into a workable range first.
pub fn generate(params: &GenParams) -> Maze {
    // Rooms sit on odd coordinates, so both dimensions must be odd and leave
    // room for at least one room plus its border.
    let width = params.width.max(5) | 1;
    let height = params.height.max(5) | 1;
    let cols = (width - 1) / 2;
    let rows = (height - 1) / 2;

    let mut rng = Rng::new(params.seed);
    let mut cells = vec![Cell::Wall; width * height];

    match params.algorithm {
        Algorithm::RecursiveBacktracker => {
            carve_backtracker(&mut cells, width, cols, rows, &mut rng)
        }
        Algorithm::Prim => carve_prim(&mut cells, width, cols, rows, &mut rng),
    }

    add_loops(&mut cells, width, height, params.extra_openings.clamp(0.0, 1.0), &mut rng);
    braid(&mut cells, width, height, params.braid.clamp(0.0, 1.0), &mut rng);

    let mut maze = Maze {
        width,
        height,
        cells,
        spawns: Vec::new(),
        level: params.level,
        name: params.name.clone(),
    };
    // Spawn placement needs the finished grid to measure distances across, so
    // it runs against the maze rather than the raw cell buffer.
    let spawns = place_spawns(&maze, params.spawns.max(1), &mut rng);
    maze.spawns = spawns;

    debug_assert!(
        validate_maze(&maze).is_ok(),
        "generator produced an invalid maze: {:?}",
        validate_maze(&maze)
    );
    maze
}

/// Convenience: generate at a preset difficulty.
pub fn generate_difficulty(difficulty: Difficulty, seed: u64) -> Maze {
    generate(&difficulty.params(seed))
}

/// Cell index for a logical room.
#[inline]
fn room_index(width: usize, cx: usize, cy: usize) -> usize {
    (2 * cy + 1) * width + (2 * cx + 1)
}

/// Cell index of the wall between two *adjacent* rooms.
#[inline]
fn wall_between(width: usize, a: (usize, usize), b: (usize, usize)) -> usize {
    let x = (2 * a.0 + 1 + 2 * b.0 + 1) / 2;
    let y = (2 * a.1 + 1 + 2 * b.1 + 1) / 2;
    y * width + x
}

/// Orthogonal room neighbours, bounds-checked.
fn room_neighbours(cx: usize, cy: usize, cols: usize, rows: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::with_capacity(4);
    if cx + 1 < cols {
        out.push((cx + 1, cy));
    }
    if cx > 0 {
        out.push((cx - 1, cy));
    }
    if cy + 1 < rows {
        out.push((cx, cy + 1));
    }
    if cy > 0 {
        out.push((cx, cy - 1));
    }
    out
}

/// Depth-first carving with an explicit stack. Recursion is avoided on purpose:
/// a 27x27 maze is only ~170 rooms, but the stack depth of a backtracker is
/// proportional to the longest corridor, and an explicit `Vec` keeps that off
/// the call stack for any future size.
fn carve_backtracker(cells: &mut [Cell], width: usize, cols: usize, rows: usize, rng: &mut Rng) {
    let mut visited = vec![false; cols * rows];
    let start = (rng.below(cols), rng.below(rows));

    visited[start.1 * cols + start.0] = true;
    cells[room_index(width, start.0, start.1)] = Cell::Empty;

    let mut stack = vec![start];
    loop {
        let Some(&(cx, cy)) = stack.last() else { break };

        let mut options = room_neighbours(cx, cy, cols, rows);
        options.retain(|&(nx, ny)| !visited[ny * cols + nx]);

        if options.is_empty() {
            stack.pop();
            continue;
        }

        let next = options[rng.below(options.len())];
        visited[next.1 * cols + next.0] = true;
        cells[wall_between(width, (cx, cy), next)] = Cell::Empty;
        cells[room_index(width, next.0, next.1)] = Cell::Empty;
        stack.push(next);
    }
}

/// Randomised Prim's: keep a frontier of walls touching the carved region and
/// knock out a random one each step. Because the pick is uniform over the whole
/// frontier (rather than depth-first), passages stay short and branch often.
fn carve_prim(cells: &mut [Cell], width: usize, cols: usize, rows: usize, rng: &mut Rng) {
    let mut visited = vec![false; cols * rows];
    let start = (rng.below(cols), rng.below(rows));

    visited[start.1 * cols + start.0] = true;
    cells[room_index(width, start.0, start.1)] = Cell::Empty;

    // Frontier entries are (from_room, to_room) candidate joins.
    let mut frontier: Vec<((usize, usize), (usize, usize))> = room_neighbours(start.0, start.1, cols, rows)
        .into_iter()
        .map(|n| (start, n))
        .collect();

    while !frontier.is_empty() {
        // `swap_remove` gives O(1) removal; order does not matter because the
        // index was chosen uniformly at random anyway.
        let pick = rng.below(frontier.len());
        let (from, to) = frontier.swap_remove(pick);

        if visited[to.1 * cols + to.0] {
            continue; // Reached by another branch first.
        }
        visited[to.1 * cols + to.0] = true;
        cells[wall_between(width, from, to)] = Cell::Empty;
        cells[room_index(width, to.0, to.1)] = Cell::Empty;

        for n in room_neighbours(to.0, to.1, cols, rows) {
            if !visited[n.1 * cols + n.0] {
                frontier.push((to, n));
            }
        }
    }
}

/// Knock out interior walls at random to create loops. Only walls that
/// currently separate two open cells are eligible, so this never opens a hole
/// into the sealed border or creates a one-cell nub.
fn add_loops(cells: &mut [Cell], width: usize, height: usize, probability: f32, rng: &mut Rng) {
    if probability <= 0.0 {
        return;
    }
    // Collect first, then apply: mutating while scanning would let a
    // freshly-opened cell make its neighbour eligible in the same pass, which
    // would compound the probability in scan order.
    let mut candidates = Vec::new();
    for y in 1..height - 1 {
        for x in 1..width - 1 {
            let idx = y * width + x;
            if !cells[idx].is_wall() {
                continue;
            }
            let horizontal = !cells[idx - 1].is_wall() && !cells[idx + 1].is_wall();
            let vertical = !cells[idx - width].is_wall() && !cells[idx + width].is_wall();
            // Exactly one axis: a wall open on both axes is a pillar between
            // four corridors, and removing it makes an ugly 2x2 plaza.
            if horizontal != vertical {
                candidates.push(idx);
            }
        }
    }
    for idx in candidates {
        if rng.chance(probability) {
            cells[idx] = Cell::Empty;
        }
    }
}

/// Open up dead ends. A dead end is an open cell with exactly one open
/// neighbour; joining it to a second neighbour turns the stub into a through
/// route. Interior walls only, so the border stays sealed.
fn braid(cells: &mut [Cell], width: usize, height: usize, probability: f32, rng: &mut Rng) {
    if probability <= 0.0 {
        return;
    }
    for y in 1..height - 1 {
        for x in 1..width - 1 {
            let idx = y * width + x;
            if cells[idx].is_wall() {
                continue;
            }

            let steps: [(i32, i32); 4] = [(1, 0), (-1, 0), (0, 1), (0, -1)];
            let open_count = steps
                .iter()
                .filter(|(dx, dy)| {
                    let nidx = (y as i32 + dy) as usize * width + (x as i32 + dx) as usize;
                    !cells[nidx].is_wall()
                })
                .count();
            if open_count != 1 {
                continue; // Not a dead end.
            }
            if !rng.chance(probability) {
                continue;
            }

            // Candidate walls we may open: any neighbour that is a wall and is
            // not itself part of the outer border.
            let mut options: Vec<usize> = Vec::new();
            for (dx, dy) in steps {
                let nx = x as i32 + dx;
                let ny = y as i32 + dy;
                if nx <= 0 || ny <= 0 || nx as usize >= width - 1 || ny as usize >= height - 1 {
                    continue;
                }
                let nidx = ny as usize * width + nx as usize;
                if cells[nidx].is_wall() {
                    options.push(nidx);
                }
            }
            if options.is_empty() {
                continue;
            }
            cells[options[rng.below(options.len())]] = Cell::Empty;
        }
    }
}

/// Place spawn points spread as far apart as possible.
///
/// Greedy farthest-point sampling: seed at the cell most remote from an
/// arbitrary corner of the maze, then repeatedly add the open cell whose
/// distance to the *nearest existing spawn* is largest. A single multi-source
/// BFS per spawn gives exactly that, so this is O(spawns x cells) — trivial at
/// these sizes and far better than the alternative of random placement, which
/// regularly drops two spawns into the same corridor and produces instant
/// spawn-kills.
fn place_spawns(maze: &Maze, count: usize, rng: &mut Rng) -> Vec<Vec2> {
    let open = maze.open_cells();
    if open.is_empty() {
        return Vec::new();
    }

    // Seed deterministically-but-varied: a random open cell's most remote
    // partner. Starting from the remote end rather than the random cell itself
    // keeps spawns off the middle of the map.
    let seed_cell = open[rng.below(open.len())];
    let first = pathfind::distance_field(maze, &[seed_cell])
        .farthest()
        .unwrap_or(seed_cell);

    let mut chosen = vec![first];
    let wanted = count.min(open.len());
    while chosen.len() < wanted {
        let field = pathfind::distance_field(maze, &chosen);
        match field.farthest() {
            // `farthest` returns a chosen cell only when every open cell is
            // already a spawn, in which case there is nothing left to add.
            Some(cell) if !chosen.contains(&cell) => chosen.push(cell),
            _ => break,
        }
    }

    chosen.into_iter().map(pathfind::cell_center).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_presets() -> Vec<Difficulty> {
        vec![Difficulty::Easy, Difficulty::Normal, Difficulty::Hard]
    }

    /// Count open cells with at most one open neighbour.
    fn dead_ends(maze: &Maze) -> usize {
        let mut count = 0;
        for y in 0..maze.height {
            for x in 0..maze.width {
                if maze.is_wall(x as i32, y as i32) {
                    continue;
                }
                let open = [(1, 0), (-1, 0), (0, 1), (0, -1)]
                    .iter()
                    .filter(|(dx, dy)| !maze.is_wall(x as i32 + dx, y as i32 + dy))
                    .count();
                if open <= 1 {
                    count += 1;
                }
            }
        }
        count
    }

    #[test]
    fn generated_mazes_are_always_valid() {
        // Every preset, every algorithm, many seeds: validation covers the
        // sealed border, spawns on floor, and full connectivity.
        for difficulty in all_presets() {
            for seed in 0..40u64 {
                let mut params = difficulty.params(seed);
                for algorithm in [Algorithm::RecursiveBacktracker, Algorithm::Prim] {
                    params.algorithm = algorithm;
                    let maze = generate(&params);
                    assert!(
                        validate_maze(&maze).is_ok(),
                        "{:?}/{algorithm:?} seed {seed} invalid: {:?}",
                        difficulty,
                        validate_maze(&maze)
                    );
                }
            }
        }
    }

    #[test]
    fn generation_is_reproducible() {
        let a = generate_difficulty(Difficulty::Normal, 4242);
        let b = generate_difficulty(Difficulty::Normal, 4242);
        assert_eq!(a.cells, b.cells, "same seed must give the same grid");
        assert_eq!(a.spawns, b.spawns, "same seed must give the same spawns");
    }

    #[test]
    fn different_seeds_give_different_mazes() {
        let a = generate_difficulty(Difficulty::Normal, 1);
        let b = generate_difficulty(Difficulty::Normal, 2);
        assert_ne!(a.cells, b.cells);
    }

    #[test]
    fn difficulty_increases_dead_end_density() {
        // Averaged over seeds, because any single maze can buck the trend.
        let density = |d: Difficulty| -> f32 {
            let mut total = 0.0;
            for seed in 0..20u64 {
                let m = generate_difficulty(d, seed);
                let open = m.cells.iter().filter(|c| !c.is_wall()).count();
                total += dead_ends(&m) as f32 / open as f32;
            }
            total / 20.0
        };
        let easy = density(Difficulty::Easy);
        let normal = density(Difficulty::Normal);
        let hard = density(Difficulty::Hard);
        assert!(
            easy < normal && normal < hard,
            "dead-end density should rise with difficulty: {easy} / {normal} / {hard}"
        );
    }

    #[test]
    fn difficulty_increases_size() {
        let easy = generate_difficulty(Difficulty::Easy, 0);
        let normal = generate_difficulty(Difficulty::Normal, 0);
        let hard = generate_difficulty(Difficulty::Hard, 0);
        assert!(easy.width < normal.width && normal.width < hard.width);
    }

    #[test]
    fn dimensions_are_forced_odd_and_sane() {
        // Even and undersized requests are corrected rather than rejected.
        let maze = generate(&GenParams::new(20, 2, 9));
        assert_eq!(maze.width % 2, 1);
        assert_eq!(maze.height % 2, 1);
        assert!(maze.height >= 5);
        assert!(validate_maze(&maze).is_ok());
    }

    #[test]
    fn spawns_are_spread_out() {
        // With farthest-point placement no two spawns should share a cell, and
        // they should be meaningfully apart rather than clustered.
        let maze = generate_difficulty(Difficulty::Hard, 77);
        let cells = maze.spawn_cells();
        assert_eq!(cells.len(), 8);
        for (i, a) in cells.iter().enumerate() {
            for b in cells.iter().skip(i + 1) {
                assert_ne!(a, b, "duplicate spawn cell {a:?}");
            }
        }
        let field = crate::pathfind::distance_field(&maze, &cells[..1]);
        let nearest_other = cells[1..]
            .iter()
            .filter_map(|c| field.get(c.0 as i32, c.1 as i32))
            .min()
            .unwrap();
        assert!(nearest_other > 3, "spawns are clustered: {nearest_other}");
    }

    #[test]
    fn requesting_more_spawns_than_cells_is_clamped() {
        let mut params = GenParams::new(5, 5, 1);
        params.spawns = 500;
        let maze = generate(&params);
        let open = maze.cells.iter().filter(|c| !c.is_wall()).count();
        assert!(maze.spawns.len() <= open);
        assert!(!maze.spawns.is_empty());
    }

    #[test]
    fn difficulty_strings_round_trip() {
        assert_eq!(Difficulty::parse("Easy"), Some(Difficulty::Easy));
        assert_eq!(Difficulty::parse(" hard "), Some(Difficulty::Hard));
        assert_eq!(Difficulty::parse("2"), Some(Difficulty::Normal));
        assert_eq!(Difficulty::parse("nope"), None);
    }
}
