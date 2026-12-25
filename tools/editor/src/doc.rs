//! The editable document: a character grid plus its metadata.
//!
//! Editing happens on `Vec<Vec<char>>` rather than on a [`Maze`] directly, and
//! that is deliberate. A [`Maze`] is always a *legal* maze — it cannot be
//! parsed with a hole in its border or with no spawn points. A level under
//! construction is illegal almost the whole time you are working on it. So the
//! editor keeps a loose grid and converts to a `Maze` only when asked to check,
//! save or export.

use shared::level_file;
use shared::maze::{self, Maze, FLOOR_CHAR, SPAWN_CHAR, WALL_CHAR};
use shared::mazegen::{self, Difficulty};
use shared::pathfind;
use shared::validate_maze;

/// How many edits back you can step. Bounded so a long session cannot grow
/// without limit; deep history is what `save` is for.
const UNDO_DEPTH: usize = 64;

#[derive(Clone)]
struct Snapshot {
    rows: Vec<Vec<char>>,
    name: String,
    level: u8,
}

pub struct Doc {
    rows: Vec<Vec<char>>,
    pub name: String,
    pub level: u8,
    /// Where a bare `save` writes to.
    pub path: Option<String>,
    /// Set by every mutation, cleared by `save`; drives the quit warning.
    pub dirty: bool,
    undo_stack: Vec<Snapshot>,
}

impl Doc {
    /// A blank room: sealed border, open interior, no spawns yet.
    pub fn blank(width: usize, height: usize) -> Result<Doc, String> {
        // Below 3x3 there is no interior at all once the border is drawn.
        if width < 3 || height < 3 {
            return Err("a maze must be at least 3x3".to_string());
        }
        let mut rows = vec![vec![FLOOR_CHAR; width]; height];
        for (y, row) in rows.iter_mut().enumerate() {
            for (x, cell) in row.iter_mut().enumerate() {
                if x == 0 || y == 0 || x + 1 == width || y + 1 == height {
                    *cell = WALL_CHAR;
                }
            }
        }
        Ok(Doc {
            rows,
            name: "Untitled".to_string(),
            level: 1,
            path: None,
            dirty: false,
            undo_stack: Vec::new(),
        })
    }

    pub fn from_maze(maze: &Maze) -> Doc {
        Doc {
            rows: maze.to_ascii().lines().map(|l| l.chars().collect()).collect(),
            name: maze.name.clone(),
            level: maze.level,
            path: None,
            dirty: false,
            undo_stack: Vec::new(),
        }
    }

    /// Load one of the built-in levels for tweaking.
    pub fn builtin(index: usize) -> Doc {
        Doc::from_maze(&maze::level(index))
    }

    /// Generate a fresh maze to use as a starting point.
    pub fn generated(difficulty: Difficulty, seed: u64) -> Doc {
        let mut doc = Doc::from_maze(&mazegen::generate_difficulty(difficulty, seed));
        doc.dirty = true; // Nothing on disk matches this yet.
        doc
    }

