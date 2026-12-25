//! AI-controlled players.
//!
//! Bots exist so the game is playable on your own: connect a single client and
//! there is immediately something to hunt and be hunted by, without waiting for
//! nine friends to join.
//!
//! # Why server-side
//!
//! A bot is driven by producing a [`PlayerInput`] each tick and feeding it
//! through the same [`Game::set_input`] path a real client uses. It therefore
//! gets no privileges whatsoever: it obeys the same collision response, the
//! same fire-rate cooldown, and the same hit registration, and the authority
//! stays in one place. A client-side bot would have had to be trusted, or
//! reimplement the whole simulation.
//!
//! # Behaviour
//!
//! Each bot runs a two-state loop:
//!
//! * **Hunt** — an enemy is alive, within [`SIGHT_RANGE`], and in line of
//!   sight. Turn to face them and fire once roughly on target.
//! * **Wander** — otherwise, pick a random reachable cell and walk to it using
//!   a BFS flow field, repicking on arrival or when the route goes stale.
//!
//! The pathfinding recomputes a distance field only when the destination
//! changes, so steering costs a couple of array lookups per tick.

use std::time::Instant;

use shared::math::Vec2;
use shared::mechanics;
use shared::pathfind::{self, DistanceField};
use shared::protocol::{PlayerId, PlayerInput};
use shared::rng::Rng;

use crate::game::Game;

/// How far a bot can notice an enemy, in cells. Deliberately shorter than
/// `SHOOT_RANGE`: a bot that opened fire the instant it had line of sight down
/// a 64-cell corridor would be a sniper, not an opponent.
const SIGHT_RANGE: f32 = 12.0;

/// Angular error, in radians, within which a bot will take the shot. About 3°
/// — tight enough to miss when swinging past a target, loose enough that it
/// does not have to settle perfectly first.
const AIM_TOLERANCE: f32 = 0.05;

/// Turn intent used when correcting aim. Below 1.0 so bots swing onto target
/// at a human-ish rate instead of snapping.
const TURN_INTENT: f32 = 0.85;

/// Seconds a bot will chase one wander destination before giving up and
/// choosing another. Stops a bot wedged on geometry from walking into a wall
/// forever.
const WANDER_TIMEOUT_SECS: f32 = 12.0;

/// Names cycled through when spawning bots, so a scoreboard of them is
/// readable rather than "bot1..bot8".
const BOT_NAMES: [&str; 12] = [
    "Ripley", "Hicks", "Vasquez", "Bishop", "Drake", "Hudson", "Ferro", "Apone", "Gorman",
    "Frost", "Spunkmeyer", "Dietrich",
];

/// Per-bot navigation state.
struct Bot {
    id: PlayerId,
    /// Input sequence counter, mirroring what a real client maintains.
    seq: u32,
    /// Cell the bot is currently walking towards, if any.
    destination: Option<(usize, usize)>,
    /// BFS field sourced at `destination`; steering just walks downhill.
    field: Option<DistanceField>,
    /// Seconds spent on the current destination.
    wander_elapsed: f32,
}

/// Owns every bot on the server and drives them once per tick.
pub struct BotController {
    bots: Vec<Bot>,
    rng: Rng,
    /// Identifies the maze the cached fields were built against, so they are
    /// dropped when the level changes.
    field_epoch: u64,
}

impl BotController {
    pub fn new(seed: u64) -> BotController {
        BotController {
            bots: Vec::new(),
            rng: Rng::new(seed),
            field_epoch: u64::MAX,
        }
    }

    pub fn len(&self) -> usize {
        self.bots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bots.is_empty()
    }

    /// Add `count` bots to the game.
    pub fn spawn(&mut self, game: &mut Game, count: usize, now: Instant) {
        for _ in 0..count {
            let name = format!("{} [bot]", BOT_NAMES[self.bots.len() % BOT_NAMES.len()]);
            let id = game.add_bot(name, now);
            self.bots.push(Bot {
                id,
                seq: 0,
                destination: None,
                field: None,
                wander_elapsed: 0.0,
            });
        }
    }

