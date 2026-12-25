//! Maze Wars level editor — a text-based tool for painting levels and
//! exporting them to the shared maze format.
//!
//! It is a command REPL rather than a GUI on purpose: it has no dependencies
//! beyond the `shared` crate, it runs over SSH and inside the Docker image, and
//! its whole state is a grid you can see. Type `help` for the command list.
//!
//! ```text
//! $ cargo run --bin editor -- --builtin 1
//! maze> rect 4 4 8 8 #
//! maze> spawn 2 2
//! maze> check
//! maze> save arena.txt
//! ```
//!
//! The output of `save` is what `server --map FILE` loads.

mod doc;

use std::io::{self, BufRead, Write};

use shared::mazegen::Difficulty;

use doc::Doc;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        print_startup_usage();
        return;
    }

    let mut document = match open_initial(&args) {
        Ok(doc) => doc,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };

    println!("Maze Wars level editor — type `help` for commands, `quit` to leave.");
    println!("{}", document.render());
    println!("{}", document.report());

    let stdin = io::stdin();
    let mut lines = stdin.lock().lines();
    loop {
        print!("maze> ");
        // Prompts are only useful if they appear before the input is read.
        let _ = io::stdout().flush();

        let Some(line) = lines.next() else { break };
        let line = match line {
            Ok(line) => line,
            Err(e) => {
                eprintln!("input error: {e}");
                break;
            }
        };

        match dispatch(&mut document, line.trim()) {
            Ok(Outcome::Continue) => {}
            Ok(Outcome::Quit) => break,
            Err(e) => println!("error: {e}"),
        }
    }
}

/// Open whatever the command line asked for, defaulting to a blank canvas.
///
/// Only the first argument selects a source — the editor opens exactly one
/// document, so there is nothing for a second one to mean.
fn open_initial(args: &[String]) -> Result<Doc, String> {
    let Some(first) = args.first() else {
        // Nothing asked for: a blank room to paint into.
        return Doc::blank(21, 21);
    };

    match first.as_str() {
        "--builtin" => {
            let n = numeric_arg(args, 1, "--builtin")?;
            if n == 0 || n > shared::LEVEL_COUNT {
                return Err(format!("--builtin must be 1-{}", shared::LEVEL_COUNT));
            }
            Ok(Doc::builtin(n - 1))
        }
        "--gen" => {
            let raw = args.get(1).ok_or("--gen needs easy, normal or hard")?;
            let difficulty = Difficulty::parse(raw)
                .ok_or_else(|| format!("--gen expects easy, normal or hard, got {raw:?}"))?;
            // An optional seed may follow the difficulty.
            let seed = args.get(2).and_then(|s| s.parse::<u64>().ok()).unwrap_or(1);
            Ok(Doc::generated(difficulty, seed))
        }
        "--new" => {
            let w = numeric_arg(args, 1, "--new")?;
            let h = numeric_arg(args, 2, "--new")?;
            Doc::blank(w, h)
        }
        other if other.starts_with("--") => Err(format!("unknown option {other:?}")),
        path => Doc::load(path),
    }
}

fn numeric_arg(args: &[String], index: usize, flag: &str) -> Result<usize, String> {
    args.get(index)
        .ok_or_else(|| format!("{flag} needs a number"))?
        .parse()
        .map_err(|_| format!("{flag} expects a number"))
}

enum Outcome {
    Continue,
    Quit,
}

