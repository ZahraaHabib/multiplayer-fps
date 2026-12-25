//! Shared validation for the maze contract.
//!
//! [`validate_maze`] encodes the invariants every maze must satisfy before the
//! server can treat it as authoritative. Built-in levels are expected to
//! satisfy them by construction, but the procedural generator, the level
//! editor and any hand-edited file need the same check to guarantee legality —
//! and a hand-authored level can absolutely violate them by accident.
//!
//! The invariants:
//!
//! 1. **Coherent dimensions** — the cell storage matches the declared size.
//! 2. **A sealed border** — players can never walk out of the world.
//! 3. **Spawns on open floor** — nobody starts inside a wall.
//! 4. **Full connectivity** — every open cell is reachable from every other.
//!
//! The last one is the expensive check and the one worth explaining. A maze
//! with a walled-off region renders perfectly and passes every cheap structural
//! test, but it silently breaks the match: players spawned in a sealed pocket
//! can neither shoot nor be shot by anyone outside it, so with the round ending
//! on a kill count, the game can never end. Two of the three original built-in
//! levels shipped with exactly this defect, which is why the check exists.

use crate::maze::Maze;
use crate::pathfind;

pub fn validate_maze(maze: &Maze) -> Result<(), String> {
    if maze.width == 0 || maze.height == 0 {
        return Err("maze dimensions must be greater than zero".into());
    }
    if maze.cells.len() != maze.width * maze.height {
        return Err("maze cell storage does not match declared dimensions".into());
    }
    if maze.spawns.is_empty() {
        return Err("maze must define at least one spawn point".into());
    }

    let border_is_walled = |x: usize, y: usize| -> bool {
        x == 0 || y == 0 || x + 1 == maze.width || y + 1 == maze.height
    };

    for y in 0..maze.height {
        for x in 0..maze.width {
            let idx = maze.index(x, y);
            let cell = maze.cells[idx];
            if border_is_walled(x, y) && !cell.is_wall() {
                return Err(format!("maze border at ({x},{y}) must be a wall"));
            }
        }
    }

    for spawn in &maze.spawns {
        if maze.is_wall_at(*spawn) {
            return Err(format!("spawn {:?} is inside a wall", spawn));
        }
    }

    let orphans = pathfind::unreachable_open_cells(maze);
    if !orphans.is_empty() {
        return Err(format!(
            "maze is not fully connected: {} open cell(s) are sealed off, \
             starting at {:?} — players spawned there could never reach anyone",
            orphans.len(),
            orphans[0]
        ));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maze::Cell;

    #[test]
    fn builtin_levels_are_valid() {
        for level in crate::maze::all_levels() {
            assert!(
                validate_maze(&level).is_ok(),
                "level '{}' should validate: {:?}",
                level.name,
                validate_maze(&level)
            );
        }
    }

    #[test]
    fn maze_validation_rejects_unsealed_borders() {
        // 3x3 with a spawn in the middle so the failure is specifically the
        // unsealed top-left corner, not the "no spawns" check.
        let mut maze = Maze::from_ascii(1, "invalid", "###\n#S#\n###");
        maze.cells[0] = Cell::Empty; // punch a hole in the sealed border
        let err = validate_maze(&maze).unwrap_err();
        assert!(err.contains("border"), "unexpected error: {err}");
    }

    #[test]
    fn maze_validation_rejects_spawn_in_wall() {
        let mut maze = Maze::from_ascii(1, "invalid", "###\n#S#\n###");
        let spawn_idx = maze.index(1, 1);
        maze.cells[spawn_idx] = Cell::Wall;
        let err = validate_maze(&maze).unwrap_err();
        assert!(err.contains("inside a wall"), "unexpected error: {err}");
    }

    #[test]
    fn maze_validation_rejects_sealed_off_pockets() {
        // The defect that shipped in levels 2 and 3: a perfectly legal-looking
        // grid whose floor is split into two regions that cannot reach each
        // other.
        let maze = Maze::from_ascii(1, "split", "#####\n#S#.#\n#####");
        let err = validate_maze(&maze).unwrap_err();
        assert!(err.contains("not fully connected"), "unexpected error: {err}");
    }

    #[test]
    fn maze_validation_rejects_mismatched_storage() {
        let mut maze = Maze::from_ascii(1, "invalid", "###\n#S#\n###");
        maze.cells.pop();
        let err = validate_maze(&maze).unwrap_err();
        assert!(err.contains("dimensions"), "unexpected error: {err}");
    }

    #[test]
    fn maze_validation_rejects_missing_spawns() {
        let mut maze = Maze::from_ascii(1, "invalid", "###\n#S#\n###");
        maze.spawns.clear();
        let err = validate_maze(&maze).unwrap_err();
        assert!(err.contains("spawn point"), "unexpected error: {err}");
    }
}
