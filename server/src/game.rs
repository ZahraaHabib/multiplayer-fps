//! Authoritative game simulation.
//!
//! The [`Game`] owns the maze and every player's state. It is driven by
//! [`Game::update`] once per server tick and is completely independent of the
//! network layer — the net layer only feeds it inputs and reads snapshots.
//!
//! The *geometry* of the rules — how a body slides along a wall, where a shot
//! lands — lives in [`shared::mechanics`] rather than here, because the client
//! must reproduce it exactly for prediction to work. This module owns the
//! things only an authority can decide: who may fire and when, who takes
//! damage, what the score is, and when the round ends.

use std::collections::HashMap;
use std::f32::consts::FRAC_PI_2;
use std::net::SocketAddr;
use std::time::Instant;

use shared::mazegen::{self, Difficulty};
use shared::maze::{self, Maze};
use shared::mechanics::{self, Target};
use shared::pathfind;
use shared::protocol::{GameEvent, PlayerId, PlayerInput, PlayerState};
use shared::{
    math::Vec2, validate_maze, KILLS_TO_WIN, LEVEL_COUNT, MAX_HEALTH, MOVE_SPEED, RESPAWN_SECS,
    SHOOT_COOLDOWN_SECS, SHOOT_DAMAGE, SPAWN_PROTECT_SECS, TURN_SPEED,
};

/// Where the server's levels come from, and therefore what "next round" means.
#[derive(Debug, Clone)]
pub enum LevelSource {
    /// The three hand-authored levels, cycled in order.
    BuiltIn,
    /// Freshly generated each round, walking up the difficulty presets. The
    /// seed advances with the round so no two rounds are the same maze, while
    /// a given `base_seed` still replays identically.
    Generated { base_seed: u64 },
    /// One fixed maze loaded from a file. Rounds restart on the same map.
    Custom(Box<Maze>),
}

/// Server-side state for one connected player. Combines gameplay state with the
/// small amount of networking bookkeeping the game needs to make decisions.
pub struct Player {
    pub id: PlayerId,
    pub name: String,
    pub addr: SocketAddr,

    pub pos: Vec2,
    pub angle: f32,
    pub health: u8,
    pub kills: u32,
    pub deaths: u32,
    pub alive: bool,
    /// Seconds remaining until respawn while dead.
    pub respawn_timer: f32,
    /// Seconds remaining before this player may fire again.
    pub fire_cooldown: f32,
    /// Seconds of post-respawn invulnerability remaining.
    pub spawn_protect: f32,
    /// AI-controlled players are simulated exactly like humans, but they have
    /// no socket behind them — the net layer must not time them out or try to
    /// send to their placeholder address.
    pub is_bot: bool,

    /// Highest input sequence number processed, for discarding stale packets.
    pub last_input_seq: u32,
    /// The most recent input we have accepted; applied each tick.
    pub pending_input: PlayerInput,
    /// Wall-clock time we last heard from this client (for timeouts).
    pub last_seen: Instant,
}

impl Player {
    fn to_state(&self) -> PlayerState {
        PlayerState {
            id: self.id,
            name: self.name.clone(),
            pos: self.pos,
            angle: self.angle,
            health: self.health,
            kills: self.kills,
            deaths: self.deaths,
            alive: self.alive,
        }
    }

    /// Can this player be shot right now?
    fn is_targetable(&self) -> bool {
        self.alive && self.spawn_protect <= 0.0
    }
}

pub struct Game {
    pub maze: Maze,
    pub level_index: usize,
    pub source: LevelSource,
    pub players: HashMap<PlayerId, Player>,
    pub tick: u64,
    /// How many rounds have been won so far; seeds generated levels.
    pub rounds: u64,
    /// Bumped every time the maze is replaced. Anything caching data derived
    /// from the grid (the AI's routes, for instance) watches this to know when
    /// to throw that cache away.
    pub level_epoch: u64,

    next_id: PlayerId,
    spawn_cursor: usize,
    /// Events produced during the current tick, drained by the net layer.
    events: Vec<GameEvent>,
}