    /// Produce and apply one input per bot. Call once per tick, before
    /// [`Game::update`], so bots and humans are acted on in the same pass.
    pub fn update(&mut self, game: &mut Game, dt: f32) {
        if self.bots.is_empty() {
            return;
        }

        // A level change invalidates every cached route: the old field indexes
        // a grid that no longer exists.
        if self.field_epoch != game.level_epoch {
            self.field_epoch = game.level_epoch;
            for bot in &mut self.bots {
                bot.destination = None;
                bot.field = None;
                bot.wander_elapsed = 0.0;
            }
        }

        // Drop bots whose player has gone (only possible if something else
        // removed them, but the controller must not outlive its players).
        self.bots.retain(|b| game.players.contains_key(&b.id));

        // Snapshot the world once: deciding for bot N must not see the effects
        // of bot N-1's decision, or the first bot in the list would get a free
        // half-tick of information over the last.
        let world = Snapshot::of(game);

        let mut decisions: Vec<(PlayerId, u32, PlayerInput)> = Vec::with_capacity(self.bots.len());
        for bot in &mut self.bots {
            let Some(me) = world.player(bot.id) else { continue };
            if !me.alive {
                bot.destination = None;
                bot.field = None;
                continue;
            }
            let input = bot.decide(game, &world, me, dt, &mut self.rng);
            bot.seq += 1;
            decisions.push((bot.id, bot.seq, input));
        }

        for (id, seq, input) in decisions {
            game.set_input(id, seq, input);
        }
    }
}

/// A frozen view of every player, so all bots decide against the same world.
struct Snapshot {
    players: Vec<PlayerView>,
}

#[derive(Clone, Copy)]
struct PlayerView {
    id: PlayerId,
    pos: Vec2,
    angle: f32,
    alive: bool,
}

impl Snapshot {
    fn of(game: &Game) -> Snapshot {
        Snapshot {
            players: game
                .players
                .values()
                .map(|p| PlayerView {
                    id: p.id,
                    pos: p.pos,
                    angle: p.angle,
                    alive: p.alive,
                })
                .collect(),
        }
    }

    fn player(&self, id: PlayerId) -> Option<PlayerView> {
        self.players.iter().find(|p| p.id == id).copied()
    }
}

impl Bot {
    fn decide(
        &mut self,
        game: &Game,
        world: &Snapshot,
        me: PlayerView,
        dt: f32,
        rng: &mut Rng,
    ) -> PlayerInput {
        match self.nearest_visible_enemy(game, world, me) {
            Some(enemy) => {
                // Committing to a target invalidates the wander route; it
                // would be stale by the time the fight ends anyway.
                self.destination = None;
                self.field = None;
                self.hunt(me, enemy, dt)
            }
            None => self.wander(game, me, dt, rng),
        }
    }

    /// The closest live enemy that is in range and actually visible.
    fn nearest_visible_enemy(
        &self,
        game: &Game,
        world: &Snapshot,
        me: PlayerView,
    ) -> Option<PlayerView> {
        let mut best: Option<(PlayerView, f32)> = None;
        for other in &world.players {
            if other.id == me.id || !other.alive {
                continue;
            }
            let dist = me.pos.distance(other.pos);
            if dist > SIGHT_RANGE {
                continue;
            }
            if best.map_or(false, |(_, best_dist)| dist >= best_dist) {
                continue;
            }
            // Line of sight is the expensive test, so it goes last.
            if !mechanics::line_of_sight(&game.maze, me.pos, other.pos) {
                continue;
            }
            best = Some((*other, dist));
        }
        best.map(|(view, _)| view)
    }

    /// Face the target and fire when lined up, closing the distance meanwhile.
    fn hunt(&mut self, me: PlayerView, enemy: PlayerView, dt: f32) -> PlayerInput {
        let to_enemy = enemy.pos - me.pos;
        let desired = to_enemy.y.atan2(to_enemy.x);
        let error = shortest_angle_diff(desired, me.angle);

        // On target? Shoot. The server enforces the cooldown, so setting this
        // every tick costs nothing and simply fires as fast as the rules allow.
        let aimed = error.abs() <= AIM_TOLERANCE;

        PlayerInput {
            // Hold position once aimed, so the shot is not thrown off by
            // strafing into a wall; otherwise advance.
            forward: if aimed { 0.0 } else { 0.6 },
            strafe: 0.0,
            turn: (error / (AIM_TOLERANCE.max(1e-3))).clamp(-1.0, 1.0) * TURN_INTENT,
            shoot: aimed,
            dt,
        }
    }

