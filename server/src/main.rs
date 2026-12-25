//! Maze Wars authoritative game server.
//!
//! Usage:
//!   server [BIND_ADDR] [OPTIONS]
//!
//! BIND_ADDR defaults to `0.0.0.0:34254` so the server is reachable from other
//! machines out of the box. You can also set the `BIND_ADDR` environment
//! variable (used by the Docker image).
//!
//! Options:
//!   --level N            Start on built-in level N (1-3). Default 1.
//!   --gen DIFFICULTY     Generate levels instead of using the built-in ones.
//!                        DIFFICULTY is easy, normal or hard.
//!   --seed N             Seed for --gen. Same seed, same levels. Default 1.
//!   --map FILE           Play one maze loaded from a level file.
//!   --bots N             Fill the server with N AI players. Default 0.
//!   --help               Print this and exit.
//!
//! `--level`, `--gen` and `--map` are mutually exclusive; the last one wins.
//! Every option also has a `MAZEWARS_`-prefixed environment variable
//! (`MAZEWARS_BOTS`, `MAZEWARS_GEN`, ...) so the Docker image can be configured
//! without rewriting the command line.

mod bot;
mod game;
mod net;

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

use shared::level_file;
use shared::mazegen::Difficulty;

use game::Game;
use net::Server;

const DEFAULT_BIND: &str = "0.0.0.0:34254";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        print_usage();
        return;
    }

    let shutdown = Arc::new(AtomicBool::new(false));
    if let Err(e) = install_shutdown_handler(Arc::clone(&shutdown)) {
        eprintln!("{e}");
        std::process::exit(1);
    }

    let config = match Config::parse(&args) {
        Ok(config) => config,
        Err(e) => {
            eprintln!("{e}");
            eprintln!("Try `server --help`.");
            std::process::exit(2);
        }
    };

    let game = match config.build_game() {
        Ok(game) => game,
        Err(e) => {
            eprintln!("Could not start: {e}");
            std::process::exit(1);
        }
    };

    println!("Maze Wars server starting on {} ...", config.bind);
    match Server::bind_with(&config.bind, game, config.bots) {
        Ok(mut server) => server.run(&shutdown),
        Err(e) => {
            eprintln!("Failed to bind {}: {e}", config.bind);
            eprintln!("Is another server already using that port?");
            std::process::exit(1);
        }
    }
}

fn install_shutdown_handler(shutdown: Arc<AtomicBool>) -> Result<(), String> {
    ctrlc::set_handler(move || {
        shutdown.store(true, Ordering::SeqCst);
    })
    .map_err(|e| format!("failed to install shutdown handler: {e}"))
}

#[cfg(test)]
mod shutdown_tests {
    use super::*;

    #[test]
    fn shutdown_flag_starts_clear_and_can_be_set() {
        let shutdown = Arc::new(AtomicBool::new(false));
        assert!(!shutdown.load(Ordering::SeqCst));
        shutdown.store(true, Ordering::SeqCst);
        assert!(shutdown.load(Ordering::SeqCst));
    }
}

/// Where the server should get its levels from.
enum Levels {
    /// Built-in level, 0-based index.
    BuiltIn(usize),
    /// Procedurally generated, starting at this difficulty.
    Generated { difficulty: Difficulty, seed: u64 },
    /// A single maze from a level file.
    File(String),
}

struct Config {
    bind: String,
    levels: Levels,
    bots: usize,
}

