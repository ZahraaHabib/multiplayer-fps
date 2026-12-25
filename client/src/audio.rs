//! Positional sound: gunshots and footsteps placed in the maze around you.
//!
//! Files live in `client/assets/sounds/` and are loaded once at startup. They
//! are *optional*: a missing or unreadable file is reported on the terminal and
//! that effect stays silent, so the game never fails to start over an asset.
//!
//! # Why the sound is rendered by hand
//!
//! The mixer underneath macroquad ([`quad_snd`]) offers exactly one knob per
//! playing sound: `volume`. Volume alone cannot say *where* something is — and
//! "where" is the whole point of hearing an enemy. So a clip is decoded once to
//! mono, and every time it is triggered we render a fresh stereo copy with the
//! spatial cues baked into the samples, then hand that to the mixer.
//!
//! Rendering per shot rather than pre-baking a table of directions keeps the
//! panning continuous (no stepping as someone circles you) and the memory flat.
//! A 0.5 s clip is ~22 000 multiply-adds, which is nothing next to a frame of
//! raycasting.
//!
//! # The cues
//!
//! Four, because loudness alone is ambiguous:
//!
//! * **Distance** — [`distance_gain`]: full volume close up, an inverse falloff
//!   past a reference radius, faded out at the edge of range so nothing pops.
//! * **Left / right** — a constant-power pan ([`Placement::for_source`]) plus a
//!   sub-millisecond delay on the far ear. Real ears use both; the delay is
//!   what makes the direction feel outside your head rather than in it.
//! * **Front / back** — panning *cannot* express this: a source dead ahead and
//!   one dead behind reach both ears identically. Heads resolve it by shadowing
//!   high frequencies, so anything behind you is low-passed and trimmed in
//!   proportion to how far behind it is. This is the cue that makes being shot
//!   in the back readable as *behind*.
//! * **Walls** — no line of sight means a much heavier low-pass and a big cut,
//!   so an enemy audibly *emerges* from around a corner instead of just getting
//!   louder.

use std::collections::{HashMap, HashSet};
use std::f32::consts::FRAC_PI_2;

use macroquad::audio::{load_sound_from_bytes, play_sound, PlaySoundParams, Sound};
use macroquad::time::get_time;

use shared::math::Vec2;
use shared::maze::Maze;
use shared::mechanics::line_of_sight;
use shared::protocol::PlayerId;

use crate::net::ClientNet;

/// Where the assets folder might sit relative to the working directory: the
/// workspace root (`cargo run -p client`), the client crate, or beside a copied
/// binary.
const SEARCH_DIRS: &[&str] = &[
    "client/assets/sounds",
    "assets/sounds",
    "../client/assets/sounds",
    "../assets/sounds",
];
/// Accepted containers, in preference order.
const EXTENSIONS: &[&str] = &["wav", "ogg", "mp3"];

/// The mixer runs at 44.1 kHz and resamples anything else with a crude
/// nearest-neighbour pass, so everything is resampled to this on load instead.
const MIX_RATE: u32 = 44_100;

/// Master gain applied to every rendered sound. Headroom, so a firefight with
/// several overlapping shots does not clip: the mixer sums without limiting.
const MASTER_GAIN: f32 = 0.8;

/// Per-effect gain before any spatial attenuation.
const SHOT_GAIN: f32 = 1.0;
const OWN_SHOT_GAIN: f32 = 0.75;
const STEP_GAIN: f32 = 1.0;
const OWN_STEP_GAIN: f32 = 0.35;
/// A shot that actually hit us is worth hearing over everything else.
const HIT_GAIN_BOOST: f32 = 1.5;

/// Beyond this a sound is not rendered at all. Gunfire carries across the maze;
/// footsteps are a close-quarters warning and deliberately do not.
const SHOT_RANGE: f32 = 26.0;
const STEP_RANGE: f32 = 11.0;

/// Inside this radius a sound plays at full gain; past it, gain falls as 1/d.
const REFERENCE_DIST: f32 = 2.0;
/// Fraction of the range over which a sound fades out at the edge.
const EDGE_FADE: f32 = 0.3;
/// Below this final gain there is no point rendering the sound at all.
const MIN_AUDIBLE: f32 = 0.02;