    /// Walk towards a randomly chosen reachable cell, repicking on arrival,
    /// on timeout, or if the route turns out to be unusable.
    fn wander(&mut self, game: &Game, me: PlayerView, dt: f32, rng: &mut Rng) -> PlayerInput {
        self.wander_elapsed += dt;

        let (cell_x, cell_y) = pathfind::cell_of(me.pos);
        let here = if cell_x >= 0 && cell_y >= 0 {
            (cell_x as usize, cell_y as usize)
        } else {
            // Outside the grid entirely: nothing sensible to steer by.
            return PlayerInput { dt, ..PlayerInput::default() };
        };

        let arrived = self.destination == Some(here);
        if self.destination.is_none() || arrived || self.wander_elapsed > WANDER_TIMEOUT_SECS {
            self.pick_destination(game, here, rng);
        }

        let Some(field) = self.field.as_ref() else {
            return PlayerInput { dt, ..PlayerInput::default() };
        };
        let Some(next) = pathfind::step_downhill(field, here) else {
            // Already at the destination, or stranded. Either way, pick again
            // next tick rather than standing still forever.
            self.destination = None;
            return PlayerInput { dt, ..PlayerInput::default() };
        };

        self.steer_towards(me, pathfind::cell_center(next), dt)
    }

    fn pick_destination(&mut self, game: &Game, from: (usize, usize), rng: &mut Rng) {
        self.wander_elapsed = 0.0;

        // Only consider cells the bot can actually walk to. The maze validator
        // guarantees full connectivity, but a custom map that somehow got past
        // it should make a bot idle, not spin.
        let reachable = pathfind::distance_field(&game.maze, &[from]);
        let candidates: Vec<(usize, usize)> = game
            .maze
            .open_cells()
            .into_iter()
            .filter(|&(x, y)| {
                // Somewhere worth going: reachable, and not right on top of us.
                reachable.get(x as i32, y as i32).map_or(false, |d| d > 3)
            })
            .collect();

        if candidates.is_empty() {
            self.destination = None;
            self.field = None;
            return;
        }

        let target = candidates[rng.below(candidates.len())];
        self.destination = Some(target);
        // Source the field at the destination so steering is a downhill walk.
        self.field = Some(pathfind::distance_field(&game.maze, &[target]));
    }

    /// Turn towards a world position and walk forward once roughly facing it.
    fn steer_towards(&self, me: PlayerView, target: Vec2, dt: f32) -> PlayerInput {
        let to_target = target - me.pos;
        let desired = to_target.y.atan2(to_target.x);
        let error = shortest_angle_diff(desired, me.angle);

        // Walk at full speed when pointed the right way, slow to a shuffle
        // while turning hard — otherwise a bot rounding a corner scrapes along
        // the wall instead of taking it cleanly.
        let facing = error.abs();
        let forward = if facing < 0.3 {
            1.0
        } else if facing < 1.2 {
            0.5
        } else {
            0.0
        };

        PlayerInput {
            forward,
            strafe: 0.0,
            turn: (error * 2.0).clamp(-1.0, 1.0),
            shoot: false,
            dt,
        }
    }
}

/// Signed shortest rotation from `source` to `target`, in `(-π, π]`.
fn shortest_angle_diff(target: f32, source: f32) -> f32 {
    let tau = std::f32::consts::TAU;
    let mut diff = (target - source).rem_euclid(tau);
    if diff > std::f32::consts::PI {
        diff -= tau;
    }
    diff
}

#[cfg(test)]
mod tests {
    use super::*;
    use shared::mechanics::hits_wall;
    use shared::{PLAYER_RADIUS, TICK_RATE};

    fn tick_dt() -> f32 {
        1.0 / TICK_RATE as f32
    }