impl Config {
    fn parse(args: &[String]) -> Result<Config, String> {
        let mut bind: Option<String> = None;
        let mut levels: Option<Levels> = None;
        let mut seed: Option<u64> = None;
        let mut bots: Option<usize> = None;

        let mut i = 0;
        while i < args.len() {
            let arg = args[i].clone();

            match arg.as_str() {
                "--level" => {
                    let raw = flag_value(args, i)?;
                    let n: usize = raw
                        .parse()
                        .map_err(|_| format!("--level expects a number, got {raw:?}"))?;
                    if n == 0 || n > shared::LEVEL_COUNT {
                        return Err(format!(
                            "--level must be between 1 and {}",
                            shared::LEVEL_COUNT
                        ));
                    }
                    levels = Some(Levels::BuiltIn(n - 1));
                    i += 2;
                }
                "--gen" => {
                    let raw = flag_value(args, i)?;
                    let difficulty = Difficulty::parse(&raw).ok_or_else(|| {
                        format!("--gen expects easy, normal or hard, got {raw:?}")
                    })?;
                    levels = Some(Levels::Generated { difficulty, seed: 1 });
                    i += 2;
                }
                "--seed" => {
                    let raw = flag_value(args, i)?;
                    seed = Some(
                        raw.parse()
                            .map_err(|_| format!("--seed expects a number, got {raw:?}"))?,
                    );
                    i += 2;
                }
                "--map" => {
                    levels = Some(Levels::File(flag_value(args, i)?));
                    i += 2;
                }
                "--bots" => {
                    let raw = flag_value(args, i)?;
                    bots = Some(
                        raw.parse()
                            .map_err(|_| format!("--bots expects a number, got {raw:?}"))?,
                    );
                    i += 2;
                }
                other if other.starts_with('-') => {
                    return Err(format!("unknown option {other:?}"));
                }
                other => {
                    if bind.is_some() {
                        return Err(format!("unexpected extra argument {other:?}"));
                    }
                    bind = Some(other.to_string());
                    i += 1;
                }
            }
        }

        // `--seed` may appear before or after `--gen`, so apply it at the end.
        if let (Some(Levels::Generated { seed: slot, .. }), Some(chosen)) = (&mut levels, seed) {
            *slot = chosen;
        }

        Ok(Config {
            bind: bind.or_else(env_bind).unwrap_or_else(|| DEFAULT_BIND.to_string()),
            levels: levels.map(Ok).unwrap_or_else(env_levels)?,
            bots: match bots {
                Some(n) => n,
                None => env_usize("MAZEWARS_BOTS")?.unwrap_or(0),
            },
        })
    }

    fn build_game(&self) -> Result<Game, String> {
        match &self.levels {
            Levels::BuiltIn(index) => Ok(Game::new(*index)),
            Levels::Generated { difficulty, seed } => {
                println!(
                    "Generating {} levels from seed {seed}",
                    difficulty.label()
                );
                Ok(Game::generated(*difficulty, *seed))
            }
            Levels::File(path) => {
                let text = std::fs::read_to_string(path)
                    .map_err(|e| format!("could not read level file {path:?}: {e}"))?;
                let maze = level_file::from_text(&text)
                    .map_err(|e| format!("level file {path:?} is malformed: {e}"))?;
                println!(
                    "Loaded level '{}' ({}x{}) from {path}",
                    maze.name, maze.width, maze.height
                );
                // `Game::custom` validates, so an unplayable map is refused at
                // startup rather than after players have joined.
                Game::custom(maze).map_err(|e| format!("level file {path:?} is unplayable: {e}"))
            }
        }
    }
}

/// A flag's value is always the argument after it. Keeps the "missing value"
/// error in one place.
fn flag_value(args: &[String], flag_index: usize) -> Result<String, String> {
    args.get(flag_index + 1)
        .cloned()
        .ok_or_else(|| format!("{} needs a value", args[flag_index]))
}

/// Resolve the bind address from the `BIND_ADDR` environment variable.
fn env_bind() -> Option<String> {
    let env = std::env::var("BIND_ADDR").ok()?;
    if env.trim().is_empty() {
        None
    } else {
        Some(env)
    }
}

/// Resolve the level source from the environment when no flag was given.
fn env_levels() -> Result<Levels, String> {
    if let Ok(path) = std::env::var("MAZEWARS_MAP") {
        if !path.trim().is_empty() {
            return Ok(Levels::File(path));
        }
    }
    if let Ok(raw) = std::env::var("MAZEWARS_GEN") {
        if !raw.trim().is_empty() {
            let difficulty = Difficulty::parse(&raw)
                .ok_or_else(|| format!("MAZEWARS_GEN expects easy, normal or hard, got {raw:?}"))?;
            let seed = env_u64("MAZEWARS_SEED")?.unwrap_or(1);
            return Ok(Levels::Generated { difficulty, seed });
        }
    }
    let level = env_usize("MAZEWARS_LEVEL")?.unwrap_or(1).clamp(1, shared::LEVEL_COUNT);
    Ok(Levels::BuiltIn(level - 1))
}