/// Quietest either ear can get, so a hard-panned sound still has presence.
const EAR_FLOOR: f32 = 0.18;
/// Largest delay on the far ear, in seconds. Real heads are about 0.6 ms across.
const MAX_ITD_SECS: f32 = 0.0007;

/// Gain removed from a sound directly behind the listener.
const REAR_CUT: f32 = 0.3;
/// Low-pass cutoff for a source just off to the side, and for one directly
/// behind. Interpolated between as it swings around.
const REAR_CUTOFF_SIDE: f32 = 8000.0;
const REAR_CUTOFF_BEHIND: f32 = 1000.0;
/// How far behind (0 = beside, 1 = directly behind) before the rear cue starts.
const REAR_CUE_ONSET: f32 = 0.08;

/// A wall between us and the source: heavy muffle and a big cut.
const OCCLUDED_GAIN: f32 = 0.4;
const OCCLUDED_CUTOFF: f32 = 600.0;

/// Distance walked between footsteps, in maze cells. Distance-based rather than
/// time-based, so the cadence follows how fast someone is moving for free.
const STEP_DISTANCE: f32 = 0.85;
/// A jump larger than this in one frame is a respawn or a level change, not a
/// stride — it must not ring out as a footstep.
const TELEPORT_DISTANCE: f32 = 1.5;

/// A clip longer than this is cut short on load. Sound effects are one-shots;
/// a long file would overlap itself into mush.
const MAX_CLIP_SECS: f32 = 2.5;

/// Bounds on a single footstep cut out of a walking loop, and the shortest run
/// of quiet that counts as the gap between two steps.
///
/// The minimum matters: a real step has a soft tail that drops under the decay
/// threshold well before it is actually over, and cutting there leaves a click
/// rather than a footfall. Overshooting into the silence before the next step
/// costs nothing, so the floor is deliberately generous.
const MIN_STEP_SECS: f32 = 0.18;
const MAX_STEP_SECS: f32 = 0.6;
const STEP_GAP_SECS: f32 = 0.06;
/// Envelope thresholds, relative to the loudest sample in the clip: where a
/// step is considered to start, and where it has died away again.
const ONSET_LEVEL: f32 = 0.25;
const DECAY_LEVEL: f32 = 0.08;
/// Fade applied to the cut end of an extracted step, so it does not click.
const FADE_SECS: f32 = 0.005;

/// What to do with a clip that is longer than a single one-shot.
#[derive(Clone, Copy)]
enum Trim {
    /// Leave it alone beyond the hard [`MAX_CLIP_SECS`] cap — a gunshot's tail
    /// is part of the sound.
    Whole,
    /// Keep only the first hit. Footstep assets are usually supplied as a loop
    /// of several steps, and we trigger one step at a time.
    FirstHit,
}

/// Most sounds we will keep alive at once. Each rendered sound has to outlive
/// its own playback (see [`Live`]), and this bounds that bookkeeping.
const MAX_LIVE_SOUNDS: usize = 32;

/// A decoded effect: mono samples at [`MIX_RATE`].
struct Clip {
    samples: Vec<f32>,
}

impl Clip {
    fn seconds(&self) -> f64 {
        self.samples.len() as f64 / MIX_RATE as f64
    }
}

/// A rendered sound handed to the mixer.
///
/// macroquad stops a sound the moment its handle is dropped, so a fire-and-
/// forget one-shot has to be held until it has finished playing — hence the
/// deadline rather than dropping it straight after `play_sound`.
struct Live {
    _sound: Sound,
    until: f64,
}

/// Which effect to play.
#[derive(Clone, Copy)]
enum Effect {
    Shoot,
    Footstep,
}

/// The local player's ears: the pose the world is being drawn from.
#[derive(Clone, Copy)]
pub struct Listener {
    pub pos: Vec2,
    pub angle: f32,
}

/// How far one player has walked since their last footstep.
struct Stride {
    last_pos: Vec2,
    walked: f32,
}