    fn run(game: &mut Game, bots: &mut BotController, seconds: f32) {
        let dt = tick_dt();
        let steps = (seconds / dt) as usize;
        for _ in 0..steps {
            bots.update(game, dt);
            game.update(dt);
        }
    }

    #[test]
    fn bots_stay_out_of_walls_while_wandering() {
        let mut game = Game::new(2);
        let mut bots = BotController::new(1);
        bots.spawn(&mut game, 4, Instant::now());

        let dt = tick_dt();
        for _ in 0..(10.0 / dt) as usize {
            bots.update(&mut game, dt);
            game.update(dt);
            for p in game.players.values() {
                assert!(
                    !hits_wall(&game.maze, p.pos, PLAYER_RADIUS),
                    "bot '{}' walked into a wall at {:?}",
                    p.name,
                    p.pos
                );
            }
        }
    }

    #[test]
    fn bots_actually_move() {
        let mut game = Game::new(0);
        let mut bots = BotController::new(7);
        bots.spawn(&mut game, 3, Instant::now());

        // Keyed by id rather than zipped: two passes over a HashMap are not
        // required to visit players in the same order.
        let start: Vec<(PlayerId, Vec2)> =
            game.players.values().map(|p| (p.id, p.pos)).collect();
        run(&mut game, &mut bots, 5.0);

        let moved = start
            .iter()
            .filter(|(id, from)| game.players[id].pos.distance(*from) > 1.0)
            .count();
        assert!(moved > 0, "no bot travelled anywhere in five seconds");
    }

    #[test]
    fn bots_find_and_shoot_at_each_other() {
        // Six bots loose in the small arena for a simulated minute.
        //
        // The assertion is that shots get *fired*, not that they land: firing
        // is what proves the whole hunt path works — spotting a target, having
        // line of sight to it, and turning far enough onto it to take the shot.
        // Whether a given shot connects depends on where both bots happen to be
        // standing, which is not something a test should be pinned to.
        let mut game = Game::new(0);
        let mut bots = BotController::new(11);
        bots.spawn(&mut game, 6, Instant::now());

        let dt = tick_dt();
        let mut shots = 0;
        for _ in 0..(60.0 / dt) as usize {
            let before: Vec<(PlayerId, f32)> = game
                .players
                .values()
                .map(|p| (p.id, p.fire_cooldown))
                .collect();
            bots.update(&mut game, dt);
            game.update(dt);
            // Every tick winds a cooldown down; only firing winds it back up.
            for (id, was) in before {
                if let Some(p) = game.players.get(&id) {
                    if p.fire_cooldown > was {
                        shots += 1;
                    }
                }
            }
        }

        assert!(shots > 0, "no bot ever took a shot in a simulated minute");
    }

    #[test]
    fn bots_survive_a_level_change() {
        let mut game = Game::new(0);
        let mut bots = BotController::new(3);
        bots.spawn(&mut game, 3, Instant::now());
        run(&mut game, &mut bots, 2.0);

        game.change_level(2);
        run(&mut game, &mut bots, 5.0);

        for p in game.players.values() {
            assert!(
                !hits_wall(&game.maze, p.pos, PLAYER_RADIUS),
                "bot '{}' is inside a wall after a level change",
                p.name
            );
        }
    }

    #[test]
    fn removing_a_bots_player_does_not_panic() {
        let mut game = Game::new(0);
        let mut bots = BotController::new(5);
        bots.spawn(&mut game, 2, Instant::now());

        let victim = *game.players.keys().next().unwrap();
        game.remove_player(victim);
        run(&mut game, &mut bots, 1.0);
        assert_eq!(bots.len(), 1);
    }

    #[test]
    fn angle_helper_takes_the_short_way_round() {
        let eps = 1e-4;
        let d = shortest_angle_diff(10f32.to_radians(), 350f32.to_radians());
        assert!((d - 20f32.to_radians()).abs() < eps, "got {d}");
        let d = shortest_angle_diff(350f32.to_radians(), 10f32.to_radians());
        assert!((d + 20f32.to_radians()).abs() < eps, "got {d}");
    }
}
