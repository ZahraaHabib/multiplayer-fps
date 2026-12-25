//! Client half of the UDP protocol.
//!
//! Owns the socket, the last authoritative snapshot, and everything derived
//! from it that the renderer and HUD need: interpolation tracks for remote
//! players, round-trip time, packet-loss estimate and the kill feed.
//!
//! # Timing model
//!
//! The server ticks at a fixed rate and broadcasts one `StateUpdate` per tick.
//! We do *not* render the newest snapshot directly — that would snap remote
//! players from tick to tick. Instead we keep a local **render clock** measured
//! in server ticks, advance it with wall-clock time, and render everyone one
//! tick in the past ([`INTERP_BACK_TICKS`]). That leaves exactly one snapshot
//! in hand ahead of the render position, which is what we interpolate towards.

use std::collections::{HashMap, HashSet};
use std::io;
use std::net::UdpSocket;
use std::time::{Duration, Instant};

use shared::math::Vec2;
use shared::maze::{self, Maze};
use shared::protocol::{
    decode, encode, ClientMessage, GameEvent, PlayerId, PlayerInput, PlayerState, ServerMessage,
};

use crate::util::{normalize_angle, shortest_angle_diff, smooth_factor, unix_ms};

/// How long to keep re-sending `Connect` before giving up.
const CONNECT_TIMEOUT_SECS: u64 = 8;
const CONNECT_RESEND_MS: u64 = 250;

/// How far behind the newest snapshot we render remote players, in server
/// ticks. One tick is the minimum that always leaves a `prev`/`next` pair to
/// interpolate between; at 60 Hz that is ~17 ms of added latency.
const INTERP_BACK_TICKS: f64 = 1.0;
/// If the render clock drifts further than this from the newest snapshot
/// (a long stall, or the process was suspended) snap instead of easing.
const MAX_CLOCK_DRIFT_TICKS: f64 = 8.0;
/// How far past `next` we allow extrapolation when an update is late, before
/// freezing. Keeps a dropped packet from stuttering without letting a
/// disconnected player slide through the maze.
const MAX_EXTRAPOLATION: f32 = 1.3;

/// No snapshot for this long and the connection is shown as stale.
const STALE_AFTER_SECS: f32 = 1.0;
/// No snapshot for this long and we consider the session dead.
const LOST_AFTER_SECS: f32 = 5.0;

/// Kill-feed lines older than this fade out and are dropped.
const FEED_TTL_SECS: f32 = 6.0;
const FEED_MAX_LINES: usize = 6;
const WIN_BANNER_SECS: f32 = 3.0;

/// Two consecutive snapshots for one remote player, plus the ticks they were
/// sampled at, so we can interpolate between them on the render clock.
#[derive(Clone, Copy)]
struct RemoteTrack {
    prev_pos: Vec2,
    prev_angle: f32,
    prev_tick: u64,
    next_pos: Vec2,
    next_angle: f32,
    next_tick: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum FeedKind {
    /// Something involving the local player (highlighted).
    Personal,
    Kill,
    Join,
    Level,
}

pub struct FeedEntry {
    pub text: String,
    pub kind: FeedKind,
    born: Instant,
}

impl FeedEntry {
    /// 1.0 when fresh, 0.0 once expired — used to fade the line out.
    pub fn opacity(&self) -> f32 {
        let age = self.born.elapsed().as_secs_f32();
        ((FEED_TTL_SECS - age) / 1.5).clamp(0.0, 1.0)
    }
}

/// A gunshot somebody else fired, waiting to be turned into a positioned sound.
/// Drained once per frame by the audio system.
#[derive(Clone, Copy)]
pub struct ShotHeard {
    pub shooter: PlayerId,
    /// Where the muzzle was, which is where the sound comes from.
    pub pos: Vec2,
    /// True when this very shot is the one that damaged us. A bullet that
    /// reached us had a clear line, so the cue is played unmuffled and louder —
    /// being shot in the back should be unmistakable.
    pub hit_me: bool,
}

/// Never let unheard shots pile up without bound if a frame is somehow skipped.
const MAX_PENDING_SHOTS: usize = 24;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LinkState {
    Live,
    Stale,
    Lost,
}

pub struct ClientNet {
    socket: UdpSocket,
    /// Kept so the HUD can show it and so we can reconnect without re-asking.
    pub server_addr: String,
    pub my_id: PlayerId,
    pub my_name: String,
    seq: u32,
    pub tick_rate: u32,
    pub last_tick: u64,