/// Everything needed to render one triggered sound into stereo.
#[derive(Clone, Copy)]
struct Placement {
    left: f32,
    right: f32,
    /// Delay on the far ear, in samples. Positive delays the *left* ear (the
    /// source is to the right) and negative the right.
    itd: i32,
    /// Low-pass cutoff in Hz; `None` leaves the clip unfiltered.
    cutoff: Option<f32>,
}

impl Placement {
    /// Dead centre and unfiltered — for our own weapon, which is not somewhere
    /// else in the maze.
    fn centred(gain: f32) -> Placement {
        Placement {
            left: gain,
            right: gain,
            itd: 0,
            cutoff: None,
        }
    }

    /// Work out how a sound at `source` should reach `listener`, or `None` if
    /// it is too far away or too muffled to be worth rendering.
    fn for_source(
        source: Vec2,
        listener: Listener,
        maze: &Maze,
        gain: f32,
        range: f32,
        occludes: bool,
    ) -> Option<Placement> {
        let to_source = source - listener.pos;
        let dist = to_source.length();
        let mut volume = gain * distance_gain(dist, range);
        if volume < MIN_AUDIBLE {
            return None;
        }

        // Listener-relative axes. `front` is how much the source lies along the
        // way we are looking, `side` how far to our right — the same basis the
        // renderer builds its camera from, so what you hear right is drawn right.
        let (front, side) = if dist > 1e-4 {
            let dir = to_source * (1.0 / dist);
            (
                dir.dot(Vec2::from_angle(listener.angle)),
                dir.dot(Vec2::from_angle(listener.angle + FRAC_PI_2)),
            )
        } else {
            (1.0, 0.0) // Standing on top of us: call it dead ahead.
        };

        // Constant-power pan: hard left at θ=0, hard right at θ=π/2.
        let theta = ((side + 1.0) * 0.5).clamp(0.0, 1.0) * FRAC_PI_2;
        let mut left = EAR_FLOOR + (1.0 - EAR_FLOOR) * theta.cos();
        let mut right = EAR_FLOOR + (1.0 - EAR_FLOOR) * theta.sin();
        let itd = (side * MAX_ITD_SECS * MIX_RATE as f32).round() as i32;

        // Behind us: shadowed and trimmed, in proportion.
        let behind = (-front).clamp(0.0, 1.0);
        let mut cutoff = None;
        if behind > REAR_CUE_ONSET {
            volume *= 1.0 - REAR_CUT * behind;
            cutoff = Some(REAR_CUTOFF_SIDE + (REAR_CUTOFF_BEHIND - REAR_CUTOFF_SIDE) * behind);
        }

        // Through a wall: muffled much harder, and never *less* than the rear
        // cue already decided.
        if occludes && !line_of_sight(maze, listener.pos, source) {
            volume *= OCCLUDED_GAIN;
            cutoff = Some(cutoff.map_or(OCCLUDED_CUTOFF, |hz| hz.min(OCCLUDED_CUTOFF)));
        }

        if volume < MIN_AUDIBLE {
            return None;
        }
        left *= volume;
        right *= volume;
        Some(Placement {
            left,
            right,
            itd,
            cutoff,
        })
    }
}

pub struct SoundBank {
    shoot: Option<Clip>,
    footstep: Option<Clip>,
    /// Sounds currently playing, held until they finish. See [`Live`].
    live: Vec<Live>,
    /// Per-player stride accumulators, including the local player.
    strides: HashMap<PlayerId, Stride>,
}

impl SoundBank {
    pub fn load() -> SoundBank {
        SoundBank {
            shoot: load_clip("shoot", Trim::Whole),
            footstep: load_clip("footstep", Trim::FirstHit),
            live: Vec::new(),
            strides: HashMap::new(),
        }
    }

    /// Our own gunshot, played straight from the trigger pull rather than from
    /// the server's echo of it, so it lands with no round trip of latency.
    pub async fn play_own_shot(&mut self) {
        self.play(Effect::Shoot, Placement::centred(OWN_SHOT_GAIN))
            .await;
    }

