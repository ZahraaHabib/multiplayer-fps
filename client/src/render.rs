//! The raycasting renderer: walls, billboarded players, and the weapon.
//!
//! # Projection
//!
//! Rays are cast at evenly spaced *angles* across the field of view, so screen
//! x is linear in angle (a cylindrical projection). The DDA below walks unit
//! direction vectors, which means the distance it returns is the true
//! **euclidean** distance to the wall — the fisheye curve you would otherwise
//! see is removed by multiplying by `cos(ray_angle - view_angle)` to get the
//! perpendicular distance.
//!
//! Wall height uses a projection distance derived from the horizontal FOV
//! rather than the window height, so the image keeps the same proportions when
//! the window is resized.

use macroquad::prelude::*;

use shared::math::Vec2;
use shared::maze::Maze;
use shared::protocol::PlayerState;
use shared::{MAX_HEALTH, PLAYER_RADIUS};

use crate::input::Weapon;
use crate::net::ClientNet;
use crate::ui_text::{draw_text, measure_text};
use crate::util::{normalize_angle, shortest_angle_diff, smooth_factor};

/// Horizontal field of view in radians (60°).
pub const FOV: f32 = 1.0472;

/// Bounds for the adaptive column count. Fewer columns means chunkier walls but
/// a cheaper frame; the renderer moves between these to hold the frame rate.
const MIN_COLUMNS: usize = 160;
const MAX_COLUMNS: usize = 640;
const DEFAULT_COLUMNS: usize = 400;

/// Drop quality below this frame rate, raise it above that one. The project
/// requires a sustained 50 fps, so we start reacting well before it.
const FPS_FLOOR: f32 = 55.0;
const FPS_HEADROOM: f32 = 58.0;
/// Seconds between quality changes, so the two thresholds cannot oscillate.
const QUALITY_COOLDOWN: f32 = 0.75;

/// How tall a player billboard is, in maze cells.
const SPRITE_HEIGHT: f32 = 0.8;
/// Visual-only slimming factor for capsule impostors.
const CAPSULE_SLIM_FACTOR: f32 = 0.74;
/// Name tags stop drawing past this distance to keep the view readable.
const NAME_TAG_RANGE: f32 = 12.0;
/// Horizon bands used to fake floor/ceiling depth shading.
const GRADIENT_BANDS: usize = 24;

/// Procedurally generated textures, so the client needs no asset files.
pub struct VisualAssets {
    wall: Texture2D,
}

impl VisualAssets {
    pub fn new() -> VisualAssets {
        let mut wall_img = Image::gen_image_color(64, 64, Color::from_rgba(154, 158, 168, 255));
        for y in 0..64u32 {
            for x in 0..64u32 {
                // Bring back clear tiles in a neutral gray palette.
                let tile = ((x / 16) + (y / 16) * 3) % 4;
                let grain = (((x * 11 + y * 7) & 15) as i32) - 8;
                let seam = if x % 16 == 0 || y % 16 == 0 { -10 } else { 0 };
                let base = match tile {
                    0 => 172,
                    1 => 178,
                    2 => 184,
                    _ => 176,
                };
                let v = (base + grain / 3 + seam).clamp(150, 198) as u8;
                let r = v;
                let g = (v as i32 + 2).clamp(0, 255) as u8;
                let b = (v as i32 + 8).clamp(0, 255) as u8;
                let c = Color::from_rgba(r, g, b, 255);
                wall_img.set_pixel(x, y, c);
            }
        }

        let wall = Texture2D::from_image(&wall_img);
        wall.set_filter(FilterMode::Nearest);
        VisualAssets { wall }
    }
}

/// Adaptive render quality: trades ray columns for frame rate.
pub struct Quality {
    pub columns: usize,
    pub avg_fps: f32,
    cooldown: f32,
}

impl Quality {
    pub fn new() -> Quality {
        Quality {
            columns: DEFAULT_COLUMNS,
            avg_fps: 60.0,
            cooldown: QUALITY_COOLDOWN,
        }
    }

