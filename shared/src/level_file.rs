//! Reading and writing mazes as plain text.
//!
//! The built-in levels are compiled-in string constants, but anything produced
//! outside the binary — by the level editor, or by the generator when you want
//! to keep a good seed — needs a file format. This is it.
//!
//! ```text
//! name = Twisted Halls
//! level = 2
//! ---
//! ####################
//! #S...#.....#......S#
//! ...
//! ```
//!
//! Header keys go before a `---` separator; everything after it is the grid in
//! the same `#` / `.` / `S` alphabet used by [`Maze::from_ascii`]. The
//! separator (rather than a comment prefix) is what keeps parsing unambiguous:
//! `#` is a wall, so it could never double as a comment marker.
//!
//! A file with no header at all is accepted and given defaults, so you can
//! paste a bare grid straight in.

use crate::maze::{Cell, Maze};

// The grid alphabet is defined by the maze format itself; re-exported here so
// tools that only deal in files have one place to look.
pub use crate::maze::{FLOOR_CHAR, SPAWN_CHAR, WALL_CHAR};

const SEPARATOR: &str = "---";

/// Serialise a maze to the text format, header included.
pub fn to_text(maze: &Maze) -> String {
    let mut out = String::new();
    out.push_str(&format!("name = {}\n", maze.name));
    out.push_str(&format!("level = {}\n", maze.level));
    out.push_str(SEPARATOR);
    out.push('\n');
    out.push_str(&to_grid(maze));
    out
}

/// Just the grid rows, newline-terminated — no header.
pub fn to_grid(maze: &Maze) -> String {
    maze.to_ascii()
}

/// Parse the text format. Returns a description of the problem rather than
/// panicking: unlike the built-in levels, this input is not under our control.
///
/// Note that this deliberately does **not** call [`crate::validate_maze`] — a
/// level editor needs to load a half-finished, still-illegal maze in order to
/// fix it. Validate separately when you are about to *play* the maze.
pub fn from_text(text: &str) -> Result<Maze, String> {
    let mut name = String::from("Untitled");
    let mut level: u8 = 1;

    let (header, body) = match text.split_once(&format!("\n{SEPARATOR}")) {
        Some((h, b)) => (h, b),
        // No separator: treat the whole file as a bare grid.
        None => ("", text),
    };

    for (n, line) in header.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            return Err(format!(
                "header line {} is not `key = value`: {line:?}",
                n + 1
            ));
        };
        let value = value.trim();
        match key.trim().to_ascii_lowercase().as_str() {
            "name" => name = value.to_string(),
            "level" => {
                level = value
                    .parse::<u8>()
                    .map_err(|_| format!("`level` must be a number 0-255, got {value:?}"))?
            }
            other => return Err(format!("unknown header key {other:?}")),
        }
    }

    Maze::try_from_ascii(level, &name, body)
}

/// Emit the maze as a Rust `const` declaration ready to paste into
/// `shared/src/maze.rs`, so an edited or generated level can be promoted to a
/// built-in one without hand-retyping the grid.
pub fn to_rust_const(maze: &Maze, const_name: &str) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "/// {} — {}x{}, {} spawns.\n",
        maze.name,
        maze.width,
        maze.height,
        maze.spawns.len()
    ));
    out.push_str(&format!("const {const_name}: &str = \"\n"));
    out.push_str(&to_grid(maze));
    out.push_str("\";\n");
    out
}

/// Replace a maze's grid contents from raw rows, keeping its name and level.
/// The editor uses this to apply an edit buffer back onto a maze.
pub fn grid_from_rows(rows: &[String], level: u8, name: &str) -> Result<Maze, String> {
    Maze::try_from_ascii(level, name, &rows.join("\n"))
}

/// Convert a maze into an editable buffer of rows in the text alphabet.
pub fn rows_from_maze(maze: &Maze) -> Vec<String> {
    to_grid(maze).lines().map(|l| l.to_string()).collect()
}

/// Map a text-format character to a cell, reporting whether it marks a spawn.
/// Returns `None` for any character that is not part of the alphabet.
pub fn parse_char(ch: char) -> Option<(Cell, bool)> {
    match ch {
        WALL_CHAR => Some((Cell::Wall, false)),
        FLOOR_CHAR => Some((Cell::Empty, false)),
        SPAWN_CHAR => Some((Cell::Empty, true)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maze;

    #[test]
    fn built_in_levels_round_trip() {
        for original in maze::all_levels() {
            let text = to_text(&original);
            let parsed = from_text(&text).expect("our own output must parse");

            assert_eq!(parsed.name, original.name);
            assert_eq!(parsed.level, original.level);
            assert_eq!(parsed.width, original.width);
            assert_eq!(parsed.height, original.height);
            assert_eq!(parsed.cells, original.cells);
            // Spawn ordering is row-major in both directions, so this is a
            // strict equality and not just a set comparison.
            assert_eq!(parsed.spawns, original.spawns);
        }
    }

    #[test]
    fn a_bare_grid_parses_with_defaults() {
        let maze = from_text("#####\n#S..#\n#####").expect("bare grid should parse");
        assert_eq!(maze.width, 5);
        assert_eq!(maze.height, 3);
        assert_eq!(maze.name, "Untitled");
        assert_eq!(maze.level, 1);
        assert_eq!(maze.spawns.len(), 1);
    }

    #[test]
    fn headers_are_applied() {
        let maze = from_text("name = Test Arena\nlevel = 7\n---\n#####\n#S..#\n#####").unwrap();
        assert_eq!(maze.name, "Test Arena");
        assert_eq!(maze.level, 7);
    }

    #[test]
    fn malformed_input_is_reported_not_panicked() {
        assert!(from_text("name Test\n---\n#####\n#S..#\n#####").is_err());
        assert!(from_text("colour = red\n---\n#####\n#S..#\n#####").is_err());
        assert!(from_text("level = huge\n---\n#####\n#S..#\n#####").is_err());
        // Ragged rows.
        assert!(from_text("#####\n#S.#\n#####").is_err());
        // Unknown glyph.
        assert!(from_text("#####\n#SX.#\n#####").is_err());
        // No spawns.
        assert!(from_text("#####\n#...#\n#####").is_err());
    }

    #[test]
    fn rust_const_output_parses_back() {
        let original = maze::level(0);
        let source = to_rust_const(&original, "LEVEL_1");
        assert!(source.contains("const LEVEL_1: &str = \""));

        // Pull the grid back out of the generated declaration and re-parse it,
        // which is exactly what pasting it into maze.rs would do.
        let start = source.find("= \"").unwrap() + 3;
        let end = source.rfind("\";").unwrap();
        let grid = &source[start..end];
        let parsed = Maze::try_from_ascii(original.level, &original.name, grid).unwrap();
        assert_eq!(parsed.cells, original.cells);
        assert_eq!(parsed.spawns, original.spawns);
    }

    #[test]
    fn editor_buffer_round_trips() {
        let original = maze::level(1);
        let rows = rows_from_maze(&original);
        assert_eq!(rows.len(), original.height);
        let rebuilt = grid_from_rows(&rows, original.level, &original.name).unwrap();
        assert_eq!(rebuilt.cells, original.cells);
    }

    #[test]
    fn character_alphabet_is_exhaustive() {
        assert_eq!(parse_char('#'), Some((Cell::Wall, false)));
        assert_eq!(parse_char('.'), Some((Cell::Empty, false)));
        assert_eq!(parse_char('S'), Some((Cell::Empty, true)));
        assert_eq!(parse_char('x'), None);
    }
}