    /// Everything that depends on where things are: incoming gunfire and every
    /// player's footsteps. Call once per frame, after the snapshot has been
    /// applied and with the pose the camera is using.
    pub async fn update(&mut self, net: &mut ClientNet, listener: Listener) {
        let now = get_time();
        self.live.retain(|l| l.until > now);

        for shot in std::mem::take(&mut net.shots_heard) {
            let gain = if shot.hit_me {
                SHOT_GAIN * HIT_GAIN_BOOST
            } else {
                SHOT_GAIN
            };
            // A bullet that reached us had a clear line by definition, so
            // muffling it through a wall would be wrong — and would blunt the
            // one cue that says "turn around".
            let placement = Placement::for_source(
                shot.pos,
                listener,
                &net.maze,
                gain,
                SHOT_RANGE,
                !shot.hit_me,
            );
            if let Some(placement) = placement {
                self.play(Effect::Shoot, placement).await;
            }
        }

        for (pos, own) in self.due_footsteps(net, listener) {
            let placement = if own {
                Some(Placement::centred(OWN_STEP_GAIN))
            } else {
                Placement::for_source(pos, listener, &net.maze, STEP_GAIN, STEP_RANGE, true)
            };
            if let Some(placement) = placement {
                self.play(Effect::Footstep, placement).await;
            }
        }
    }

    /// Advance everyone's stride and report who just planted a foot this frame,
    /// as `(position, is_the_local_player)`.
    fn due_footsteps(&mut self, net: &ClientNet, listener: Listener) -> Vec<(Vec2, bool)> {
        let mut alive: HashSet<PlayerId> = HashSet::new();
        let mut steps = Vec::new();

        for p in &net.players {
            if !p.alive {
                continue; // The dead do not walk.
            }
            alive.insert(p.id);

            let own = p.id == net.my_id;
            // Ours is the predicted pose the camera uses; everyone else is
            // where they are being *drawn*, so sound and picture agree.
            let pos = if own {
                listener.pos
            } else {
                net.interpolated_remote_pose(p).0
            };

            let Some(stride) = self.strides.get_mut(&p.id) else {
                self.strides.insert(
                    p.id,
                    Stride {
                        last_pos: pos,
                        walked: 0.0,
                    },
                );
                continue;
            };

            let moved = (pos - stride.last_pos).length();
            stride.last_pos = pos;
            if moved > TELEPORT_DISTANCE {
                stride.walked = 0.0;
                continue;
            }

            stride.walked += moved;
            if stride.walked >= STEP_DISTANCE {
                // Subtract rather than zero, so the cadence does not drift for
                // players whose stride straddles a frame boundary.
                stride.walked -= STEP_DISTANCE;
                steps.push((pos, own));
            }
        }

        self.strides.retain(|id, _| alive.contains(id));
        steps
    }

    /// Render `effect` through `placement` and hand it to the mixer.
    async fn play(&mut self, effect: Effect, placement: Placement) {
        let clip = match effect {
            Effect::Shoot => self.shoot.as_ref(),
            Effect::Footstep => self.footstep.as_ref(),
        };
        let Some(clip) = clip else {
            return;
        };

        let seconds = clip.seconds();
        let wav = render_stereo_wav(clip, placement);
        let Ok(sound) = load_sound_from_bytes(&wav).await else {
            return;
        };

        // The gains are already in the samples, so the mixer just plays it.
        play_sound(
            &sound,
            PlaySoundParams {
                looped: false,
                volume: 1.0,
            },
        );

        // Under extreme load, retire the oldest rather than grow without bound.
        if self.live.len() >= MAX_LIVE_SOUNDS {
            self.live.remove(0);
        }
        self.live.push(Live {
            _sound: sound,
            until: get_time() + seconds + 0.25,
        });
    }
}

/// Full gain within [`REFERENCE_DIST`], 1/d falloff past it, faded to silence
/// over the last [`EDGE_FADE`] of the range so sounds do not pop in and out.
fn distance_gain(dist: f32, range: f32) -> f32 {
    if dist >= range {
        return 0.0;
    }
    let near = REFERENCE_DIST / REFERENCE_DIST.max(dist);
    let fade = ((range - dist) / (range * EDGE_FADE)).clamp(0.0, 1.0);
    near * fade
}

