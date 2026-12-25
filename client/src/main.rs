//! Maze Wars client — raycasting renderer, HUD and input (Person B).
//!
//! ```text
//! main.rs        startup flow (terminal + window), app state machine
//! audio.rs       positional sound (weapon fire, footsteps)
//! net.rs         UDP client, snapshots, interpolation, ping, kill feed
//! render.rs      raycaster: walls, player billboards, weapon
//! hud.rs         minimap, FPS, vitals, scoreboard, overlays
//! input.rs       keyboard/mouse sampling, weapon model, prediction
//! connect_ui.rs  graphical connect screen (bonus)
//! config.rs      remembered servers and aliases
//! util.rs        shared math/clock helpers
//! ```

mod audio;
mod config;
mod connect_ui;
mod hud;
mod input;
mod net;
mod render;
mod ui_text;
mod util;

use std::io::{self, Write};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::OnceLock;
use std::thread;

use macroquad::prelude::*;

use audio::{Listener, SoundBank};
use config::HostHistory;
use connect_ui::{draw_connect_screen, ConnectForm};
use hud::HudState;
use input::{gather_input, Controls};
use net::{ClientNet, LinkState};
use render::{Quality, VisualAssets};
use util::normalize_addr;

const WINDOW_W: i32 = 1280;
const WINDOW_H: i32 = 720;

/// The port the server binds by default, used when the player types a bare IP.
pub const DEFAULT_PORT: u16 = 34254;
const DEFAULT_SERVER: &str = "127.0.0.1:34254";
const DEFAULT_NAME: &str = "player";
pub const MAX_NAME_CHARS: usize = 24;

/// What the startup flow decided, resolved before the window opens.
#[derive(Clone)]
struct Startup {
    server: String,
    name: String,
    /// True when we already know where to go and should connect immediately.
    auto_connect: bool,
}

static STARTUP: OnceLock<Startup> = OnceLock::new();

// ---------------------------------------------------------------------------
// Startup flow
// ---------------------------------------------------------------------------

/// Ask for the server and username on the terminal, as the spec's startup flow
/// describes:
///
/// ```text
/// Enter IP Address: 127.0.0.1
/// Enter Username: player1
/// Starting...
/// ```
///
/// Returns `None` when there is no usable terminal (double-clicked from a file
/// manager, stdin redirected from an empty pipe) so the caller can fall back to
/// the graphical connect screen instead of hanging on a prompt nobody sees.
fn prompt_startup(history: &HostHistory, default_server: &str) -> Option<(String, String)> {
    println!();
    println!("Maze Wars — client");

    if !history.entries.is_empty() {
        println!("Saved servers (enter a number or alias):");
        for (i, entry) in history.entries.iter().enumerate() {
            println!("  [{}] {} as {}", i + 1, entry.label(), entry.name);
        }
    }

    println!();
    let typed_server = prompt_line("Server address: ")?;
    let server = if typed_server.is_empty() {
        default_server.to_string()
    } else {
        // Accept a saved alias or list number as well as a literal address.
        history
            .resolve(&typed_server)
            .unwrap_or_else(|| normalize_addr(&typed_server))
    };

    let mut typed_name = prompt_line("Username: ")?;
    loop {
        if typed_name.trim().is_empty() {
            println!("Username cannot be empty. Please try again.");
        } else if typed_name.chars().count() > MAX_NAME_CHARS {
            println!(
                "Username is too long. Please use {MAX_NAME_CHARS} characters or fewer."
            );
        } else {
            break;
        }
        typed_name = prompt_line("Username: ")?;
    }
    let name = typed_name;

    Some((server, name))
}

fn prompt_line(prompt: &str) -> Option<String> {
    print!("{prompt}");
    io::stdout().flush().ok()?;
    let mut line = String::new();
    match io::stdin().read_line(&mut line) {
        Ok(0) => None, // EOF — nothing is driving this terminal.
        Ok(_) => Some(line.trim().to_string()),
        Err(_) => None,
    }
}