impl Game {
    /// Start on one of the built-in levels.
    pub fn new(level_index: usize) -> Game {
        Game::with_source(LevelSource::BuiltIn, level_index)
    }

    /// Start with procedurally generated levels.
    pub fn generated(difficulty: Difficulty, base_seed: u64) -> Game {
        Game::with_source(LevelSource::Generated { base_seed }, difficulty.index())
    }

    /// Start on a single fixed maze (e.g. loaded from a level file). The maze
    /// is validated here, so a malformed file fails loudly at startup rather
    /// than stranding players mid-match.
    pub fn custom(maze: Maze) -> Result<Game, String> {
        validate_maze(&maze)?;
        let level_index = maze.level.saturating_sub(1) as usize;
        Ok(Game::with_source(LevelSource::Custom(Box::new(maze)), level_index))
    }

    fn with_source(source: LevelSource, level_index: usize) -> Game {
        let maze = build_level(&source, level_index, 0);
        Game {
            maze,
            level_index,
            source,
            players: HashMap::new(),
            tick: 0,
            rounds: 0,
            level_epoch: 0,
            next_id: 1,
            spawn_cursor: 0,
            events: Vec::new(),
        }
    }

    /// Add a new player and return its assigned id.
    pub fn add_player(&mut self, name: String, addr: SocketAddr, now: Instant) -> PlayerId {
        self.insert_player(name, addr, now, false)
    }

    /// Add an AI-controlled player. Bots occupy a normal player slot and are
    /// indistinguishable to clients — they appear in the scoreboard, can be
    /// shot, and score kills like anyone else.
    pub fn add_bot(&mut self, name: String, now: Instant) -> PlayerId {
        // A placeholder address: nothing is ever sent here, and the net layer
        // skips bots when checking timeouts.
        let addr = SocketAddr::from(([0, 0, 0, 0], 0));
        self.insert_player(name, addr, now, true)
    }

    fn insert_player(
        &mut self,
        name: String,
        addr: SocketAddr,
        now: Instant,
        is_bot: bool,
    ) -> PlayerId {
        let id = self.next_id;
        self.next_id += 1;

        let spawn = self.choose_spawn(None);
        let player = Player {
            id,
            name: name.clone(),
            addr,
            pos: spawn,
            angle: 0.0,
            health: MAX_HEALTH,
            kills: 0,
            deaths: 0,
            alive: true,
            respawn_timer: 0.0,
            fire_cooldown: 0.0,
            spawn_protect: SPAWN_PROTECT_SECS,
            is_bot,
            last_input_seq: 0,
            pending_input: PlayerInput::default(),
            last_seen: now,
        };
        self.players.insert(id, player);
        self.events.push(GameEvent::PlayerJoined { id, name });
        id
    }

    pub fn remove_player(&mut self, id: PlayerId) {
        if self.players.remove(&id).is_some() {
            self.events.push(GameEvent::PlayerLeft { id });
        }
    }

    /// Accept an input for a player if it is newer than the last one we saw.
    pub fn set_input(&mut self, id: PlayerId, seq: u32, input: PlayerInput) {
        if let Some(p) = self.players.get_mut(&id) {
            // Reject stale / reordered inputs. `seq` starts at 1 on the client.
            if seq > p.last_input_seq {
                p.last_input_seq = seq;
                p.pending_input = input;
            }
        }
    }

    /// Advance the simulation by `dt` seconds.
    pub fn update(&mut self, dt: f32) {
        self.tick += 1;

        self.update_timers(dt);
        self.update_respawns(dt);
        self.update_movement(dt);
        self.resolve_shots();
    }

    /// Tick down the per-player cooldowns. Kept separate from movement so the
    /// order is explicit: a timer that expires this tick is usable this tick.
    fn update_timers(&mut self, dt: f32) {
        for p in self.players.values_mut() {
            p.fire_cooldown = (p.fire_cooldown - dt).max(0.0);
            p.spawn_protect = (p.spawn_protect - dt).max(0.0);
        }
    }