/// Render a mono clip to a 16-bit stereo WAV with the placement baked in.
///
/// The low-pass is a one-pole filter: gentle, unconditionally stable, and it
/// runs on the mono signal *before* the pan, which is the only order that keeps
/// the two ears from bleeding into each other.
fn render_stereo_wav(clip: &Clip, placement: Placement) -> Vec<u8> {
    let filtered = match placement.cutoff {
        Some(hz) => low_pass(&clip.samples, hz),
        None => clip.samples.clone(),
    };

    // The far ear lags, so the output is longer than the input by that lag.
    let (delay_l, delay_r) = if placement.itd >= 0 {
        (placement.itd as usize, 0)
    } else {
        (0, (-placement.itd) as usize)
    };
    let frames = filtered.len() + delay_l.max(delay_r);

    let mut pcm: Vec<u8> = Vec::with_capacity(frames * 4 + 44);
    write_wav_header(&mut pcm, frames);
    for i in 0..frames {
        let at = |delay: usize| -> f32 {
            i.checked_sub(delay)
                .and_then(|j| filtered.get(j))
                .copied()
                .unwrap_or(0.0)
        };
        let left = at(delay_l) * placement.left * MASTER_GAIN;
        let right = at(delay_r) * placement.right * MASTER_GAIN;
        pcm.extend_from_slice(&to_i16(left).to_le_bytes());
        pcm.extend_from_slice(&to_i16(right).to_le_bytes());
    }
    pcm
}

fn to_i16(sample: f32) -> i16 {
    (sample.clamp(-1.0, 1.0) * i16::MAX as f32) as i16
}

/// One-pole low-pass at `cutoff` Hz.
fn low_pass(samples: &[f32], cutoff: f32) -> Vec<f32> {
    let dt = 1.0 / MIX_RATE as f32;
    let rc = 1.0 / (std::f32::consts::TAU * cutoff.max(20.0));
    let alpha = dt / (rc + dt);

    let mut out = Vec::with_capacity(samples.len());
    let mut y = 0.0;
    for &x in samples {
        y += alpha * (x - y);
        out.push(y);
    }
    out
}

/// Canonical 44-byte WAV header for 16-bit stereo PCM at [`MIX_RATE`].
fn write_wav_header(out: &mut Vec<u8>, frames: usize) {
    let data_len = (frames * 2 * 2) as u32;
    let channels: u16 = 2;
    let bits: u16 = 16;
    let block_align = channels * bits / 8;
    let byte_rate = MIX_RATE * block_align as u32;

    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // PCM header size
    out.extend_from_slice(&1u16.to_le_bytes()); // format: PCM
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&MIX_RATE.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
}

/// Cut a single hit out of a clip that may hold several.
///
/// Footstep assets are almost always a recording of somebody *walking* — four
/// or five steps with gaps between them. Playing all of it on every stride
/// would stack eight seconds of audio on top of itself. So we find where the
/// first step starts, follow it until the sound has died away for long enough
/// to be a gap, and keep that.
///
/// If no clear gap is found (a continuous drone, or a genuinely single sample)
/// this falls back to [`MAX_STEP_SECS`], which is still short enough to trigger
/// repeatedly without smearing.
fn first_hit(samples: Vec<f32>) -> Vec<f32> {
    let peak = samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    if peak <= 0.0 {
        return samples;
    }

    let max_len = (MAX_STEP_SECS * MIX_RATE as f32) as usize;
    let gap_len = (STEP_GAP_SECS * MIX_RATE as f32) as usize;
    let onset_level = peak * ONSET_LEVEL;
    let decay_level = peak * DECAY_LEVEL;

    let Some(start) = samples.iter().position(|s| s.abs() >= onset_level) else {
        return samples;
    };

    // Walk forward until the signal has been under the decay threshold for a
    // whole gap's worth of samples — that is the space before the next step.
    let mut quiet = 0usize;
    let mut end = samples.len();
    for (i, s) in samples.iter().enumerate().skip(start) {
        if s.abs() < decay_level {
            quiet += 1;
            if quiet >= gap_len {
                end = i + 1;
                break;
            }
        } else {
            quiet = 0;
        }
        if i - start >= max_len {
            end = i + 1;
            break;
        }
    }

    let min_end = (start + (MIN_STEP_SECS * MIX_RATE as f32) as usize).min(samples.len());
    let mut hit = samples[start..end.max(min_end)].to_vec();
    fade_out(&mut hit);
    hit
}