fn env_usize(key: &str) -> Result<Option<usize>, String> {
    match std::env::var(key) {
        Ok(raw) if !raw.trim().is_empty() => raw
            .trim()
            .parse()
            .map(Some)
            .map_err(|_| format!("{key} expects a number, got {raw:?}")),
        _ => Ok(None),
    }
}

fn env_u64(key: &str) -> Result<Option<u64>, String> {
    match std::env::var(key) {
        Ok(raw) if !raw.trim().is_empty() => raw
            .trim()
            .parse()
            .map(Some)
            .map_err(|_| format!("{key} expects a number, got {raw:?}")),
        _ => Ok(None),
    }
}

fn print_usage() {
    println!(
        "Maze Wars server

Usage: server [BIND_ADDR] [OPTIONS]

  BIND_ADDR            Address to listen on. Default {DEFAULT_BIND}
                       (or the BIND_ADDR environment variable).

Options:
  --level N            Start on built-in level N (1-{count}). Default 1.
  --gen DIFFICULTY     Generate levels instead: easy, normal or hard.
  --seed N             Seed for --gen. The same seed replays the same
                       levels. Default 1.
  --map FILE           Play one maze loaded from a level file (see the
                       `editor` tool for producing these).
  --bots N             Fill the server with N AI players so the game is
                       playable solo. Default 0.
  --help               Show this message.

Examples:
  server                              # level 1, no bots
  server --level 3 --bots 5           # hardest built-in level, five bots
  server --gen hard --seed 42         # generated levels, reproducible
  server 0.0.0.0:9000 --map arena.txt # custom port and custom map
",
        count = shared::LEVEL_COUNT
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Config, String> {
        let owned: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        Config::parse(&owned)
    }

    #[test]
    fn a_bare_address_still_works() {
        // The original CLI took exactly one positional argument; that must
        // keep working for anyone's existing scripts and the Docker image.
        let config = parse(&["1.2.3.4:9000"]).unwrap();
        assert_eq!(config.bind, "1.2.3.4:9000");
        assert!(matches!(config.levels, Levels::BuiltIn(0)));
        assert_eq!(config.bots, 0);
    }

    #[test]
    fn options_parse_in_any_order() {
        let config = parse(&["--bots", "5", "0.0.0.0:1", "--level", "3"]).unwrap();
        assert_eq!(config.bind, "0.0.0.0:1");
        assert_eq!(config.bots, 5);
        assert!(matches!(config.levels, Levels::BuiltIn(2)));
    }

    #[test]
    fn seed_applies_to_gen_whichever_comes_first() {
        for args in [
            vec!["--gen", "hard", "--seed", "99"],
            vec!["--seed", "99", "--gen", "hard"],
        ] {
            let config = parse(&args).unwrap();
            match config.levels {
                Levels::Generated { difficulty, seed } => {
                    assert_eq!(difficulty, Difficulty::Hard);
                    assert_eq!(seed, 99);
                }
                _ => panic!("expected generated levels for {args:?}"),
            }
        }
    }

    #[test]
    fn bad_input_is_rejected_with_a_message() {
        assert!(parse(&["--level", "0"]).is_err());
        assert!(parse(&["--level", "99"]).is_err());
        assert!(parse(&["--level"]).is_err());
        assert!(parse(&["--gen", "impossible"]).is_err());
        assert!(parse(&["--bots", "many"]).is_err());
        assert!(parse(&["--wat"]).is_err());
        assert!(parse(&["addr1", "addr2"]).is_err());
    }

    #[test]
    fn built_in_levels_all_start() {
        for n in 1..=shared::LEVEL_COUNT {
            let config = parse(&["--level", &n.to_string()]).unwrap();
            assert!(config.build_game().is_ok(), "level {n} should start");
        }
    }

    #[test]
    fn a_missing_map_file_is_an_error_not_a_panic() {
        let config = parse(&["--map", "definitely-not-a-real-file.txt"]).unwrap();
        assert!(config.build_game().is_err());
    }
}