fn resolve_startup() -> Startup {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let force_gui = args.iter().any(|a| a == "--gui" || a == "-g");
    let positional: Vec<&str> = args
        .iter()
        .filter(|a| !a.starts_with('-'))
        .map(String::as_str)
        .collect();

    let history = HostHistory::load();
    let last = history.entries.first();
    let default_server = last
        .map(|e| e.addr.clone())
        .unwrap_or_else(|| DEFAULT_SERVER.to_string());
    let default_name = last
        .map(|e| e.name.clone())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| DEFAULT_NAME.to_string());

    // `client <ip[:port]> <name>` skips the questions entirely — handy for
    // launching several clients from a script.
    if !force_gui && positional.len() >= 2 {
        let server = history
            .resolve(positional[0])
            .unwrap_or_else(|| normalize_addr(positional[0]));
        println!("Starting...");
        return Startup {
            server,
            name: positional[1].to_string(),
            auto_connect: true,
        };
    }

    if force_gui {
        return Startup {
            server: default_server,
            name: default_name,
            auto_connect: false,
        };
    }

    match prompt_startup(&history, &default_server) {
        Some((server, name)) => {
            println!("Starting...");
            Startup {
                server,
                name,
                auto_connect: true,
            }
        }
        None => Startup {
            server: default_server,
            name: default_name,
            auto_connect: false,
        },
    }
}

// ---------------------------------------------------------------------------
// App state machine
// ---------------------------------------------------------------------------

enum AppMode {
    Connect {
        form: ConnectForm,
        /// A connection attempt running on a worker thread. `ClientNet::connect`
        /// blocks for up to 8 s retrying, which would freeze the window if we
        /// did it inline.
        pending: Option<Receiver<Result<ClientNet, String>>>,
    },
    Playing {
        net: ClientNet,
        controls: Controls,
        hud: HudState,
        quality: Quality,
        /// Last `ClientNet::world_epoch` we reacted to, so a level change can
        /// invalidate anything derived from the old maze exactly once.
        seen_epoch: u64,
    },
}

fn spawn_connect(server: &str, name: &str) -> Receiver<Result<ClientNet, String>> {
    let (tx, rx) = mpsc::channel();
    let server = server.to_string();
    let name = name.to_string();
    thread::spawn(move || {
        let _ = tx.send(ClientNet::connect(&server, &name));
    });
    rx
}

fn window_conf() -> Conf {
    // `#[macroquad::main]` calls this *before* creating the window, which is
    // exactly where the terminal hand-shake belongs: the player answers the
    // prompts, sees "Starting...", and only then does the game view appear.
    let _ = STARTUP.set(resolve_startup());

    Conf {
        window_title: "Maze Wars Client".to_string(),
        window_width: WINDOW_W,
        window_height: WINDOW_H,
        window_resizable: true,
        ..Default::default()
    }
}