    /// Feed the real frame delta once per frame.
    pub fn update(&mut self, dt: f32) {
        let instant_fps = 1.0 / dt.max(1e-4);
        self.avg_fps += (instant_fps - self.avg_fps) * smooth_factor(2.0, dt);

        self.cooldown -= dt;
        if self.cooldown > 0.0 {
            return;
        }

        if self.avg_fps < FPS_FLOOR && self.columns > MIN_COLUMNS {
            self.columns = (self.columns * 3 / 4).max(MIN_COLUMNS);
            self.cooldown = QUALITY_COOLDOWN;
        } else if self.avg_fps > FPS_HEADROOM && self.columns < MAX_COLUMNS {
            self.columns = (self.columns * 5 / 4).min(MAX_COLUMNS);
            self.cooldown = QUALITY_COOLDOWN;
        }
    }
}

/// Distance from the eye to the projection plane, in pixels. Everything scales
/// off this, which is what keeps the geometry consistent across window sizes.
fn projection_distance(screen_w: f32) -> f32 {
    (screen_w * 0.5) / (FOV * 0.5).tan()
}

struct RayHit {
    /// Euclidean distance from the eye to the wall face.
    dist: f32,
    /// True when the ray entered through a horizontal (north/south) face.
    side_is_y: bool,
    /// Horizontal texture coordinate across the wall face, in [0, 1).
    wall_u: f32,
}

/// Digital differential analyser: step cell by cell along the ray until we land
/// in a wall. Out-of-bounds reads as wall, so this always terminates at the
/// maze border.
fn cast_ray(maze: &Maze, pos: Vec2, angle: f32) -> RayHit {
    let ray_dir_x = angle.cos();
    let ray_dir_y = angle.sin();

    let mut map_x = pos.x.floor() as i32;
    let mut map_y = pos.y.floor() as i32;

    let delta_dist_x = if ray_dir_x.abs() < f32::EPSILON {
        f32::MAX
    } else {
        (1.0 / ray_dir_x).abs()
    };
    let delta_dist_y = if ray_dir_y.abs() < f32::EPSILON {
        f32::MAX
    } else {
        (1.0 / ray_dir_y).abs()
    };

    let (step_x, mut side_dist_x) = if ray_dir_x < 0.0 {
        (-1, (pos.x - map_x as f32) * delta_dist_x)
    } else {
        (1, (map_x as f32 + 1.0 - pos.x) * delta_dist_x)
    };

    let (step_y, mut side_dist_y) = if ray_dir_y < 0.0 {
        (-1, (pos.y - map_y as f32) * delta_dist_y)
    } else {
        (1, (map_y as f32 + 1.0 - pos.y) * delta_dist_y)
    };

    let mut side_is_y = false;
    let mut hit = false;

    // Bounded so a malformed maze can never hang the render thread.
    for _ in 0..1024 {
        if side_dist_x < side_dist_y {
            side_dist_x += delta_dist_x;
            map_x += step_x;
            side_is_y = false;
        } else {
            side_dist_y += delta_dist_y;
            map_y += step_y;
            side_is_y = true;
        }

        if maze.is_wall(map_x, map_y) {
            hit = true;
            break;
        }
    }

    if !hit {
        return RayHit {
            dist: 1000.0,
            side_is_y,
            wall_u: 0.0,
        };
    }

    let mut dist = if !side_is_y {
        (map_x as f32 - pos.x + (1 - step_x) as f32 * 0.5) / ray_dir_x
    } else {
        (map_y as f32 - pos.y + (1 - step_y) as f32 * 0.5) / ray_dir_y
    };
    if dist < 0.0001 {
        dist = 0.0001;
    }

    let mut wall_u = if !side_is_y {
        (pos.y + dist * ray_dir_y).fract()
    } else {
        (pos.x + dist * ray_dir_x).fract()
    }
    .rem_euclid(1.0);

    // Mirror the texture on the two faces we approach from behind, so the
    // brick pattern runs the same way around every block instead of flipping
    // at the corners.
    let mirrored = (!side_is_y && ray_dir_x > 0.0) || (side_is_y && ray_dir_y < 0.0);
    if mirrored {
        wall_u = 1.0 - wall_u;
    }

    RayHit {
        dist,
        side_is_y,
        wall_u,
    }
}