    fn update_respawns(&mut self, dt: f32) {
        let mut to_respawn = Vec::new();
        for p in self.players.values_mut() {
            if !p.alive {
                p.respawn_timer -= dt;
                if p.respawn_timer <= 0.0 {
                    to_respawn.push(p.id);
                }
            }
        }
        for id in to_respawn {
            // Pick the spawn furthest from everyone still alive, so a player
            // does not reappear in the sights of whoever just killed them.
            let spawn = self.choose_spawn(Some(id));
            if let Some(p) = self.players.get_mut(&id) {
                p.pos = spawn;
                p.angle = 0.0;
                p.health = MAX_HEALTH;
                p.alive = true;
                p.spawn_protect = SPAWN_PROTECT_SECS;
                p.fire_cooldown = 0.0;
            }
            self.events.push(GameEvent::PlayerRespawned { id });
        }
    }

    fn update_movement(&mut self, dt: f32) {
        for p in self.players.values_mut() {
            let input = p.pending_input;

            // Rotation is unrestricted even while moving.
            p.angle += clamp_unit(input.turn) * TURN_SPEED * dt;
            normalize_angle(&mut p.angle);

            if !p.alive {
                // Consume shoot flag so a dead player can't queue-fire on respawn.
                p.pending_input.shoot = false;
                continue;
            }

            let forward = clamp_unit(input.forward);
            let strafe = clamp_unit(input.strafe);

            let dir = Vec2::from_angle(p.angle);
            let right = Vec2::from_angle(p.angle + FRAC_PI_2);
            let mut wish = dir * forward + right * strafe;
            // Cap combined diagonal speed to 1 unit of intent.
            if wish.length_sq() > 1.0 {
                wish = wish.normalized();
            }
            let delta = wish * (MOVE_SPEED * dt);
            p.pos = mechanics::resolve_move(&self.maze, p.pos, delta);
        }
    }

    fn resolve_shots(&mut self) {
        // Gather this tick's shots (shooter id, origin, angle) and clear flags.
        // The cooldown is charged here, at the authority, so no client can fire
        // faster than the rules allow by spamming input packets.
        let mut shots: Vec<(PlayerId, Vec2, f32)> = Vec::new();
        for p in self.players.values_mut() {
            if p.alive && p.pending_input.shoot && p.fire_cooldown <= 0.0 {
                shots.push((p.id, p.pos, p.angle));
                p.fire_cooldown = SHOOT_COOLDOWN_SECS;
                // Firing drops spawn protection: you cannot shoot from behind
                // a shield you are still holding.
                p.spawn_protect = 0.0;
            }
            p.pending_input.shoot = false;
        }
        if shots.is_empty() {
            return;
        }

        // Immutable snapshot of hittable targets for raycasting.
        let targets: Vec<Target> = self
            .players
            .values()
            .filter(|p| p.is_targetable())
            .map(|p| Target {
                id: p.id,
                pos: p.pos,
                facing: Vec2::from_angle(p.angle),
            })
            .collect();

        for (shooter, origin, angle) in shots {
            // Announced whether or not it connects: everyone in earshot should
            // hear a miss too, and the client places the sound from `pos`.
            self.events.push(GameEvent::PlayerShot {
                id: shooter,
                pos: origin,
                angle,
            });
            if let Some(hit) = mechanics::resolve_shot(&self.maze, origin, angle, shooter, &targets)
            {
                self.apply_hit(shooter, hit.victim);
            }
        }
    }

    fn apply_hit(&mut self, shooter: PlayerId, victim: PlayerId) {
        // Two players can fire at the same target on the same tick. Without
        // this guard the second shot would "kill" an already-dead player,
        // awarding a phantom kill and a second death.
        let mut killed = false;
        match self.players.get_mut(&victim) {
            Some(v) if v.alive => {
                v.health = v.health.saturating_sub(SHOOT_DAMAGE);
                if v.health == 0 {
                    v.alive = false;
                    v.respawn_timer = RESPAWN_SECS;
                    v.deaths += 1;
                    killed = true;
                }
            }
            _ => return,
        }

        self.events.push(GameEvent::PlayerHit { shooter, victim });
        if !killed {
            return;
        }

        let mut shooter_kills = 0;
        if let Some(s) = self.players.get_mut(&shooter) {
            s.kills += 1;
            shooter_kills = s.kills;
        }
        self.events
            .push(GameEvent::PlayerKilled { killer: shooter, victim });

        if shooter_kills >= KILLS_TO_WIN {
            self.win_match(shooter);
        }
    }