fn dispatch(document: &mut Doc, line: &str) -> Result<Outcome, String> {
    if line.is_empty() || line.starts_with("//") {
        return Ok(Outcome::Continue);
    }

    let parts: Vec<&str> = line.split_whitespace().collect();
    let command = parts[0];
    let rest = &parts[1..];

    match command {
        "help" | "?" => print_help(),

        "quit" | "exit" | "q" => {
            if document.dirty && !rest.contains(&"!") {
                return Err(
                    "there are unsaved changes — `save PATH` first, or `quit !` to discard"
                        .to_string(),
                );
            }
            return Ok(Outcome::Quit);
        }

        "show" | "s" => println!("{}", document.render()),
        "check" | "c" => println!("{}", document.report()),

        "new" => {
            let (w, h) = (usize_at(rest, 0, "WIDTH")?, usize_at(rest, 1, "HEIGHT")?);
            *document = Doc::blank(w, h)?;
            println!("New {w}x{h} room.");
            println!("{}", document.render());
        }

        "gen" => {
            let raw = rest.first().ok_or("gen needs easy, normal or hard")?;
            let difficulty = Difficulty::parse(raw)
                .ok_or_else(|| format!("gen expects easy, normal or hard, got {raw:?}"))?;
            let seed = match rest.get(1) {
                Some(s) => s
                    .parse::<u64>()
                    .map_err(|_| format!("seed must be a number, got {s:?}"))?,
                None => 1,
            };
            *document = Doc::generated(difficulty, seed);
            println!("Generated a {} maze from seed {seed}.", difficulty.label());
            println!("{}", document.render());
            println!("{}", document.report());
        }

        "builtin" => {
            let n = usize_at(rest, 0, "LEVEL")?;
            if n == 0 || n > shared::LEVEL_COUNT {
                return Err(format!("builtin takes 1-{}", shared::LEVEL_COUNT));
            }
            *document = Doc::builtin(n - 1);
            println!("Loaded built-in level {n}.");
            println!("{}", document.render());
        }

        "load" => {
            let path = rest.first().ok_or("load needs a file path")?;
            *document = Doc::load(path)?;
            println!("Loaded {path}.");
            println!("{}", document.render());
            println!("{}", document.report());
        }

        "save" => {
            // A bare `save` rewrites whatever was loaded.
            let path = match rest.first() {
                Some(p) => p.to_string(),
                None => document
                    .path
                    .clone()
                    .ok_or("nothing loaded yet — `save PATH` to choose a file")?,
            };
            document.save(&path)?;
            println!("Saved {path}.");
        }

        "export" => {
            let name = rest.first().copied().unwrap_or("LEVEL_X");
            print!("{}", document.export_rust(name)?);
            println!("(paste into shared/src/maze.rs and add it to `maze::level`)");
        }

        "set" => {
            let (x, y) = (usize_at(rest, 0, "X")?, usize_at(rest, 1, "Y")?);
            let ch = char_at(rest, 2)?;
            document.set(x, y, ch)?;
            println!("{}", document.render());
        }

        "rect" => {
            let x1 = usize_at(rest, 0, "X1")?;
            let y1 = usize_at(rest, 1, "Y1")?;
            let x2 = usize_at(rest, 2, "X2")?;
            let y2 = usize_at(rest, 3, "Y2")?;
            let ch = char_at(rest, 4)?;
            let painted = document.rect(x1, y1, x2, y2, ch)?;
            println!("Painted {painted} cells.");
            println!("{}", document.render());
        }

        "fill" => {
            document.fill(char_at(rest, 0)?)?;
            println!("{}", document.render());
        }

        "spawn" => {
            let (x, y) = (usize_at(rest, 0, "X")?, usize_at(rest, 1, "Y")?);
            document.set(x, y, shared::maze::SPAWN_CHAR)?;
            println!("{}", document.render());
        }

        "clearspawns" => {
            let cleared = document.clear_spawns();
            println!("Cleared {cleared} spawn point(s).");
        }

        "border" => {
            let fixed = document.seal_border();
            println!("Sealed {fixed} border cell(s).");
            if fixed > 0 {
                println!("{}", document.render());
            }
        }

        "name" => {
            let name = rest.join(" ");
            if name.is_empty() {
                return Err("name needs some text".to_string());
            }
            document.set_name(&name);
            println!("Name is now {name:?}.");
        }

        "difficulty" => {
            let n = usize_at(rest, 0, "LEVEL")?;
            let n = u8::try_from(n).map_err(|_| "difficulty must fit in 0-255".to_string())?;
            document.set_level(n);
            println!("Difficulty label is now {n}.");
        }

        "undo" | "u" => {
            document.undo()?;
            println!("{}", document.render());
        }

        other => return Err(format!("unknown command {other:?} — try `help`")),
    }

    Ok(Outcome::Continue)
}

fn usize_at(args: &[&str], index: usize, label: &str) -> Result<usize, String> {
    args.get(index)
        .ok_or_else(|| format!("missing {label}"))?
        .parse()
        .map_err(|_| format!("{label} must be a whole number"))
}

fn char_at(args: &[&str], index: usize) -> Result<char, String> {
    let token = args
        .get(index)
        .ok_or("missing the character to paint with")?;
    let mut chars = token.chars();
    match (chars.next(), chars.next()) {
        (Some(ch), None) => Ok(ch),
        _ => Err(format!("expected a single character, got {token:?}")),
    }
}

fn print_help() {
    println!(
        "Commands (coordinates are X across, Y down, both 0-based):

  show                     redraw the grid with rulers
  check                    validate and describe the level

  new W H                  start a blank W x H room
  builtin N                load built-in level N (1-{count})
  gen DIFF [SEED]          generate easy/normal/hard as a starting point
  load PATH                open a level file
  save [PATH]              write a level file (refuses an unplayable level)
  export [CONST_NAME]      print a Rust const to paste into maze.rs

  set X Y CH               paint one cell — CH is '{wall}', '{floor}' or '{spawn}'
  rect X1 Y1 X2 Y2 CH      paint an inclusive rectangle
  fill CH                  paint every cell
  spawn X Y                place a spawn point
  clearspawns              remove every spawn point
  border                   re-seal the outer wall

  name TEXT                set the level's display name
  difficulty N             set the level's difficulty label
  undo                     step back one edit

  quit [!]                 leave; `!` discards unsaved changes
",
        count = shared::LEVEL_COUNT,
        wall = shared::maze::WALL_CHAR,
        floor = shared::maze::FLOOR_CHAR,
        spawn = shared::maze::SPAWN_CHAR,
    );
}

