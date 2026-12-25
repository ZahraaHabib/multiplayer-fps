//! UDP networking layer.
//!
//! Runs a single authoritative loop on a fixed tick. A background thread reads
//! datagrams off the socket into a channel so the game loop never blocks on
//! the network. Each tick we drain pending packets, step the simulation, and
//! broadcast a state snapshot to every connected client.

use std::collections::HashMap;
use std::net::{SocketAddr, UdpSocket};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver},
};
use std::thread;
use std::time::{Duration, Instant};

use shared::protocol::{
    decode, encode, ClientMessage, PlayerId, ServerMessage,
};
use shared::{CLIENT_TIMEOUT_SECS, MAX_PLAYERS, TICK_RATE};

use crate::bot::BotController;
use crate::game::Game;

/// Max datagram we will accept. State snapshots are the biggest packets and
/// stay well under this for 32 players.
const RECV_BUFFER: usize = 4096;

pub struct Server {
    socket: UdpSocket,
    game: Game,
    /// Drives the AI players, if any were requested.
    bots: BotController,
    /// Maps a client's address to its player id.
    addr_to_id: HashMap<SocketAddr, PlayerId>,
    rx: Receiver<(SocketAddr, Vec<u8>)>,
    start: Instant,
}

impl Server {
    /// Bind the server socket and spawn the receiver thread, running a
    /// caller-supplied game (built-in level, generated, or loaded from a file)
    /// and optionally filling it with AI players.
    pub fn bind_with(addr: &str, mut game: Game, bot_count: usize) -> std::io::Result<Server> {
        let socket = UdpSocket::bind(addr)?;
        // The read thread owns a clone; the game loop keeps the original for sends.
        let read_socket = socket.try_clone()?;

        let (tx, rx) = mpsc::channel::<(SocketAddr, Vec<u8>)>();
        thread::Builder::new()
            .name("udp-recv".into())
            .spawn(move || {
                let mut buf = [0u8; RECV_BUFFER];
                let mut saw_connreset = false;
                loop {
                    match read_socket.recv_from(&mut buf) {
                        Ok((n, src)) => {
                            // Copy just the received bytes and hand off to the loop.
                            if tx.send((src, buf[..n].to_vec())).is_err() {
                                break; // Game loop gone; stop reading.
                            }
                        }
                        Err(e) => {
                            // Windows may report WSAECONNRESET (10054) repeatedly for UDP
                            // when a client process disappears abruptly.
                            if e.raw_os_error() == Some(10054) {
                                if !saw_connreset {
                                    eprintln!(
                                        "recv warning: client closed abruptly (os error 10054); suppressing repeats"
                                    );
                                    saw_connreset = true;
                                }
                                continue;
                            }
                            eprintln!("recv error: {e}");
                        }
                    }
                }
            })?;

        // Bots need to exist before the first tick so a solo player finds the
        // arena already populated rather than empty for a moment.
        let mut bots = BotController::new(0xB07);
        if bot_count > 0 {
            let cap = MAX_PLAYERS.saturating_sub(1).min(bot_count);
            // Always leave at least one slot for a human.
            bots.spawn(&mut game, cap, Instant::now());
        }

        Ok(Server {
            socket,
            game,
            bots,
            addr_to_id: HashMap::new(),
            rx,
            start: Instant::now(),
        })
    }

    /// Run the fixed-tick game loop until the process is interrupted.
    pub fn run(&mut self, shutdown: &AtomicBool) -> ! {
        let tick_dt = 1.0 / TICK_RATE as f32;
        let tick_period = Duration::from_secs_f32(tick_dt);
        let mut next_tick = Instant::now();

        println!(
            "Server ready: tick rate {} Hz, level '{}' {}x{} ({} spawns), capacity {} players{}",
            TICK_RATE,
            self.game.maze.name,
            self.game.maze.width,
            self.game.maze.height,
            self.game.maze.spawns.len(),
            MAX_PLAYERS,
            if self.bots.is_empty() {
                String::new()
            } else {
                format!(", {} AI players", self.bots.len())
            }
        );

        loop {
            if should_shutdown(shutdown) {
                println!("Shutting down server.");
                std::process::exit(0);
            }

            let now = Instant::now();

            // 1. Process everything the receiver thread has queued.
            self.drain_packets(now);

            // 2. Drop clients we haven't heard from in a while.
            self.check_timeouts(now);

            // 3. Let the AI submit its inputs. This runs through the same
            //    `set_input` path as a real client, so bots get no privileges
            //    over the humans they are playing against.
            self.bots.update(&mut self.game, tick_dt);

            // 4. Advance the authoritative simulation.
            self.game.update(tick_dt);

            // 5. Broadcast the new world state.
            self.broadcast_state();

            // 6. Sleep until the next tick boundary (fixed timestep).
            next_tick += tick_period;
            let after = Instant::now();
            if next_tick > after {
                thread::sleep(next_tick - after);
            } else {
                // We fell behind; resync to now to avoid a catch-up spiral.
                next_tick = after;
            }
        }
    }

    fn drain_packets(&mut self, now: Instant) {
        while let Ok((src, bytes)) = self.rx.try_recv() {
            let Some(msg) = decode::<ClientMessage>(&bytes) else {
                continue; // Ignore garbage / malformed datagrams.
            };
            self.handle_message(src, msg, now);
        }
    }