    /// `winner` reached the kill threshold: announce it and start the next
    /// round on a new level.
    fn win_match(&mut self, winner: PlayerId) {
        self.events.push(GameEvent::MatchWon { winner });
        self.advance_round();
    }

    /// Snapshot all players for a StateUpdate.
    pub fn snapshot(&self) -> Vec<PlayerState> {
        self.players.values().map(Player::to_state).collect()
    }

    /// Drain the events accumulated since the last call.
    pub fn take_events(&mut self) -> Vec<GameEvent> {
        std::mem::take(&mut self.events)
    }

    /// Move to the next round: pick the next level for the configured
    /// [`LevelSource`], reset scores, and respawn everyone into it.
    pub fn advance_round(&mut self) {
        self.rounds += 1;
        let next_index = match &self.source {
            // Custom maps have nowhere to progress to; replay the same maze.
            LevelSource::Custom(_) => self.level_index,
            _ => (self.level_index + 1) % LEVEL_COUNT,
        };
        let maze = build_level(&self.source, next_index, self.rounds);
        self.install_level(maze, next_index);
    }

    /// Switch to a different built-in level, resetting scores and respawning
    /// everyone into the new maze.
    ///
    /// Kept for tests and debugging helpers; production flow uses
    /// [`Game::advance_round`].
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn change_level(&mut self, level_index: usize) {
        let maze = build_level(&self.source, level_index, self.rounds);
        self.install_level(maze, level_index);
    }

    fn install_level(&mut self, maze: Maze, level_index: usize) {
        self.level_index = level_index;
        self.maze = maze;
        self.spawn_cursor = 0;
        self.level_epoch += 1;

        for p in self.players.values_mut() {
            p.alive = true;
            p.health = MAX_HEALTH;
            p.angle = 0.0;
            p.kills = 0;
            p.deaths = 0;
            p.respawn_timer = 0.0;
            p.fire_cooldown = 0.0;
            p.spawn_protect = SPAWN_PROTECT_SECS;
            // The old position is a cell in a maze that no longer exists and
            // could be inside a wall in the new one; every player is about to
            // be reassigned a spawn below.
        }

        // Reassign spawns round-robin from the reset cursor. Deliberately not
        // `choose_spawn`: at this moment every player's position still refers
        // to the *previous* maze, so "stay away from the living" would be
        // scoring against coordinates that no longer mean anything. Spawn
        // points are already spread across the level, so cycling them gives
        // the same separation without the stale input.
        //
        // Sorted so the assignment is deterministic rather than dependent on
        // HashMap iteration order.
        let mut ids: Vec<PlayerId> = self.players.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            let spawn = self.next_spawn();
            if let Some(p) = self.players.get_mut(&id) {
                p.pos = spawn;
            }
        }

        self.events.push(GameEvent::LevelChanged {
            level: self.maze.level,
            name: self.maze.name.clone(),
        });
    }

    /// Choose where a player should (re)appear.
    ///
    /// Straight-line distance is the wrong measure here: two spawns either side
    /// of a wall are metres apart but a long walk from each other, and the one
    /// that matters is whether anyone can *reach or see* the arriving player.
    /// So this scores each spawn by its walking distance from the nearest live
    /// player and takes the furthest, falling back to the original round-robin
    /// when there is nobody to avoid.
    fn choose_spawn(&mut self, exclude: Option<PlayerId>) -> Vec2 {
        let occupied: Vec<(usize, usize)> = self
            .players
            .values()
            .filter(|p| p.alive && Some(p.id) != exclude)
            .filter_map(|p| {
                let (x, y) = pathfind::cell_of(p.pos);
                if x >= 0 && y >= 0 {
                    Some((x as usize, y as usize))
                } else {
                    None
                }
            })
            .collect();

        if occupied.is_empty() || self.maze.spawns.len() < 2 {
            return self.next_spawn();
        }

        let field = pathfind::distance_field(&self.maze, &occupied);
        let mut best: Option<(Vec2, u32)> = None;
        for (spawn, cell) in self.maze.spawns.iter().zip(self.maze.spawn_cells()) {
            // Unreachable from every living player is as far away as it gets.
            let score = field.get(cell.0 as i32, cell.1 as i32).unwrap_or(u32::MAX);
            if best.map_or(true, |(_, best_score)| score > best_score) {
                best = Some((*spawn, score));
            }
        }

        match best {
            Some((spawn, _)) => spawn,
            None => self.next_spawn(),
        }
    }

    fn next_spawn(&mut self) -> Vec2 {
        let spawns = &self.maze.spawns;
        let spawn = spawns[self.spawn_cursor % spawns.len()];
        self.spawn_cursor += 1;
        spawn
    }
}