/// Ramp the last few milliseconds down to zero, so a cut does not click.
fn fade_out(samples: &mut [f32]) {
    let fade = ((FADE_SECS * MIX_RATE as f32) as usize).min(samples.len());
    if fade == 0 {
        return;
    }
    let start = samples.len() - fade;
    for (i, s) in samples[start..].iter_mut().enumerate() {
        *s *= 1.0 - (i as f32 / fade as f32);
    }
}

/// Try `<dir>/<name>.<ext>` across every candidate location, decoding the first
/// one that exists.
fn load_clip(name: &str, trim: Trim) -> Option<Clip> {
    for dir in SEARCH_DIRS {
        for ext in EXTENSIONS {
            let path = format!("{dir}/{name}.{ext}");
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            match decode_mono(&bytes) {
                Ok(samples) => {
                    let original = samples.len() as f32 / MIX_RATE as f32;
                    let mut samples = match trim {
                        Trim::FirstHit => first_hit(samples),
                        Trim::Whole => samples,
                    };
                    samples.truncate((MAX_CLIP_SECS * MIX_RATE as f32) as usize);

                    let kept = samples.len() as f32 / MIX_RATE as f32;
                    if kept < original - 0.01 {
                        println!(
                            "[audio] {path} is {original:.1}s — using {kept:.2}s of it \
                             (effects are triggered one at a time)"
                        );
                    }
                    return Some(Clip { samples });
                }
                Err(err) => println!("[audio] {path} could not be decoded: {err}"),
            }
        }
    }
    println!("[audio] no {name}.wav/.ogg/.mp3 in client/assets/sounds — that effect is muted");
    None
}

/// Decode any supported container to mono samples at [`MIX_RATE`].
///
/// Mono because spatialisation needs a single signal to place; whatever stereo
/// image the source had would be overwritten by the pan anyway.
fn decode_mono(bytes: &[u8]) -> Result<Vec<f32>, String> {
    use symphonia::core::formats::probe::Hint;
    use symphonia::core::formats::{FormatOptions, TrackType};
    use symphonia::core::io::MediaSourceStream;

    let source = Box::new(std::io::Cursor::new(bytes.to_vec()));
    let stream = MediaSourceStream::new(source, Default::default());
    let mut format = symphonia::default::get_probe()
        .probe(
            &Hint::new(),
            stream,
            FormatOptions::default(),
            Default::default(),
        )
        .map_err(|e| e.to_string())?;

    let track = format
        .default_track(TrackType::Audio)
        .ok_or("no audio track")?;
    let track_id = track.id;
    let params = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .ok_or("no audio codec parameters")?;
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(params, &Default::default())
        .map_err(|e| e.to_string())?;

    let mut mono: Vec<f32> = Vec::new();
    let mut interleaved: Vec<f32> = Vec::new();
    let mut rate = MIX_RATE;

    while let Some(packet) = format.next_packet().map_err(|e| e.to_string())? {
        if packet.track_id != track_id {
            continue;
        }
        // A corrupt packet is worth skipping, not worth failing the load over.
        let Ok(decoded) = decoder.decode(&packet) else {
            continue;
        };

        let spec = decoded.spec();
        rate = spec.rate();
        let channels = spec.channels().count().max(1);

        interleaved.resize(decoded.samples_interleaved(), 0.0);
        decoded.copy_to_slice_interleaved(&mut interleaved);
        mono.extend(
            interleaved
                .chunks(channels)
                .map(|frame| frame.iter().sum::<f32>() / channels as f32),
        );
    }

    if mono.is_empty() {
        return Err("decoded to no samples".to_string());
    }
    Ok(resample(mono, rate, MIX_RATE))
}