#[macroquad::main(window_conf)]
async fn main() {
    let startup = STARTUP.get().cloned().unwrap_or(Startup {
        server: DEFAULT_SERVER.to_string(),
        name: DEFAULT_NAME.to_string(),
        auto_connect: false,
    });

    let assets = VisualAssets::new();
    let mut sounds = SoundBank::load();
    let mut mode = initial_mode(&startup);

    loop {
        // Clamp so a hitch (window drag, breakpoint) cannot teleport the
        // prediction or the interpolation clock across the maze.
        let dt = get_frame_time().clamp(0.0, 0.05);
        let mut next_mode = None;
        let mut quit = false;

        match &mut mode {
            AppMode::Connect { form, pending } => {
                let connecting = pending.is_some();

                if connecting && is_key_pressed(KeyCode::Escape) {
                    *pending = None; // Detach; the worker exits on its own.
                    form.status = "Cancelled".to_string();
                } else if !connecting && is_key_pressed(KeyCode::Escape) {
                    quit = true;
                }

                if let Some((addr, name)) = form.update(pending.is_some()) {
                    *pending = Some(spawn_connect(&addr, &name));
                }

                if let Some(rx) = pending {
                    match rx.try_recv() {
                        Ok(Ok(net)) => {
                            form.remember_success(&net.server_addr, &net.my_name);
                            next_mode = Some(start_playing(net));
                        }
                        Ok(Err(err)) => {
                            form.status = format!("Connect failed: {err}");
                            *pending = None;
                        }
                        Err(TryRecvError::Empty) => {}
                        Err(TryRecvError::Disconnected) => {
                            form.status = "Connect worker exited unexpectedly".to_string();
                            *pending = None;
                        }
                    }
                }

                clear_background(Color::from_rgba(9, 9, 12, 255));
                draw_connect_screen(form, pending.is_some());
            }

            AppMode::Playing {
                net,
                controls,
                hud,
                quality,
                seen_epoch,
            } => {
                quality.update(dt);

                match handle_playing_keys(net, controls, hud) {
                    PlayAction::None => {}
                    PlayAction::Quit => quit = true,
                    PlayAction::Disconnect => {
                        net.disconnect();
                        next_mode = Some(connect_mode("Disconnected."));
                    }
                }

                // A level change swaps the world under us: everyone teleports
                // into a different maze, so the predicted pose is meaningless
                // and must be re-seeded from the next snapshot.
                if net.world_epoch != *seen_epoch {
                    *seen_epoch = net.world_epoch;
                    controls.predictor.reset();
                }

                let alive = net.my_state().map(|p| p.alive).unwrap_or(false);
                let paused = hud.paused;
                let input = gather_input(controls, dt, alive, paused);

                // `shoot` is only set when the weapon actually spent a round,
                // so this never fires on a click the cooldown swallowed.
                if input.shoot {
                    sounds.play_own_shot().await;
                }

                controls
                    .predictor
                    .integrate(input, dt, &net.maze, alive);
                net.send_input(input);
                net.poll_updates();
                net.advance_frame(dt);

                // After the snapshot, so this frame's gunfire is heard on the
                // frame it arrives, and from the pose we are about to draw.
                if let Some(listener) = listener_pose(net, controls) {
                    sounds.update(net, listener).await;
                }

                if net.kicked.is_some() {
                    let reason = net.kicked.clone().unwrap_or_default();
                    next_mode = Some(connect_mode(&format!("Kicked by server: {reason}")));
                } else if net.link_state() == LinkState::Lost {
                    next_mode = Some(connect_mode(&format!(
                        "Lost connection to {}",
                        net.server_addr
                    )));
                }

                clear_background(Color::from_rgba(9, 9, 12, 255));
                draw_playing(&assets, net, controls, hud, quality, dt);
            }
        }

        if quit {
            if let AppMode::Playing { net, .. } = &mode {
                net.disconnect();
            }
            break;
        }
        if let Some(m) = next_mode {
            // Always hand the cursor back when leaving the game view.
            if let AppMode::Playing { controls, .. } = &mut mode {
                controls.mouse.set_grabbed(false);
            }
            mode = m;
        }

        next_frame().await;
    }
}

/// Where the local player's ears are: the same predicted pose the camera is
/// drawn from, so sound and picture cannot disagree about which way is forward.
/// `None` until the first snapshot tells us where we are.
fn listener_pose(net: &ClientNet, controls: &Controls) -> Option<Listener> {
    let me = net.my_state()?;
    let (pos, angle) = controls.predictor.render_pose(me.pos, me.angle);
    Some(Listener { pos, angle })
}

fn initial_mode(startup: &Startup) -> AppMode {
    let history = HostHistory::load();
    let mut form = ConnectForm::new(startup.server.clone(), startup.name.clone(), history);
    let pending = if startup.auto_connect {
        form.status = format!("Starting... connecting to {}", startup.server);
        Some(spawn_connect(&startup.server, &startup.name))
    } else {
        None
    };
    AppMode::Connect { form, pending }
}