/// Produce the maze for a given level index under a given source, asserting it
/// satisfies the maze invariants ([`validate_maze`]) before the server trusts
/// it. Built-in levels always pass; this is what guards a generated or
/// hand-edited level from reaching players in an unplayable state.
fn build_level(source: &LevelSource, level_index: usize, round: u64) -> Maze {
    let maze = match source {
        LevelSource::BuiltIn => maze::level(level_index),
        LevelSource::Generated { base_seed } => {
            let difficulty = Difficulty::from_index(level_index);
            // Vary the seed per round so a repeat visit to a difficulty is a
            // different maze, while `base_seed` still makes the whole session
            // reproducible.
            let seed = base_seed.wrapping_add(round.wrapping_mul(0x9E37_79B9_7F4A_7C15));
            let mut params = difficulty.params(seed);
            params.name = format!("{} #{}", params.name, round + 1);
            mazegen::generate(&params)
        }
        LevelSource::Custom(maze) => (**maze).clone(),
    };

    if let Err(e) = validate_maze(&maze) {
        panic!("level '{}' failed validation: {e}", maze.name);
    }
    maze
}

/// Clamp an intent axis into [-1, 1].
fn clamp_unit(v: f32) -> f32 {
    v.clamp(-1.0, 1.0)
}

/// Keep an angle in [0, 2π) to avoid unbounded float growth.
fn normalize_angle(angle: &mut f32) {
    let two_pi = std::f32::consts::TAU;
    *angle = angle.rem_euclid(two_pi);
}

#[cfg(test)]
mod tests {
    use super::*;
    use shared::mechanics::hits_wall;
    use shared::PLAYER_RADIUS;

    fn dummy_addr() -> SocketAddr {
        "127.0.0.1:0".parse().unwrap()
    }

    /// Land `KILLS_TO_WIN` kills from `shooter` on `victim`, reviving the
    /// victim between kills since a dead player cannot be killed again.
    fn win_by_repeated_kills(game: &mut Game, shooter: PlayerId, victim: PlayerId) {
        for _ in 0..KILLS_TO_WIN {
            revive(game, victim);
            score_kill(game, shooter, victim);
        }
    }

    fn score_kill(game: &mut Game, shooter: PlayerId, victim: PlayerId) {
        let hits_needed = (MAX_HEALTH as u32 + SHOOT_DAMAGE as u32 - 1) / SHOOT_DAMAGE as u32;
        for _ in 0..hits_needed {
            game.apply_hit(shooter, victim);
            if !game.players[&victim].alive {
                return;
            }
        }
    }

    fn revive(game: &mut Game, id: PlayerId) {
        if let Some(p) = game.players.get_mut(&id) {
            p.health = MAX_HEALTH;
            p.alive = true;
            p.spawn_protect = 0.0;
        }
    }

    fn two_player_game() -> (Game, PlayerId, PlayerId) {
        let mut game = Game::new(0);
        let now = Instant::now();
        let a = game.add_player("shooter".into(), dummy_addr(), now);
        let b = game.add_player("victim".into(), dummy_addr(), now);
        (game, a, b)
    }