    pub fn load(path: &str) -> Result<Doc, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read {path}: {e}"))?;
        // Parse leniently: the file may be a work in progress that no longer
        // satisfies the maze invariants, and refusing to open it would leave
        // no way to fix it.
        let mut doc = match level_file::from_text(&text) {
            Ok(maze) => Doc::from_maze(&maze),
            Err(_) => Doc::from_loose_text(&text)?,
        };
        doc.path = Some(path.to_string());
        doc.dirty = false;
        Ok(doc)
    }

    /// Last-resort loader for a file that will not parse as a maze: keep any
    /// rows made of known glyphs and pad them to a common width.
    fn from_loose_text(text: &str) -> Result<Doc, String> {
        let body = match text.split_once("\n---") {
            Some((_, body)) => body,
            None => text,
        };
        let mut rows: Vec<Vec<char>> = Vec::new();
        for line in body.lines() {
            let trimmed = line.trim_end();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(bad) = trimmed.chars().find(|c| level_file::parse_char(*c).is_none()) {
                return Err(format!("unrecognised character {bad:?} in the grid"));
            }
            rows.push(trimmed.chars().collect());
        }
        if rows.is_empty() {
            return Err("no grid rows found".to_string());
        }
        let width = rows.iter().map(|r| r.len()).max().unwrap_or(0);
        for row in &mut rows {
            row.resize(width, WALL_CHAR);
        }
        Ok(Doc {
            rows,
            name: "Untitled".to_string(),
            level: 1,
            path: None,
            dirty: true,
            undo_stack: Vec::new(),
        })
    }

    pub fn width(&self) -> usize {
        self.rows.first().map_or(0, |r| r.len())
    }

    pub fn height(&self) -> usize {
        self.rows.len()
    }

    pub fn in_bounds(&self, x: usize, y: usize) -> bool {
        y < self.height() && x < self.width()
    }

    /// Convert to a real maze, or explain why it cannot be one yet.
    pub fn to_maze(&self) -> Result<Maze, String> {
        let art: String = self
            .rows
            .iter()
            .map(|r| r.iter().collect::<String>())
            .collect::<Vec<String>>()
            .join("\n");
        Maze::try_from_ascii(self.level, &self.name, &art)
    }

    // --- editing -----------------------------------------------------------

    fn checkpoint(&mut self) {
        self.undo_stack.push(Snapshot {
            rows: self.rows.clone(),
            name: self.name.clone(),
            level: self.level,
        });
        if self.undo_stack.len() > UNDO_DEPTH {
            self.undo_stack.remove(0);
        }
        self.dirty = true;
    }

    pub fn undo(&mut self) -> Result<(), String> {
        let snapshot = self.undo_stack.pop().ok_or("nothing to undo")?;
        self.rows = snapshot.rows;
        self.name = snapshot.name;
        self.level = snapshot.level;
        Ok(())
    }

    pub fn set(&mut self, x: usize, y: usize, ch: char) -> Result<(), String> {
        validate_glyph(ch)?;
        if !self.in_bounds(x, y) {
            return Err(format!(
                "({x},{y}) is outside the {}x{} grid",
                self.width(),
                self.height()
            ));
        }
        self.checkpoint();
        self.rows[y][x] = ch;
        Ok(())
    }

    /// Paint an inclusive rectangle. Corners may be given in any order.
    pub fn rect(
        &mut self,
        x1: usize,
        y1: usize,
        x2: usize,
        y2: usize,
        ch: char,
    ) -> Result<usize, String> {
        validate_glyph(ch)?;
        let (lo_x, hi_x) = (x1.min(x2), x1.max(x2));
        let (lo_y, hi_y) = (y1.min(y2), y1.max(y2));
        if !self.in_bounds(hi_x, hi_y) {
            return Err(format!(
                "({hi_x},{hi_y}) is outside the {}x{} grid",
                self.width(),
                self.height()
            ));
        }
        self.checkpoint();
        let mut painted = 0;
        for y in lo_y..=hi_y {
            for x in lo_x..=hi_x {
                self.rows[y][x] = ch;
                painted += 1;
            }
        }
        Ok(painted)
    }

    pub fn fill(&mut self, ch: char) -> Result<(), String> {
        validate_glyph(ch)?;
        self.checkpoint();
        for row in &mut self.rows {
            for cell in row.iter_mut() {
                *cell = ch;
            }
        }
        Ok(())
    }

    /// Re-seal the outer border. The single most common thing to get wrong by
    /// hand, and the one the server will refuse to run.
    pub fn seal_border(&mut self) -> usize {
        self.checkpoint();
        let (w, h) = (self.width(), self.height());
        let mut changed = 0;
        for y in 0..h {
            for x in 0..w {
                if (x == 0 || y == 0 || x + 1 == w || y + 1 == h) && self.rows[y][x] != WALL_CHAR {
                    self.rows[y][x] = WALL_CHAR;
                    changed += 1;
                }
            }
        }
        changed
    }

    pub fn clear_spawns(&mut self) -> usize {
        self.checkpoint();
        let mut cleared = 0;
        for row in &mut self.rows {
            for cell in row.iter_mut() {
                if *cell == SPAWN_CHAR {
                    *cell = FLOOR_CHAR;
                    cleared += 1;
                }
            }
        }
        cleared
    }

    pub fn set_name(&mut self, name: &str) {
        self.checkpoint();
        self.name = name.to_string();
    }

    pub fn set_level(&mut self, level: u8) {
        self.checkpoint();
        self.level = level;
    }

    // --- output ------------------------------------------------------------

    /// The grid with coordinate rulers, so `set X Y` can be typed by reading
    /// straight off the screen.
    pub fn render(&self) -> String {
        let width = self.width();
        let gutter = self.height().saturating_sub(1).to_string().len().max(2);
        let mut out = String::new();

        // Tens ruler, then units — two lines so columns past 9 stay readable.
        if width > 10 {
            out.push_str(&" ".repeat(gutter + 1));
            for x in 0..width {
                out.push(if x % 10 == 0 {
                    char::from_digit((x / 10 % 10) as u32, 10).unwrap_or(' ')
                } else {
                    ' '
                });
            }
            out.push('\n');
        }
        out.push_str(&" ".repeat(gutter + 1));
        for x in 0..width {
            out.push(char::from_digit((x % 10) as u32, 10).unwrap_or(' '));
        }
        out.push('\n');

        for row in &self.rows {
            out.push_str(&" ".repeat(gutter + 1));
            out.extend(row.iter());
            out.push('\n');
        }
        out
    }

    /// A human-readable audit: whether this is playable, and the numbers that
    /// describe how hard it is.
    pub fn report(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "{} — level {}, {}x{}\n",
            self.name,
            self.level,
            self.width(),
            self.height()
        ));

        let maze = match self.to_maze() {
            Ok(maze) => maze,
            Err(e) => {
                out.push_str(&format!("NOT A VALID GRID: {e}\n"));
                return out;
            }
        };

        let open = maze.open_cells().len();
        let dead_ends = count_dead_ends(&maze);
        out.push_str(&format!(
            "spawns: {}   open cells: {} ({:.0}% of the grid)   dead ends: {}\n",
            maze.spawns.len(),
            open,
            100.0 * open as f32 / (maze.width * maze.height) as f32,
            dead_ends
        ));

        match validate_maze(&maze) {
            Ok(()) => out.push_str("PLAYABLE — the server will accept this level.\n"),
            Err(e) => {
                out.push_str(&format!("NOT PLAYABLE: {e}\n"));
                // Connectivity failures are the hard ones to see by eye, so
                // spell out exactly which cells are stranded.
                let orphans = pathfind::unreachable_open_cells(&maze);
                if !orphans.is_empty() {
                    let listed: Vec<String> = orphans
                        .iter()
                        .take(12)
                        .map(|(x, y)| format!("({x},{y})"))
                        .collect();
                    out.push_str(&format!(
                        "  sealed-off cells: {}{}\n",
                        listed.join(" "),
                        if orphans.len() > 12 {
                            format!(" ... and {} more", orphans.len() - 12)
                        } else {
                            String::new()
                        }
                    ));
                    out.push_str("  fix with `set X Y .` to knock a hole through\n");
                }
            }
        }
        out
    }

    /// Write the level file. Refuses to save something the server could not
    /// load, so a broken level never reaches a match.
    pub fn save(&mut self, path: &str) -> Result<(), String> {
        let maze = self.to_maze()?;
        validate_maze(&maze)?;
        std::fs::write(path, level_file::to_text(&maze))
            .map_err(|e| format!("cannot write {path}: {e}"))?;
        self.path = Some(path.to_string());
        self.dirty = false;
        Ok(())
    }

    /// Emit a Rust `const` to paste into `shared/src/maze.rs`, promoting this
    /// level to a built-in one.
    pub fn export_rust(&self, const_name: &str) -> Result<String, String> {
        let maze = self.to_maze()?;
        Ok(level_file::to_rust_const(&maze, const_name))
    }
}