fn print_startup_usage() {
    println!(
        "Maze Wars level editor

Usage: editor [FILE | OPTIONS]

  FILE                 open an existing level file
  --new W H            start a blank W x H room
  --builtin N          start from built-in level N (1-{count})
  --gen DIFF [SEED]    start from a generated easy/normal/hard maze
  --help               show this message

With no arguments, opens a blank 21x21 room. Once inside, type `help`.
",
        count = shared::LEVEL_COUNT
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc() -> Doc {
        Doc::builtin(0)
    }

    fn run(document: &mut Doc, line: &str) -> Result<(), String> {
        dispatch(document, line).map(|_| ())
    }

    #[test]
    fn blank_lines_and_comments_are_ignored() {
        let mut d = doc();
        assert!(run(&mut d, "").is_ok());
        assert!(run(&mut d, "// just a note").is_ok());
    }

    #[test]
    fn unknown_commands_are_reported() {
        let mut d = doc();
        let err = run(&mut d, "explode").unwrap_err();
        assert!(err.contains("unknown command"), "{err}");
    }

    #[test]
    fn painting_commands_edit_the_document() {
        let mut d = doc();
        run(&mut d, "set 1 1 #").unwrap();
        run(&mut d, "rect 2 2 4 4 #").unwrap();
        run(&mut d, "border").unwrap();
        assert!(d.dirty);
    }

    #[test]
    fn missing_or_bad_arguments_are_errors_not_panics() {
        let mut d = doc();
        assert!(run(&mut d, "set").is_err());
        assert!(run(&mut d, "set 1").is_err());
        assert!(run(&mut d, "set 1 1").is_err());
        assert!(run(&mut d, "set x y #").is_err());
        assert!(run(&mut d, "set 1 1 ##").is_err());
        assert!(run(&mut d, "set 1 1 Z").is_err());
        assert!(run(&mut d, "rect 1 1 2").is_err());
        assert!(run(&mut d, "builtin 0").is_err());
        assert!(run(&mut d, "builtin 99").is_err());
        assert!(run(&mut d, "gen sideways").is_err());
        assert!(run(&mut d, "gen easy notanumber").is_err());
        assert!(run(&mut d, "new 1 1").is_err());
        assert!(run(&mut d, "name").is_err());
    }

    #[test]
    fn quitting_guards_unsaved_work() {
        let mut d = doc();
        assert!(matches!(dispatch(&mut d, "quit"), Ok(Outcome::Quit)));

        run(&mut d, "set 1 1 #").unwrap();
        assert!(dispatch(&mut d, "quit").is_err(), "should warn when dirty");
        assert!(matches!(dispatch(&mut d, "quit !"), Ok(Outcome::Quit)));
    }

    #[test]
    fn undo_is_reachable_from_the_repl() {
        let mut d = doc();
        let before = d.to_maze().unwrap().cells;
        run(&mut d, "fill #").unwrap();
        run(&mut d, "undo").unwrap();
        assert_eq!(d.to_maze().unwrap().cells, before);
    }

    #[test]
    fn a_bare_save_needs_a_path_first() {
        let mut d = doc();
        assert!(run(&mut d, "save").is_err());
    }

    #[test]
    fn generating_from_the_repl_produces_a_playable_level() {
        let mut d = doc();
        run(&mut d, "gen hard 12").unwrap();
        assert!(d.report().contains("PLAYABLE"), "{}", d.report());
    }

    #[test]
    fn startup_options_are_honoured() {
        let owned = |args: &[&str]| -> Vec<String> {
            args.iter().map(|s| s.to_string()).collect()
        };
        assert!(open_initial(&owned(&["--builtin", "2"])).is_ok());
        assert!(open_initial(&owned(&["--gen", "easy", "3"])).is_ok());
        assert!(open_initial(&owned(&["--new", "11", "11"])).is_ok());
        assert!(open_initial(&owned(&[])).is_ok());

        assert!(open_initial(&owned(&["--builtin", "0"])).is_err());
        assert!(open_initial(&owned(&["--nope"])).is_err());
        assert!(open_initial(&owned(&["no-such-file.txt"])).is_err());
    }
}