    #[test]
    fn win_match_advances_level_and_resets_scores() {
        let (mut game, shooter, victim) = two_player_game();

        win_by_repeated_kills(&mut game, shooter, victim);

        assert_eq!(game.level_index, 1, "should advance to the next level");
        assert!(
            game.take_events()
                .iter()
                .any(|e| matches!(e, GameEvent::MatchWon { winner } if *winner == shooter)),
            "should announce the winner"
        );
        assert_eq!(
            game.players[&shooter].kills, 0,
            "scores should reset for the new round"
        );
        assert_eq!(game.players[&victim].deaths, 0);
    }

    #[test]
    fn win_match_wraps_after_last_level() {
        let mut game = Game::new(LEVEL_COUNT - 1);
        let now = Instant::now();
        let shooter = game.add_player("shooter".into(), dummy_addr(), now);
        let victim = game.add_player("victim".into(), dummy_addr(), now);

        win_by_repeated_kills(&mut game, shooter, victim);

        assert_eq!(game.level_index, 0, "should wrap back to the first level");
    }

    #[test]
    fn hits_below_threshold_do_not_change_level() {
        let (mut game, shooter, victim) = two_player_game();

        for _ in 0..KILLS_TO_WIN - 1 {
            score_kill(&mut game, shooter, victim);
        }

        assert_eq!(game.level_index, 0);
        let expected_kills = (KILLS_TO_WIN - 1) / ((MAX_HEALTH as u32 + SHOOT_DAMAGE as u32 - 1) / SHOOT_DAMAGE as u32);
        assert_eq!(game.players[&shooter].kills, expected_kills);
    }

    #[test]
    fn a_dead_player_cannot_be_killed_twice() {
        // Two shooters landing on the same victim in one tick used to award
        // two kills and two deaths for a single life.
        let (mut game, shooter, victim) = two_player_game();
        let second = game.add_player("second".into(), dummy_addr(), Instant::now());
        score_kill(&mut game, shooter, victim);

        game.apply_hit(second, victim);

        assert_eq!(game.players[&victim].deaths, 1, "one life, one death");
        assert_eq!(game.players[&shooter].kills, 1);
        assert_eq!(game.players[&second].kills, 0, "no kill for shooting a corpse");
    }

    #[test]
    fn spawn_protection_expires() {
        let (mut game, _, victim) = two_player_game();
        assert!(game.players[&victim].spawn_protect > 0.0, "protected on join");

        for _ in 0..(SPAWN_PROTECT_SECS / (1.0 / 60.0)) as usize + 2 {
            game.update(1.0 / 60.0);
        }
        assert_eq!(game.players[&victim].spawn_protect, 0.0);
    }

    #[test]
    fn the_fire_rate_is_capped_by_the_server() {
        let (mut game, shooter, _) = two_player_game();
        // Hold the trigger down for a second of ticks.
        let dt = 1.0 / 60.0;
        let mut shots = 0;
        for seq in 1..=60u32 {
            game.set_input(
                shooter,
                seq,
                PlayerInput { forward: 0.0, strafe: 0.0, turn: 0.0, shoot: true, dt },
            );
            let before = game.players[&shooter].fire_cooldown;
            game.update(dt);
            let after = game.players[&shooter].fire_cooldown;
            // Every tick winds the cooldown *down*; only firing winds it back
            // up, so an increase is an unambiguous "a shot went out".
            if after > before {
                shots += 1;
            }
        }
        let ceiling = (1.0 / SHOOT_COOLDOWN_SECS).ceil() as i32 + 1;
        assert!(
            shots <= ceiling,
            "fired {shots} times in one second, cap is about {ceiling}"
        );
        assert!(shots >= 2, "cooldown should not block firing entirely");
    }

    #[test]
    fn players_never_start_inside_a_wall() {
        for level_index in 0..LEVEL_COUNT {
            let mut game = Game::new(level_index);
            let now = Instant::now();
            for i in 0..12 {
                let id = game.add_player(format!("p{i}"), dummy_addr(), now);
                let p = &game.players[&id];
                assert!(
                    !hits_wall(&game.maze, p.pos, PLAYER_RADIUS),
                    "level {level_index}: player {i} spawned in a wall at {:?}",
                    p.pos
                );
            }
        }
    }