    /// Frames merged since the last packet went out (see [`Self::send_input`]).
    pending: PlayerInput,
    /// Rotation banked over those frames, in intent × seconds.
    pending_turn: f32,
    pending_dt: f32,
    send_timer: f32,

    pub maze: Maze,
    pub players: Vec<PlayerState>,
    remote_tracks: HashMap<PlayerId, RemoteTrack>,

    /// Local render position on the server's tick timeline (see module docs).
    render_clock: f64,
    clock_started: bool,

    pub status: String,
    pub ping_ms: u64,
    last_ping_sent: Instant,
    /// Timestamp of the ping we are waiting on, matched against the Pong echo.
    ping_inflight: Option<u64>,

    pub last_update_at: Instant,
    pub updates_seen: u64,
    pub ticks_missed: u64,

    pub feed: Vec<FeedEntry>,
    /// Shots fired by *other* players since the last audio update.
    pub shots_heard: Vec<ShotHeard>,
    /// Bumped whenever the world is replaced (level change / re-ack) so the
    /// rest of the client can drop anything derived from the old maze.
    pub world_epoch: u64,
    /// Health seen in the previous snapshot, for the damage flash.
    last_health: u8,
    pub damage_flash: f32,
    win_banner: Option<String>,
    win_banner_timer: f32,
    pub kicked: Option<String>,
}

impl ClientNet {
    /// Block until the server acknowledges us or we time out.
    ///
    /// `Connect` is re-sent every [`CONNECT_RESEND_MS`] because the very first
    /// packet of a session is the one most likely to be dropped and there is
    /// nothing else in flight to piggyback a retry on. Both `Connect` and
    /// `ConnectAck` are idempotent server-side, so duplicates are harmless.
    pub fn connect(server_addr: &str, name: &str) -> Result<Self, String> {
        let socket = UdpSocket::bind("0.0.0.0:0").map_err(|e| format!("bind failed: {e}"))?;
        socket
            .connect(server_addr)
            .map_err(|e| format!("connect to {server_addr} failed: {e}"))?;
        socket
            .set_read_timeout(Some(Duration::from_millis(200)))
            .map_err(|e| format!("set_read_timeout failed: {e}"))?;

        let connect_msg = encode(&ClientMessage::Connect {
            name: name.to_string(),
        });
        let mut buf = [0u8; 4096];
        let deadline = Instant::now() + Duration::from_secs(CONNECT_TIMEOUT_SECS);
        let mut last_send = Instant::now() - Duration::from_millis(CONNECT_RESEND_MS);

        while Instant::now() < deadline {
            if last_send.elapsed() >= Duration::from_millis(CONNECT_RESEND_MS) {
                let _ = socket.send(&connect_msg);
                last_send = Instant::now();
            }

            match socket.recv(&mut buf) {
                Ok(n) => {
                    if let Some(msg) = decode::<ServerMessage>(&buf[..n]) {
                        match msg {
                            ServerMessage::ConnectAck {
                                player_id,
                                maze,
                                tick_rate,
                            } => {
                                socket
                                    .set_nonblocking(true)
                                    .map_err(|e| format!("set_nonblocking failed: {e}"))?;
                                let now = Instant::now();
                                return Ok(Self {
                                    socket,
                                    server_addr: server_addr.to_string(),
                                    my_id: player_id,
                                    my_name: name.to_string(),
                                    seq: 0,
                                    // A server advertising 0 Hz would divide by
                                    // zero in the render clock.
                                    tick_rate: tick_rate.max(1),
                                    last_tick: 0,
                                    pending: PlayerInput::default(),
                                    pending_turn: 0.0,
                                    pending_dt: 0.0,
                                    send_timer: 0.0,
                                    maze,
                                    players: Vec::new(),
                                    remote_tracks: HashMap::new(),
                                    render_clock: 0.0,
                                    clock_started: false,
                                    status: "Connected".to_string(),
                                    ping_ms: 0,
                                    last_ping_sent: now,
                                    ping_inflight: None,
                                    last_update_at: now,
                                    updates_seen: 0,
                                    ticks_missed: 0,
                                    feed: Vec::new(),
                                    shots_heard: Vec::new(),
                                    world_epoch: 0,
                                    last_health: 0,
                                    damage_flash: 0.0,
                                    win_banner: None,
                                    win_banner_timer: 0.0,
                                    kicked: None,
                                });
                            }
                            ServerMessage::ConnectDenied { reason } => {
                                return Err(format!("connection denied: {reason}"));
                            }
                            _ => {}
                        }
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::TimedOut => {}
                Err(e) => return Err(format!("recv failed: {e}")),
            }
        }

        Err(format!(
            "did not receive ConnectAck within {CONNECT_TIMEOUT_SECS}s"
        ))
    }

    /// Accumulate a frame of input and send it at (at most) the server's tick
    /// rate.
    ///
    /// Sending one packet per rendered frame looks harmless but silently eats
    /// shots: the server keeps only the newest input it received before each
    /// tick, so at 200 fps against a 60 Hz server roughly two out of every
    /// three frames are overwritten before they are ever simulated — and
    /// `shoot` is only true on the single frame the button went down.
    ///
    /// So we merge frames instead. Movement axes take the latest value, `shoot`
    /// is sticky until it has actually been sent, and turn is accumulated as
    /// *rotation* (intent × time) and re-expressed as an intent over the merged
    /// interval, which reproduces the same total rotation the frames asked for.
    pub fn send_input(&mut self, input: PlayerInput) {
        let dt = input.dt.max(0.0);
        self.pending.forward = input.forward;
        self.pending.strafe = input.strafe;
        self.pending.shoot |= input.shoot;
        self.pending_turn += input.turn * dt;
        self.pending_dt += dt;
        self.send_timer += dt;

        // Flush on the tick boundary, or immediately when there is a shot to
        // deliver so firing never waits for the next send slot.
        let period = 1.0 / self.tick_rate as f32;
        if self.send_timer < period && !self.pending.shoot {
            self.maybe_ping();
            return;
        }

        let turn = if self.pending_dt > 0.0 {
            (self.pending_turn / self.pending_dt).clamp(-1.0, 1.0)
        } else {
            0.0
        };

        self.seq = self.seq.wrapping_add(1);
        let msg = ClientMessage::Input {
            seq: self.seq,
            input: PlayerInput {
                turn,
                dt: self.pending_dt,
                ..self.pending
            },
        };
        if self.socket.send(&encode(&msg)).is_err() {
            self.status = "Send failed".to_string();
        }

        self.pending.shoot = false;
        self.pending_turn = 0.0;
        self.pending_dt = 0.0;
        self.send_timer = 0.0;

        self.maybe_ping();
    }

    fn maybe_ping(&mut self) {
        if self.last_ping_sent.elapsed() >= Duration::from_secs(1) {
            let now_ms = unix_ms();
            let _ = self
                .socket
                .send(&encode(&ClientMessage::Ping { client_time_ms: now_ms }));
            self.last_ping_sent = Instant::now();
            self.ping_inflight = Some(now_ms);
        }
    }

    /// Drain every datagram the OS has buffered for us. Non-blocking: we stop
    /// as soon as the socket would block, so a slow network never stalls a
    /// frame.
    pub fn poll_updates(&mut self) {
        let mut buf = [0u8; 4096];
        loop {
            match self.socket.recv(&mut buf) {
                Ok(n) => {
                    if let Some(msg) = decode::<ServerMessage>(&buf[..n]) {
                        self.handle_message(msg);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => {
                    self.status = "Network read error".to_string();
                    break;
                }
            }
        }
    }

    fn handle_message(&mut self, msg: ServerMessage) {
        match msg {
            ServerMessage::StateUpdate {
                tick,
                players,
                events,
            } => {
                // Older-than-current ticks are stale reorderings; drop them.
                if tick <= self.last_tick {
                    return;
                }
                // A gap means the updates in between were lost in flight. The
                // very first snapshot is not a gap — the server has been
                // ticking since long before we joined.
                if self.updates_seen > 0 {
                    self.ticks_missed += tick - self.last_tick - 1;
                }
                self.updates_seen += 1;
                self.last_tick = tick;
                self.last_update_at = Instant::now();
                self.players = players;
                self.update_remote_tracks(tick);
                self.track_local_health();
                self.apply_events(&events);
            }
            ServerMessage::ConnectAck { player_id, maze, tick_rate } => {
                // We ask for a re-ack after a level change to pick up the
                // authoritative maze (see `apply_events`).
                self.my_id = player_id;
                self.tick_rate = tick_rate.max(1);
                self.adopt_maze(maze);
            }
            ServerMessage::Kicked { reason } => {
                self.status = format!("Kicked: {reason}");
                self.kicked = Some(reason);
            }
            ServerMessage::Pong { client_time_ms } => {
                // Match the echo against the ping we are actually waiting on,
                // so a late duplicate Pong cannot report a bogus RTT.
                if self.ping_inflight == Some(client_time_ms) {
                    self.ping_ms = unix_ms().saturating_sub(client_time_ms);
                    self.ping_inflight = None;
                }
            }
            ServerMessage::ConnectDenied { reason } => {
                self.status = format!("Denied: {reason}");
            }
        }
    }

    /// Replace the world and drop everything derived from the previous one.
    fn adopt_maze(&mut self, maze: Maze) {
        let changed = maze.level != self.maze.level || maze.name != self.maze.name;
        self.maze = maze;
        if changed {
            self.remote_tracks.clear();
            self.world_epoch += 1;
        }
    }

    fn track_local_health(&mut self) {
        // Copy out before mutating: `my_state` borrows `self` immutably.
        let Some(health) = self.my_state().map(|p| p.health) else {
            return;
        };
        if health < self.last_health {
            self.damage_flash = 1.0;
        }
        self.last_health = health;
    }

    fn apply_events(&mut self, events: &[GameEvent]) {
        for event in events {
            match event {
                GameEvent::LevelChanged { level, name } => {
                    // Optimistic: build the level locally so the world is
                    // correct on the very next frame...
                    let idx = (*level as usize).saturating_sub(1);
                    self.adopt_maze(maze::level(idx));
                    // ...but the server is authoritative about which maze it is
                    // actually running (Person C may add levels the client does
                    // not know). Re-sending Connect is idempotent server-side
                    // and gets us a fresh ConnectAck carrying the real grid.
                    let _ = self.socket.send(&encode(&ClientMessage::Connect {
                        name: self.my_name.clone(),
                    }));
                    self.status = format!("Level {level}: {name}");
                    self.push_feed(FeedKind::Level, format!("Level {level} — {name}"));
                }
                GameEvent::MatchWon { winner } => {
                    let who = self.name_of(*winner);
                    let kind = if *winner == self.my_id {
                        FeedKind::Personal
                    } else {
                        FeedKind::Kill
                    };
                    self.push_feed(kind, format!("{who} won the round!"));
                    self.win_banner = Some(format!("Round Winner: {who}"));
                    self.win_banner_timer = WIN_BANNER_SECS;
                }
                GameEvent::PlayerKilled { killer, victim } => {
                    let personal = *killer == self.my_id || *victim == self.my_id;
                    let kind = if personal { FeedKind::Personal } else { FeedKind::Kill };
                    let text = format!("{} fragged {}", self.name_of(*killer), self.name_of(*victim));
                    self.push_feed(kind, text);
                }
                GameEvent::PlayerJoined { id, name } => {
                    if *id != self.my_id {
                        self.push_feed(FeedKind::Join, format!("{name} joined"));
                    }
                }
                GameEvent::PlayerLeft { id } => {
                    let who = self.name_of(*id);
                    self.push_feed(FeedKind::Join, format!("{who} left"));
                }
                GameEvent::PlayerShot { id, pos, .. } => {
                    // Our own shot is played the moment the trigger is pulled,
                    // so the echo of it coming back from the server is dropped.
                    if *id != self.my_id && self.shots_heard.len() < MAX_PENDING_SHOTS {
                        self.shots_heard.push(ShotHeard {
                            shooter: *id,
                            pos: *pos,
                            hit_me: false,
                        });
                    }
                }
                // The server emits `PlayerShot` immediately before the
                // `PlayerHit` it caused, so the newest cue from this shooter is
                // the shot that just hit us.
                GameEvent::PlayerHit { shooter, victim } => {
                    if *victim == self.my_id {
                        if let Some(cue) = self
                            .shots_heard
                            .iter_mut()
                            .rev()
                            .find(|s| s.shooter == *shooter)
                        {
                            cue.hit_me = true;
                        }
                    }
                }
                // Hits that do not kill are shown by the damage flash instead
                // of a feed line; respawns are visible in the world already.
                GameEvent::PlayerRespawned { .. } => {}
            }
        }
    }

    fn push_feed(&mut self, kind: FeedKind, text: String) {
        self.feed.push(FeedEntry {
            text,
            kind,
            born: Instant::now(),
        });
        if self.feed.len() > FEED_MAX_LINES {
            self.feed.remove(0);
        }
    }

    /// A departed player is no longer in the snapshot, so fall back to their id.
    fn name_of(&self, id: PlayerId) -> String {
        self.players
            .iter()
            .find(|p| p.id == id)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| format!("player {id}"))
    }

    pub fn disconnect(&self) {
        let payload = encode(&ClientMessage::Disconnect);
        // Best effort: UDP may drop any one of these, and the server will time
        // us out anyway. Three is cheap insurance against a tidy exit looking
        // like a crash to everyone else.
        for _ in 0..3 {
            let _ = self.socket.send(&payload);
        }
    }

    pub fn my_state(&self) -> Option<&PlayerState> {
        self.players.iter().find(|p| p.id == self.my_id)
    }

    /// Players sorted for the scoreboard: most kills first, then fewest deaths.
    pub fn scoreboard(&self) -> Vec<&PlayerState> {
        let mut rows: Vec<&PlayerState> = self.players.iter().collect();
        rows.sort_by(|a, b| {
            b.kills
                .cmp(&a.kills)
                .then(a.deaths.cmp(&b.deaths))
                .then(a.name.cmp(&b.name))
        });
        rows
    }

    pub fn link_state(&self) -> LinkState {
        let idle = self.last_update_at.elapsed().as_secs_f32();
        if idle > LOST_AFTER_SECS {
            LinkState::Lost
        } else if idle > STALE_AFTER_SECS {
            LinkState::Stale
        } else {
            LinkState::Live
        }
    }

    /// Advance per-frame client-side timers. Call once per frame before
    /// drawing, with the real frame delta.
    pub fn advance_frame(&mut self, dt: f32) {
        self.advance_render_clock(dt);
        self.damage_flash = (self.damage_flash - dt * 2.0).max(0.0);
        self.win_banner_timer = (self.win_banner_timer - dt).max(0.0);
        if self.win_banner_timer == 0.0 {
            self.win_banner = None;
        }
        self.feed.retain(|e| e.opacity() > 0.0);
    }

    pub fn win_banner(&self) -> Option<&str> {
        if self.win_banner_timer > 0.0 {
            self.win_banner.as_deref()
        } else {
            None
        }
    }

    /// Move the render clock forward with wall-clock time and ease it towards
    /// "newest tick minus the interpolation buffer".
    ///
    /// Easing rather than assigning is what makes remote motion smooth: the
    /// clock keeps running between snapshots, so `alpha` sweeps 0 → 1 across
    /// the gap instead of being pinned to whatever the last packet said.
    fn advance_render_clock(&mut self, dt: f32) {
        if self.last_tick == 0 {
            return; // No snapshot yet; nothing to run a clock against.
        }
        let target = self.last_tick as f64 - INTERP_BACK_TICKS;
        if !self.clock_started {
            self.render_clock = target;
            self.clock_started = true;
            return;
        }

        self.render_clock += dt as f64 * self.tick_rate as f64;

        let err = target - self.render_clock;
        if err.abs() > MAX_CLOCK_DRIFT_TICKS {
            self.render_clock = target;
        } else {
            self.render_clock += err * smooth_factor(1.5, dt) as f64;
        }
    }

    fn update_remote_tracks(&mut self, tick: u64) {
        let mut seen: HashSet<PlayerId> = HashSet::new();
        for p in &self.players {
            seen.insert(p.id);
            if p.id == self.my_id {
                continue;
            }

            if let Some(track) = self.remote_tracks.get_mut(&p.id) {
                if tick != track.next_tick {
                    track.prev_pos = track.next_pos;
                    track.prev_angle = track.next_angle;
                    track.prev_tick = track.next_tick;
                    track.next_pos = p.pos;
                    track.next_angle = p.angle;
                    track.next_tick = tick;
                }
            } else {
                self.remote_tracks.insert(
                    p.id,
                    RemoteTrack {
                        prev_pos: p.pos,
                        prev_angle: p.angle,
                        prev_tick: tick,
                        next_pos: p.pos,
                        next_angle: p.angle,
                        next_tick: tick,
                    },
                );
            }
        }

        self.remote_tracks.retain(|id, _| seen.contains(id));
    }

    /// Where a remote player should be drawn *this frame*, interpolated on the
    /// render clock. Falls back to the raw snapshot for players we have not
    /// tracked yet (and for the local player, who is predicted instead).
    pub fn interpolated_remote_pose(&self, p: &PlayerState) -> (Vec2, f32) {
        let Some(track) = self.remote_tracks.get(&p.id) else {
            return (p.pos, p.angle);
        };
        if !self.clock_started {
            return (p.pos, p.angle);
        }

        let span = (track.next_tick.saturating_sub(track.prev_tick)).max(1) as f64;
        let alpha = ((self.render_clock - track.prev_tick as f64) / span)
            .clamp(0.0, MAX_EXTRAPOLATION as f64) as f32;

        let pos = track.prev_pos + (track.next_pos - track.prev_pos) * alpha;
        let ang_delta = shortest_angle_diff(track.next_angle, track.prev_angle);
        let angle = normalize_angle(track.prev_angle + ang_delta * alpha);
        (pos, angle)
    }
}