/// Linear resampling to the mixer's rate. Handing the mixer anything else would
/// put it through a nearest-neighbour pass instead, which audibly buzzes.
fn resample(samples: Vec<f32>, from: u32, to: u32) -> Vec<f32> {
    if from == to || from == 0 || samples.len() < 2 {
        return samples;
    }
    let ratio = to as f64 / from as f64;
    let out_len = (samples.len() as f64 * ratio) as usize;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let src = i as f64 / ratio;
        let j = src as usize;
        let frac = (src - j as f64) as f32;
        let a = samples[j.min(samples.len() - 1)];
        let b = samples[(j + 1).min(samples.len() - 1)];
        out.push(a + (b - a) * frac);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distance_gain_falls_off_and_stops_at_the_edge() {
        assert_eq!(distance_gain(0.0, STEP_RANGE), 1.0, "full gain up close");
        assert_eq!(distance_gain(STEP_RANGE, STEP_RANGE), 0.0, "silent at range");
        assert_eq!(distance_gain(STEP_RANGE + 5.0, STEP_RANGE), 0.0);

        let near = distance_gain(3.0, STEP_RANGE);
        let far = distance_gain(8.0, STEP_RANGE);
        assert!(near > far, "an approaching enemy must get louder");
        assert!(far > 0.0, "still audible well inside the range");
    }

    #[test]
    fn gain_is_continuous_where_the_edge_fade_starts() {
        let start = STEP_RANGE * (1.0 - EDGE_FADE);
        let before = distance_gain(start - 0.01, STEP_RANGE);
        let after = distance_gain(start + 0.01, STEP_RANGE);
        assert!((before - after).abs() < 0.01, "{before} vs {after}");
    }

    /// The listener faces +x (angle 0), so +y is to their right.
    fn listener() -> Listener {
        Listener {
            pos: Vec2::new(5.0, 5.0),
            angle: 0.0,
        }
    }

    fn open_maze() -> Maze {
        shared::maze::level(0)
    }

    #[test]
    fn a_source_to_the_right_is_louder_in_the_right_ear() {
        let p = Placement::for_source(
            Vec2::new(5.0, 8.0),
            listener(),
            &open_maze(),
            1.0,
            SHOT_RANGE,
            false,
        )
        .expect("in range");

        assert!(p.right > p.left, "left {} right {}", p.left, p.right);
        assert!(p.itd > 0, "the left ear should lag behind the right");
    }

    #[test]
    fn left_and_right_are_mirror_images() {
        let maze = open_maze();
        let right = Placement::for_source(
            Vec2::new(5.0, 8.0),
            listener(),
            &maze,
            1.0,
            SHOT_RANGE,
            false,
        )
        .unwrap();
        let left = Placement::for_source(
            Vec2::new(5.0, 2.0),
            listener(),
            &maze,
            1.0,
            SHOT_RANGE,
            false,
        )
        .unwrap();

        assert!((right.left - left.right).abs() < 1e-5);
        assert!((right.right - left.left).abs() < 1e-5);
        assert_eq!(right.itd, -left.itd);
    }

    #[test]
    fn behind_is_muffled_and_quieter_than_in_front() {
        let maze = open_maze();
        let front = Placement::for_source(
            Vec2::new(9.0, 5.0),
            listener(),
            &maze,
            1.0,
            SHOT_RANGE,
            false,
        )
        .unwrap();
        let behind = Placement::for_source(
            Vec2::new(1.0, 5.0),
            listener(),
            &maze,
            1.0,
            SHOT_RANGE,
            false,
        )
        .unwrap();

        // Both are dead centre, so loudness and filtering are the only things
        // telling them apart — which is exactly the point of the rear cue.
        assert!((front.left - front.right).abs() < 1e-5, "front is centred");
        assert!((behind.left - behind.right).abs() < 1e-5, "behind is centred");
        assert!(front.cutoff.is_none(), "nothing in front is shadowed");
        assert!(behind.cutoff.is_some(), "behind must be shadowed");
        assert!(
            behind.left < front.left,
            "behind {} should be quieter than in front {}",
            behind.left,
            front.left
        );
    }

    #[test]
    fn out_of_range_sources_are_not_rendered() {
        let far = Vec2::new(5.0, 5.0 + STEP_RANGE + 1.0);
        assert!(
            Placement::for_source(far, listener(), &open_maze(), 1.0, STEP_RANGE, false).is_none()
        );
    }

    #[test]
    fn rendered_wav_is_stereo_and_the_right_length() {
        let clip = Clip {
            samples: vec![0.5; 1000],
        };
        let placement = Placement {
            left: 1.0,
            right: 0.5,
            itd: 20,
            cutoff: None,
        };

        let wav = render_stereo_wav(&clip, placement);
        let frames = 1000 + 20;
        assert_eq!(wav.len(), 44 + frames * 4, "header plus stereo 16-bit frames");
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");

        // The left ear is delayed, so its first frames are silent while the
        // right ear has already started.
        let first_left = i16::from_le_bytes([wav[44], wav[45]]);
        let first_right = i16::from_le_bytes([wav[46], wav[47]]);
        assert_eq!(first_left, 0, "delayed ear starts silent");
        assert!(first_right != 0, "near ear starts immediately");
    }

    #[test]
    fn low_pass_removes_energy_from_a_fast_signal() {
        // Alternating samples are the fastest signal representable, so a low
        // pass has to flatten them.
        let noisy: Vec<f32> = (0..500).map(|i| if i % 2 == 0 { 1.0 } else { -1.0 }).collect();
        let smoothed = low_pass(&noisy, 500.0);

        let before: f32 = noisy.iter().map(|s| s.abs()).sum();
        let after: f32 = smoothed.iter().map(|s| s.abs()).sum();
        assert!(after < before * 0.2, "before {before} after {after}");
    }

    /// Build a walking loop: `count` bursts of noise separated by silence.
    fn walking_loop(count: usize, hit_secs: f32, gap_secs: f32) -> Vec<f32> {
        let hit = (hit_secs * MIX_RATE as f32) as usize;
        let gap = (gap_secs * MIX_RATE as f32) as usize;
        let mut out = Vec::new();
        for _ in 0..count {
            out.extend((0..hit).map(|i| if i % 2 == 0 { 0.9 } else { -0.9 }));
            out.extend(std::iter::repeat(0.0).take(gap));
        }
        out
    }

    #[test]
    fn one_step_is_cut_out_of_a_walking_loop() {
        let loop_of_five = walking_loop(5, 0.2, 0.3);
        let step = first_hit(loop_of_five.clone());

        let secs = step.len() as f32 / MIX_RATE as f32;
        assert!(
            (0.2..0.3).contains(&secs),
            "expected roughly one 0.2s step, got {secs}s"
        );
        assert!(step.len() < loop_of_five.len() / 4);
        assert_eq!(*step.last().unwrap(), 0.0, "the cut end is faded out");
    }

    #[test]
    fn a_clip_with_no_gap_falls_back_to_the_step_cap() {
        let continuous = walking_loop(1, 2.0, 0.0);
        let step = first_hit(continuous);

        let secs = step.len() as f32 / MIX_RATE as f32;
        assert!(secs <= MAX_STEP_SECS + 0.01, "{secs}s should be capped");
    }

    #[test]
    fn leading_silence_is_dropped() {
        let mut padded = vec![0.0; MIX_RATE as usize / 2]; // half a second of nothing
        padded.extend(walking_loop(2, 0.1, 0.3));

        let step = first_hit(padded);
        assert!(step[0].abs() > 0.5, "should start at the transient");
    }

    #[test]
    fn silence_is_left_alone() {
        let quiet = vec![0.0; 1000];
        assert_eq!(first_hit(quiet).len(), 1000);
    }

    #[test]
    fn resampling_keeps_the_duration() {
        let samples = vec![0.25; 22_050]; // half a second at 44.1 kHz
        let out = resample(samples, 44_100, 22_050);
        assert_eq!(out.len(), 11_025, "half a second at the new rate");
    }
}