    #[test]
    fn respawn_picks_a_spot_away_from_the_living() {
        // On a level with several spawns, a lone survivor should not get the
        // spawn they are standing on.
        let (mut game, killer, victim) = two_player_game();
        score_kill(&mut game, killer, victim);
        assert!(!game.players[&victim].alive);

        // Fast-forward past the respawn delay.
        for _ in 0..(RESPAWN_SECS * 60.0) as usize + 2 {
            game.update(1.0 / 60.0);
        }

        let victim_pos = game.players[&victim].pos;
        let killer_pos = game.players[&killer].pos;
        assert!(game.players[&victim].alive, "should have respawned");
        assert!(
            victim_pos.distance(killer_pos) > 1.0,
            "respawned on top of the killer: {victim_pos:?} vs {killer_pos:?}"
        );
    }

    #[test]
    fn changing_level_moves_everyone_into_the_new_maze() {
        let (mut game, a, b) = two_player_game();
        game.change_level(2);
        assert_eq!(game.level_index, 2);
        for id in [a, b] {
            let p = &game.players[&id];
            assert!(
                !hits_wall(&game.maze, p.pos, PLAYER_RADIUS),
                "player {id} is inside a wall after the level change at {:?}",
                p.pos
            );
        }
    }

    #[test]
    fn generated_levels_run_and_progress() {
        let mut game = Game::generated(Difficulty::Easy, 2024);
        let now = Instant::now();
        let shooter = game.add_player("shooter".into(), dummy_addr(), now);
        let victim = game.add_player("victim".into(), dummy_addr(), now);
        let first_maze = game.maze.cells.clone();

        win_by_repeated_kills(&mut game, shooter, victim);

        assert_eq!(game.level_index, 1, "should step up a difficulty");
        assert_ne!(game.maze.cells, first_maze, "should be a fresh maze");
        assert!(validate_maze(&game.maze).is_ok());
    }

    #[test]
    fn custom_maps_replay_rather_than_progress() {
        let maze = maze::level(1);
        let mut game = Game::custom(maze).expect("built-in level is valid");
        let name = game.maze.name.clone();
        let now = Instant::now();
        let shooter = game.add_player("shooter".into(), dummy_addr(), now);
        let victim = game.add_player("victim".into(), dummy_addr(), now);

        win_by_repeated_kills(&mut game, shooter, victim);

        assert_eq!(game.maze.name, name, "custom maps stay put");
        assert_eq!(game.players[&shooter].kills, 0, "but scores still reset");
    }

    #[test]
    fn custom_maps_are_rejected_when_invalid() {
        let mut broken = maze::level(0);
        broken.cells[0] = shared::Cell::Empty; // unseal the border
        assert!(Game::custom(broken).is_err());
    }

    #[test]
    fn movement_never_leaves_the_maze() {
        // Drive a player at full tilt in every direction for a few seconds and
        // confirm the simulation keeps them on legal ground throughout.
        let mut game = Game::new(2);
        let now = Instant::now();
        let id = game.add_player("wanderer".into(), dummy_addr(), now);
        let dt = 1.0 / 60.0;

        for step in 0..600u32 {
            let angle = step as f32 * 0.05;
            game.set_input(
                id,
                step + 1,
                PlayerInput {
                    forward: 1.0,
                    strafe: angle.sin(),
                    turn: angle.cos(),
                    shoot: false,
                    dt,
                },
            );
            game.update(dt);
            let p = &game.players[&id];
            assert!(
                !hits_wall(&game.maze, p.pos, PLAYER_RADIUS),
                "walked into a wall at {:?} on step {step}",
                p.pos
            );
        }
    }

    #[test]
    fn bots_are_flagged_and_otherwise_normal_players() {
        let mut game = Game::new(0);
        let id = game.add_bot("bot".into(), Instant::now());
        assert!(game.players[&id].is_bot);
        assert!(game.players[&id].alive);
        assert!(game.snapshot().iter().any(|s| s.id == id));
    }
}