    fn handle_message(&mut self, src: SocketAddr, msg: ClientMessage, now: Instant) {
        match msg {
            ClientMessage::Connect { name } => self.handle_connect(src, name, now),
            ClientMessage::Input { seq, input } => {
                if let Some(&id) = self.addr_to_id.get(&src) {
                    self.touch(id, now);
                    self.game.set_input(id, seq, input);
                }
            }
            ClientMessage::Ping { client_time_ms } => {
                if let Some(&id) = self.addr_to_id.get(&src) {
                    self.touch(id, now);
                }
                // Reply even to unknown addresses so a client can probe latency.
                self.send_to(src, &ServerMessage::Pong { client_time_ms });
            }
            ClientMessage::Disconnect => {
                if let Some(id) = self.addr_to_id.remove(&src) {
                    self.game.remove_player(id);
                    println!("Player {id} disconnected from {src}");
                }
            }
        }
    }

    fn handle_connect(&mut self, src: SocketAddr, name: String, now: Instant) {
        // Re-sending Connect from an already-connected address is idempotent:
        // just re-acknowledge so a lost ack can be recovered.
        if let Some(&id) = self.addr_to_id.get(&src) {
            self.touch(id, now);
            self.send_ack(src, id);
            return;
        }

        if self.game.players.len() >= MAX_PLAYERS {
            // A human always outranks a bot for the last slot: bots exist to
            // fill an empty server, not to lock people out of a full one.
            match self.take_bot_slot() {
                Some(id) => println!("Freed AI slot {id} for an incoming player"),
                None => {
                    self.send_to(
                        src,
                        &ServerMessage::ConnectDenied {
                            reason: "server is full".into(),
                        },
                    );
                    return;
                }
            }
        }

        let clean = sanitize_name(&name);
        let existing_names: Vec<String> = self.game.players.values().map(|p| p.name.clone()).collect();
        let display_name = make_unique_name(&clean, &existing_names);
        let id = self.game.add_player(display_name.clone(), src, now);
        self.addr_to_id.insert(src, id);
        println!("Player {id} '{display_name}' connected from {src}");
        self.send_ack(src, id);
    }

    /// Remove one bot to make room, returning the id freed. `None` when there
    /// are no bots to evict. The controller notices the missing player on its
    /// next tick and stops driving it.
    fn take_bot_slot(&mut self) -> Option<PlayerId> {
        let id = self
            .game
            .players
            .values()
            .filter(|p| p.is_bot)
            .map(|p| p.id)
            // Highest id first: evict the most recently added bot.
            .max()?;
        self.game.remove_player(id);
        Some(id)
    }

    fn send_ack(&self, src: SocketAddr, id: PlayerId) {
        let ack = ServerMessage::ConnectAck {
            player_id: id,
            maze: self.game.maze.clone(),
            tick_rate: TICK_RATE,
        };
        self.send_to(src, &ack);
    }

    fn touch(&mut self, id: PlayerId, now: Instant) {
        if let Some(p) = self.game.players.get_mut(&id) {
            p.last_seen = now;
        }
    }

    fn check_timeouts(&mut self, now: Instant) {
        let mut dropped = Vec::new();
        for p in self.game.players.values() {
            // Bots have no socket to go quiet on, so the timeout does not
            // apply to them — without this they would all be dropped ten
            // seconds into every match.
            if p.is_bot {
                continue;
            }
            if now.duration_since(p.last_seen).as_secs_f32() > CLIENT_TIMEOUT_SECS {
                dropped.push((p.id, p.addr));
            }
        }
        for (id, addr) in dropped {
            self.addr_to_id.remove(&addr);
            self.game.remove_player(id);
            println!("Player {id} timed out ({addr})");
        }
    }

    fn broadcast_state(&mut self) {
        let players = self.game.snapshot();
        let events = self.game.take_events();
        if self.addr_to_id.is_empty() {
            return; // Nobody to talk to; skip serialization work.
        }

        let update = ServerMessage::StateUpdate {
            tick: self.game.tick,
            players,
            events,
        };
        let payload = encode(&update);

        // Snapshot addresses first to avoid borrowing self while sending.
        let addrs: Vec<SocketAddr> = self.addr_to_id.keys().copied().collect();
        for addr in addrs {
            let _ = self.socket.send_to(&payload, addr);
        }
    }

    fn send_to(&self, addr: SocketAddr, msg: &ServerMessage) {
        let payload = encode(msg);
        let _ = self.socket.send_to(&payload, addr);
    }

    /// Seconds since the server started (handy for debugging/telemetry).
    #[allow(dead_code)]
    pub fn uptime(&self) -> f32 {
        self.start.elapsed().as_secs_f32()
    }
}

fn should_shutdown(shutdown: &AtomicBool) -> bool {
    shutdown.load(Ordering::SeqCst)
}

/// Trim, cap length, and drop control characters from a client-supplied name.
fn sanitize_name(name: &str) -> String {
    let cleaned: String = name
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(24)
        .collect();
    if cleaned.is_empty() {
        "player".to_string()
    } else {
        cleaned
    }
}

fn make_unique_name(base_name: &str, existing_names: &[String]) -> String {
    let mut candidate = base_name.to_string();
    let mut suffix = 2;
    while existing_names.iter().any(|name| name == &candidate) {
        candidate = format!("{base_name} #{suffix}");
        suffix += 1;
    }
    candidate
}

#[cfg(test)]
mod tests {
    use super::{make_unique_name, sanitize_name};

    #[test]
    fn blank_names_fallback_to_player() {
        assert_eq!(sanitize_name("   "), "player");
    }

    #[test]
    fn duplicate_names_get_suffixes() {
        assert_eq!(make_unique_name("player", &[]), "player");
        assert_eq!(make_unique_name("player", &["player".to_string()]), "player #2");
        assert_eq!(
            make_unique_name("meme", &["meme".to_string(), "meme #2".to_string()]),
            "meme #3"
        );
    }
}