/// Back to the connect screen, re-reading the saved server list from disk so it
/// reflects the session that just ended.
fn connect_mode(status: &str) -> AppMode {
    let history = HostHistory::load();
    let server = history
        .entries
        .first()
        .map(|e| e.addr.clone())
        .unwrap_or_else(|| DEFAULT_SERVER.to_string());
    let name = history
        .entries
        .first()
        .map(|e| e.name.clone())
        .unwrap_or_else(|| DEFAULT_NAME.to_string());

    let mut form = ConnectForm::new(server, name, history);
    form.status = status.to_string();
    AppMode::Connect {
        form,
        pending: None,
    }
}

fn start_playing(net: ClientNet) -> AppMode {
    let mut controls = Controls::new();
    controls.mouse.set_grabbed(true);
    AppMode::Playing {
        net,
        controls,
        hud: HudState::new(),
        quality: Quality::new(),
        seen_epoch: 0,
    }
}

enum PlayAction {
    None,
    Disconnect,
    Quit,
}

fn handle_playing_keys(net: &mut ClientNet, controls: &mut Controls, hud: &mut HudState) -> PlayAction {
    if hud.paused {
        if is_key_pressed(KeyCode::Escape) || is_key_pressed(KeyCode::Enter) {
            hud.paused = false;
            controls.mouse.set_grabbed(true);
        } else if is_key_pressed(KeyCode::D) {
            return PlayAction::Disconnect;
        } else if is_key_pressed(KeyCode::Q) {
            return PlayAction::Quit;
        }
        return PlayAction::None;
    }

    if is_key_pressed(KeyCode::Escape) {
        hud.paused = true;
        controls.mouse.set_grabbed(false);
        return PlayAction::None;
    }

    // Clicking back into the viewport recaptures the cursor.
    if !controls.mouse.grabbed && is_mouse_button_pressed(MouseButton::Left) {
        controls.mouse.set_grabbed(true);
    }
    if is_key_pressed(KeyCode::M) {
        hud.minimap = hud.minimap.next();
    }
    if is_key_pressed(KeyCode::P) {
        controls.predictor.toggle();
        net.status = if controls.predictor.enabled {
            "Client prediction enabled".to_string()
        } else {
            "Client prediction disabled".to_string()
        };
    }
    hud.show_scoreboard = is_key_down(KeyCode::Tab);

    PlayAction::None
}

fn draw_playing(
    assets: &VisualAssets,
    net: &ClientNet,
    controls: &mut Controls,
    hud: &HudState,
    quality: &Quality,
    dt: f32,
) {
    let Some(me_auth) = net.my_state().cloned() else {
        hud::draw_center_message("Waiting for first state update...", 32.0, WHITE);
        hud::draw_fps(quality);
        return;
    };

    controls
        .predictor
        .reconcile(me_auth.pos, me_auth.angle, dt);
    let (pos, angle) = controls.predictor.render_pose(me_auth.pos, me_auth.angle);
    let mut me = me_auth.clone();
    me.pos = pos;
    me.angle = angle;

    render::draw_world(assets, quality, net, &me, &controls.weapon);
    hud::draw_damage_flash(net);
    hud::draw_crosshair(&controls.weapon);
    hud::draw_minimap(net, &me, hud.minimap);
    hud::draw_kill_feed(net);
    hud::draw_vitals(net, &me, controls);
    hud::draw_fps(quality);

    if !me_auth.alive {
        hud::draw_center_message("RESPAWNING...", 56.0, Color::from_rgba(255, 210, 130, 255));
    }
    if net.link_state() != LinkState::Live {
        hud::draw_center_message(
            "Connection unstable — waiting for the server",
            28.0,
            Color::from_rgba(255, 150, 150, 255),
        );
    }
    if let Some(text) = net.win_banner() {
        hud::draw_winner_banner(text);
    }
    if hud.show_scoreboard {
        hud::draw_scoreboard(net);
    }
    if hud.paused {
        hud::draw_pause_menu(net);
    }
}