fn validate_glyph(ch: char) -> Result<(), String> {
    if level_file::parse_char(ch).is_some() {
        Ok(())
    } else {
        Err(format!(
            "{ch:?} is not a maze glyph — use '{WALL_CHAR}' (wall), \
             '{FLOOR_CHAR}' (floor) or '{SPAWN_CHAR}' (spawn)"
        ))
    }
}

fn count_dead_ends(maze: &Maze) -> usize {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn playable() -> Doc {
        Doc::builtin(0)
    }

    #[test]
    fn a_blank_document_is_sealed_but_not_yet_playable() {
        let doc = Doc::blank(9, 9).unwrap();
        assert_eq!(doc.width(), 9);
        assert_eq!(doc.height(), 9);
        // No spawns yet, so it is not a maze.
        assert!(doc.to_maze().is_err());
        assert!(doc.report().contains("NOT A VALID GRID"));
    }

    #[test]
    fn tiny_documents_are_refused() {
        assert!(Doc::blank(2, 9).is_err());
        assert!(Doc::blank(9, 1).is_err());
        assert!(Doc::blank(3, 3).is_ok());
    }

    #[test]
    fn a_blank_document_becomes_playable_once_it_has_a_spawn() {
        let mut doc = Doc::blank(9, 9).unwrap();
        doc.set(4, 4, SPAWN_CHAR).unwrap();
        let maze = doc.to_maze().expect("should parse now");
        assert!(validate_maze(&maze).is_ok());
        assert!(doc.report().contains("PLAYABLE"));
    }

    #[test]
    fn built_in_levels_load_and_are_reported_playable() {
        for index in 0..shared::LEVEL_COUNT {
            let doc = Doc::builtin(index);
            assert!(
                doc.report().contains("PLAYABLE"),
                "built-in level {index} should be playable:\n{}",
                doc.report()
            );
        }
    }

    #[test]
    fn painting_out_of_bounds_is_an_error_not_a_panic() {
        let mut doc = Doc::blank(9, 9).unwrap();
        assert!(doc.set(9, 0, WALL_CHAR).is_err());
        assert!(doc.set(0, 9, WALL_CHAR).is_err());
        assert!(doc.rect(0, 0, 20, 20, WALL_CHAR).is_err());
    }

    #[test]
    fn unknown_glyphs_are_refused() {
        let mut doc = Doc::blank(9, 9).unwrap();
        assert!(doc.set(4, 4, 'X').is_err());
        assert!(doc.fill('~').is_err());
    }

    #[test]
    fn rect_paints_inclusive_and_accepts_either_corner_order() {
        let mut doc = Doc::blank(9, 9).unwrap();
        let painted = doc.rect(5, 5, 3, 3, WALL_CHAR).unwrap();
        assert_eq!(painted, 9, "3x3 inclusive");
        assert_eq!(doc.rows[3][3], WALL_CHAR);
        assert_eq!(doc.rows[5][5], WALL_CHAR);
        assert_eq!(doc.rows[6][6], FLOOR_CHAR);
    }

    #[test]
    fn undo_restores_the_previous_state() {
        let mut doc = playable();
        let before = doc.to_maze().unwrap().cells;
        doc.fill(WALL_CHAR).unwrap();
        assert!(doc.to_maze().is_err(), "all wall means no spawns");
        doc.undo().unwrap();
        assert_eq!(doc.to_maze().unwrap().cells, before);
    }

    #[test]
    fn undo_runs_out_gracefully() {
        let mut doc = Doc::blank(5, 5).unwrap();
        assert!(doc.undo().is_err());
    }

    #[test]
    fn undo_covers_metadata_too() {
        let mut doc = playable();
        let original = doc.name.clone();
        doc.set_name("Renamed");
        assert_eq!(doc.name, "Renamed");
        doc.undo().unwrap();
        assert_eq!(doc.name, original);
    }

    #[test]
    fn sealing_the_border_fixes_a_hole() {
        let mut doc = playable();
        doc.set(0, 5, FLOOR_CHAR).unwrap();
        assert!(validate_maze(&doc.to_maze().unwrap()).is_err());
        let fixed = doc.seal_border();
        assert_eq!(fixed, 1);
        assert!(validate_maze(&doc.to_maze().unwrap()).is_ok());
    }

    #[test]
    fn the_report_names_the_cells_it_cannot_reach() {
        // Wall off a corner of the open arena and check the editor says so.
        let mut doc = Doc::blank(9, 9).unwrap();
        doc.set(4, 4, SPAWN_CHAR).unwrap();
        doc.rect(1, 6, 6, 6, WALL_CHAR).unwrap();
        doc.rect(6, 6, 6, 7, WALL_CHAR).unwrap();
        let report = doc.report();
        assert!(
            report.contains("NOT PLAYABLE") && report.contains("sealed-off cells"),
            "expected a connectivity complaint, got:\n{report}"
        );
    }

    #[test]
    fn saving_refuses_an_unplayable_level() {
        let mut doc = Doc::blank(9, 9).unwrap(); // no spawns
        let path = std::env::temp_dir().join("mazewars-editor-test-invalid.txt");
        let _ = std::fs::remove_file(&path);

        assert!(doc.save(path.to_str().unwrap()).is_err());
        assert!(!path.exists(), "nothing should have been written");
    }

    #[test]
    fn saving_and_loading_round_trips() {
        let mut doc = playable();
        doc.set_name("Round Trip");
        doc.set_level(2);

        let path = std::env::temp_dir().join("mazewars-editor-test-roundtrip.txt");
        let path = path.to_str().unwrap().to_string();
        doc.save(&path).expect("a built-in level must be saveable");
        assert!(!doc.dirty, "saving clears the dirty flag");

        let reloaded = Doc::load(&path).expect("our own file must load");
        assert_eq!(reloaded.name, "Round Trip");
        assert_eq!(reloaded.level, 2);
        assert_eq!(
            reloaded.to_maze().unwrap().cells,
            doc.to_maze().unwrap().cells
        );

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_work_in_progress_file_still_opens() {
        // No spawns and a hole in the border: illegal as a maze, but the whole
        // point of an editor is to be able to open it and fix it.
        let path = std::env::temp_dir().join("mazewars-editor-test-wip.txt");
        std::fs::write(&path, "#####\n....#\n#####\n").unwrap();
        let doc = Doc::load(path.to_str().unwrap()).expect("should open leniently");
        assert_eq!(doc.width(), 5);
        assert_eq!(doc.height(), 3);
        assert!(doc.to_maze().is_err(), "still not a legal maze");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_file_of_nonsense_is_rejected() {
        let path = std::env::temp_dir().join("mazewars-editor-test-junk.txt");
        std::fs::write(&path, "this is not a maze at all\n").unwrap();
        assert!(Doc::load(path.to_str().unwrap()).is_err());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn generated_documents_are_playable_immediately() {
        let doc = Doc::generated(Difficulty::Normal, 5);
        assert!(doc.report().contains("PLAYABLE"), "{}", doc.report());
        assert!(doc.dirty, "generated content is unsaved by definition");
    }

    #[test]
    fn rust_export_can_be_parsed_back() {
        let doc = playable();
        let source = doc.export_rust("LEVEL_TEST").unwrap();
        assert!(source.contains("const LEVEL_TEST: &str"));
        let start = source.find("= \"").unwrap() + 3;
        let end = source.rfind("\";").unwrap();
        let parsed = Maze::try_from_ascii(1, "x", &source[start..end]).unwrap();
        assert_eq!(parsed.cells, doc.to_maze().unwrap().cells);
    }

    #[test]
    fn the_ruler_lines_up_with_the_grid() {
        let doc = Doc::builtin(2); // 24 wide, so both ruler rows appear
        let rendered = doc.render();
        let lines: Vec<&str> = rendered.lines().collect();
        // Two ruler rows, then one line per grid row.
        assert_eq!(lines.len(), doc.height() + 2);
        // The grid content starts at the same column on every row.
        let first_grid_line = lines[2];
        assert!(first_grid_line.trim_start().starts_with(WALL_CHAR));
    }

    #[test]
    fn clearing_spawns_reports_how_many_went() {
        let mut doc = playable();
        let expected = doc.to_maze().unwrap().spawns.len();
        assert_eq!(doc.clear_spawns(), expected);
        assert!(doc.to_maze().is_err(), "no spawns left");
    }
}