pub fn draw_world(
    assets: &VisualAssets,
    quality: &Quality,
    net: &ClientNet,
    me: &PlayerState,
    weapon: &Weapon,
) {
    let sw = screen_width();
    let sh = screen_height();
    let horizon = sh * 0.5;
    let proj = projection_distance(sw);
    let columns = quality.columns;

    draw_sky_and_floor(sw, sh, horizon);

    // Perpendicular distance of the wall in each column, used to occlude
    // sprites per column rather than per sprite.
    let mut depth = vec![f32::MAX; columns];
    draw_walls(assets, &net.maze, me, sw, sh, horizon, proj, columns, &mut depth);
    draw_players(assets, net, me, sw, horizon, proj, columns, &depth);
    draw_weapon(sw, sh, weapon);
}

/// Flat sky and floor with a few bands of gradient towards the horizon — a
/// cheap depth cue that costs a couple of dozen rectangles instead of a
/// per-pixel floor cast.
fn draw_sky_and_floor(sw: f32, sh: f32, horizon: f32) {
    let band_h = horizon / GRADIENT_BANDS as f32;
    for i in 0..GRADIENT_BANDS {
        let t = i as f32 / GRADIENT_BANDS as f32;

        let sky = 0.78 + 0.22 * t;
        draw_rectangle(
            0.0,
            i as f32 * band_h,
            sw,
            band_h + 1.0,
            Color::new(0.34 * sky, 0.40 * sky, 0.52 * sky, 1.0),
        );

        let floor = 1.0 - 0.22 * t;
        draw_rectangle(
            0.0,
            sh - (i as f32 + 1.0) * band_h,
            sw,
            band_h + 1.0,
            Color::new(0.18 * floor, 0.18 * floor, 0.21 * floor, 1.0),
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_walls(
    assets: &VisualAssets,
    maze: &Maze,
    me: &PlayerState,
    sw: f32,
    sh: f32,
    horizon: f32,
    proj: f32,
    columns: usize,
    depth: &mut [f32],
) {
    let col_w = sw / columns as f32;
    let tex_w = assets.wall.width();
    let tex_h = assets.wall.height();

    for col in 0..columns {
        // Sample through the middle of the column so the image is centred.
        let t = (col as f32 + 0.5) / columns as f32;
        let ray_angle = normalize_angle(me.angle - FOV * 0.5 + t * FOV);
        let hit = cast_ray(maze, me.pos, ray_angle);

        // Euclidean -> perpendicular: this is the fisheye correction.
        let perp = (hit.dist * (ray_angle - me.angle).cos()).max(0.0001);
        depth[col] = perp;

        let wall_h = proj / perp;
        let y = horizon - wall_h * 0.5;

        // Distance shading plus a constant darkening of the north/south faces,
        // which is what gives flat-shaded corners their readable edge.
        let brightness = (1.0 / (1.0 + perp * 0.07)).clamp(0.24, 1.0);
        let side = if hit.side_is_y { 0.82 } else { 1.0 };
        let c = 255.0 * brightness * side;
        let color = Color::from_rgba(c as u8, (c * 0.99) as u8, (c * 1.0) as u8, 255);

        // Snap to integer texel columns to avoid sub-texel shimmer while the
        // camera moves ("swimming" walls).
        let src_x = (hit.wall_u * tex_w).floor().clamp(0.0, tex_w - 1.0);
        draw_texture_ex(
            &assets.wall,
            col as f32 * col_w,
            y,
            color,
            DrawTextureParams {
                source: Some(Rect::new(src_x, 0.0, 1.0, tex_h)),
                dest_size: Some(vec2(col_w.max(1.0), wall_h.min(sh * 6.0))),
                ..Default::default()
            },
        );
    }
}

/// Draw every other player as a billboard, clipped against the wall depth
/// buffer one column at a time so a player standing behind a corner is only
/// *partly* hidden instead of popping in and out all at once.
#[allow(clippy::too_many_arguments)]
fn draw_players(
    _assets: &VisualAssets,
    net: &ClientNet,
    me: &PlayerState,
    sw: f32,
    horizon: f32,
    proj: f32,
    columns: usize,
    depth: &[f32],
) {
    // Resolve interpolated positions once, then sort far to near so nearer
    // impostors paint over further ones.
    let mut visible: Vec<(Vec2, &PlayerState)> = net
        .players
        .iter()
        .filter(|p| p.id != me.id && p.alive)
        .map(|p| (net.interpolated_remote_pose(p).0, p))
        .collect();
    visible.sort_by(|a, b| {
        let da = (a.0 - me.pos).length_sq();
        let db = (b.0 - me.pos).length_sq();
        db.partial_cmp(&da).unwrap_or(std::cmp::Ordering::Equal)
    });

    let col_w = sw / columns as f32;

    for (pos, p) in visible {
        let rel = pos - me.pos;
        let dist = rel.length().max(0.001);
        let diff = shortest_angle_diff(rel.y.atan2(rel.x), me.angle);

        // Cull behind the camera and well outside the view before doing work.
        if diff.abs() > FOV * 0.5 + 0.35 {
            continue;
        }

        let perp = (dist * diff.cos()).max(0.001);
        let size = (proj / perp) * SPRITE_HEIGHT;
        // Keep the rendered capsule width aligned with the server-side hit
        // radius so perceived hits and authoritative hits match.
        let hitbox_width_ratio = (PLAYER_RADIUS * 2.0) / SPRITE_HEIGHT;
        let width = size * hitbox_width_ratio * CAPSULE_SLIM_FACTOR;
        let center_x = ((diff / FOV) + 0.5) * sw;
        let left = center_x - width * 0.5;

        // Viewer position relative to the target's facing, used to place the
        // face patch so we can tell where the target is looking.
        let to_view = (me.pos - pos).normalized();
        let target_forward = Vec2::from_angle(p.angle);
        let target_right = Vec2::from_angle(p.angle + std::f32::consts::FRAC_PI_2);
        let side_view = to_view.dot(target_right).clamp(-1.0, 1.0);
        let front_view = to_view.dot(target_forward).clamp(-1.0, 1.0);

        // Keep characters planted on the floor plane instead of vertically
        // centering them around the horizon (which causes a floating look).
        let foot_y = horizon + proj * (0.5 / perp);
        let top = foot_y - size;

        let shade = (1.0 / (1.0 + perp * 0.06)).clamp(0.3, 1.0);
        let cap_r = width * 0.5;
        let cap_top_cy = top + cap_r;
        let cap_bottom_cy = foot_y - cap_r;
        if cap_bottom_cy <= cap_top_cy {
            continue;
        }

        let first = ((left / col_w).floor() as i32).clamp(0, columns as i32 - 1);
        let last = ((left + width) / col_w).ceil() as i32;
        let last = last.clamp(0, columns as i32 - 1);

        let mut any_visible = false;
        for col in first..=last {
            let idx = col as usize;
            if perp >= depth[idx] {
                continue; // This slice is behind a wall.
            }

            let x = col as f32 * col_w;
            let x_mid = x + col_w * 0.5;
            let dx = (x_mid - center_x).abs();
            if dx > cap_r {
                continue;
            }

            let dy = (cap_r * cap_r - dx * dx).sqrt();
            let body_top = cap_top_cy;
            let body_bottom = cap_bottom_cy;
            let y_top = body_top - dy;
            let y_bottom = body_bottom + dy;
            let h = (y_bottom - y_top).max(0.0);
            if h < 1.0 {
                continue;
            }

            any_visible = true;

            let normal = (dx / cap_r).clamp(0.0, 1.0);
            let side = 1.0 - normal * 0.34;
            let body_col = Color::new(0.72 * shade * side, 0.42 * shade * side, 0.30 * shade * side, 1.0);
            draw_rectangle(x, y_top, col_w.max(1.0), h, body_col);

            // Face exists only on the front hemisphere. From side/back views
            // it vanishes instead of sticking to the screen-facing side.
            if front_view > 0.14 {
                let front_alpha = ((front_view - 0.14) / 0.86).clamp(0.0, 1.0);
                let head_rx = cap_r * (0.12 + 0.24 * front_alpha);
                let head_ry = cap_r * (0.24 + 0.12 * front_alpha);
                let head_cx = center_x + side_view * cap_r * 0.18;
                let head_dx = (x_mid - head_cx).abs();

                if head_dx <= head_rx {
                    let nx = head_dx / head_rx;
                    let head_dy = (1.0 - nx * nx).sqrt() * head_ry;
                    let head_cy = cap_top_cy - cap_r * 0.05;
                    let head_top = (head_cy - head_dy).max(y_top);
                    let head_bottom = (head_cy + head_dy).min(y_bottom);
                    if head_bottom > head_top {
                        let face_brightness = 0.88 + 0.12 * front_alpha;
                        let head_col = Color::new(
                            0.92 * shade * side * face_brightness,
                            0.82 * shade * side * face_brightness,
                            0.68 * shade * side * face_brightness,
                            1.0,
                        );
                        draw_rectangle(
                            x,
                            head_top,
                            col_w.max(1.0),
                            head_bottom - head_top,
                            head_col,
                        );
                    }
                }
            }

            // Center belt seam to give the capsule a cleaner 3D read.
            let belt_y = y_top + h * 0.58;
            draw_rectangle(
                x,
                belt_y,
                col_w.max(1.0),
                (h * 0.06).max(1.0),
                Color::new(0.22 * shade * side, 0.24 * shade * side, 0.28 * shade * side, 0.85),
            );
        }

        if any_visible && perp < NAME_TAG_RANGE {
            draw_name_tag(p, center_x, top, size);
        }
    }
}

fn draw_name_tag(p: &PlayerState, center_x: f32, top: f32, size: f32) {
    let font_size = (size * 0.16).clamp(12.0, 26.0);
    let metrics = measure_text(&p.name, None, font_size as u16, 1.0);
    let text_y = top - 10.0;
    draw_text(
        &p.name,
        center_x - metrics.width * 0.5,
        text_y,
        font_size,
        Color::from_rgba(240, 240, 250, 220),
    );

    // Health bar directly under the name.
    let bar_w = (size * 0.6).clamp(24.0, 160.0);
    let bar_h = (font_size * 0.22).max(3.0);
    let frac = p.health as f32 / MAX_HEALTH as f32;
    draw_rectangle(
        center_x - bar_w * 0.5,
        text_y + 4.0,
        bar_w,
        bar_h,
        Color::from_rgba(20, 20, 24, 190),
    );
    draw_rectangle(
        center_x - bar_w * 0.5,
        text_y + 4.0,
        bar_w * frac.clamp(0.0, 1.0),
        bar_h,
        Color::from_rgba(80, 224, 150, 230),
    );
}

/// A simple first-person weapon so the viewport reads as an FPS, with a muzzle
/// flash driven by the local weapon model.
fn draw_weapon(sw: f32, sh: f32, weapon: &Weapon) {
    let cx = sw * 0.5;
    let scale = (sh / 720.0).clamp(0.7, 2.0);
    // Recoil: the gun sits lower for a moment after each shot.
    let recoil = weapon.flash * 90.0 * scale;
    let base_y = sh + recoil;

    let barrel_w = 26.0 * scale;
    let barrel_h = 150.0 * scale;
    let body_w = 78.0 * scale;
    let body_h = 110.0 * scale;

    draw_rectangle(
        cx - body_w * 0.5,
        base_y - body_h,
        body_w,
        body_h,
        Color::from_rgba(30, 33, 41, 255),
    );
    draw_rectangle(
        cx - body_w * 0.5,
        base_y - body_h,
        body_w,
        8.0 * scale,
        Color::from_rgba(84, 95, 116, 255),
    );
    draw_rectangle(
        cx - barrel_w * 0.5,
        base_y - barrel_h,
        barrel_w,
        barrel_h,
        Color::from_rgba(66, 72, 86, 255),
    );
    draw_rectangle(
        cx - barrel_w * 0.5,
        base_y - barrel_h,
        barrel_w,
        6.0 * scale,
        Color::from_rgba(124, 136, 154, 255),
    );

    if weapon.flash > 0.0 {
        let a = (weapon.flash / 0.07).clamp(0.0, 1.0);
        let r = 30.0 * scale * (0.6 + a * 0.6);
        draw_circle(
            cx,
            base_y - barrel_h,
            r,
            Color::new(1.0, 0.85, 0.45, 0.75 * a),
        );
        draw_circle(
            cx,
            base_y - barrel_h,
            r * 0.5,
            Color::new(1.0, 0.97, 0.85, 0.9 * a),
        );
    }
}
