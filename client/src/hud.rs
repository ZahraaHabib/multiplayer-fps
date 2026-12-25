//! Heads-up display: minimap, FPS counter, vitals, kill feed, scoreboard and
//! the full-screen overlays (damage flash, respawn, pause, connection loss).
//!
//! Every function here draws and nothing else — all state lives in
//! [`ClientNet`], [`Controls`] or the small [`HudState`] below.

use macroquad::prelude::*;

use shared::protocol::PlayerState;
use shared::{KILLS_TO_WIN, MAX_HEALTH};

use crate::input::{Controls, Weapon, MAG_SIZE};
use crate::net::{ClientNet, FeedKind};
use crate::render::{Quality, FOV};
use crate::ui_text::{draw_text, measure_text};

/// The frame rate the project requires us to stay above.
const FPS_TARGET: i32 = 50;

const PANEL_BG: Color = Color::new(0.04, 0.05, 0.08, 0.78);
const PANEL_EDGE: Color = Color::new(0.33, 0.42, 0.54, 0.92);
const PANEL_GLOW: Color = Color::new(0.24, 0.76, 0.69, 0.14);
const TEXT_DIM: Color = Color::new(0.78, 0.84, 0.92, 1.0);
const TEXT_MID: Color = Color::new(0.62, 0.69, 0.79, 0.95);
const ACCENT_WARM: Color = Color::new(0.96, 0.88, 0.70, 1.0);
const ACCENT_COOL: Color = Color::new(0.31, 0.82, 0.75, 1.0);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MinimapSize {
    Small,
    Large,
    Hidden,
}

impl MinimapSize {
    pub fn next(self) -> MinimapSize {
        match self {
            MinimapSize::Small => MinimapSize::Large,
            MinimapSize::Large => MinimapSize::Hidden,
            MinimapSize::Hidden => MinimapSize::Small,
        }
    }

    fn pixels(self) -> f32 {
        match self {
            MinimapSize::Small => 200.0,
            MinimapSize::Large => 380.0,
            MinimapSize::Hidden => 0.0,
        }
    }
}

/// Purely presentational client state that does not belong to the network or
/// input layers.
pub struct HudState {
    pub minimap: MinimapSize,
    pub show_scoreboard: bool,
    pub paused: bool,
}

impl HudState {
    pub fn new() -> HudState {
        HudState {
            minimap: MinimapSize::Small,
            show_scoreboard: false,
            paused: false,
        }
    }
}

/// The whole maze, every player, and where the local player is looking.
pub fn draw_minimap(net: &ClientNet, me: &PlayerState, size: MinimapSize) {
    let map_px = size.pixels();
    if map_px <= 0.0 {
        return;
    }

    let maze = &net.maze;
    let pad = 14.0;
    // Keep cells square whatever the maze's aspect ratio, so a wide level is
    // not stretched into the box.
    let cell = (map_px / maze.width.max(1) as f32).min(map_px / maze.height.max(1) as f32);
    let map_w = cell * maze.width as f32;
    let map_h = cell * maze.height as f32;
    let base_x = pad;
    let base_y = pad;

    draw_panel(base_x - 12.0, base_y - 12.0, map_w + 24.0, map_h + 44.0, true);

    for y in 0..maze.height {
        for x in 0..maze.width {
            let color = if maze.is_wall(x as i32, y as i32) {
                Color::from_rgba(105, 113, 128, 230)
            } else {
                Color::from_rgba(20, 26, 36, 170)
            };
            draw_rectangle(
                base_x + x as f32 * cell,
                base_y + y as f32 * cell,
                cell,
                cell,
                color,
            );
        }
    }

    let to_screen = |p: shared::math::Vec2| (base_x + p.x * cell, base_y + p.y * cell);
    let dot_r = (cell * 0.3).max(2.5);

    for p in net.players.iter().filter(|p| p.alive) {
        if p.id == me.id {
            continue;
        }
        let (pos, angle) = net.interpolated_remote_pose(p);
        let (px, py) = to_screen(pos);
        draw_circle(px, py, dot_r, Color::from_rgba(255, 100, 88, 230));
        // Short whisker showing which way they face.
        draw_line(
            px,
            py,
            px + angle.cos() * cell * 0.9,
            py + angle.sin() * cell * 0.9,
            1.5,
            Color::from_rgba(255, 160, 150, 200),
        );
    }

    // Local player last so it is never hidden under someone else.
    let (my_x, my_y) = to_screen(me.pos);
    let cone = cell * 3.5;
    for edge in [-0.5, 0.5] {
        let a = me.angle + FOV * edge;
        draw_line(
            my_x,
            my_y,
            my_x + a.cos() * cone,
            my_y + a.sin() * cone,
            1.5,
            Color::new(0.35, 0.95, 0.55, 0.35),
        );
    }
    draw_circle(my_x, my_y, dot_r * 1.15, Color::from_rgba(40, 220, 100, 255));
    draw_line(
        my_x,
        my_y,
        my_x + me.angle.cos() * cell * 1.4,
        my_y + me.angle.sin() * cell * 1.4,
        2.0,
        Color::from_rgba(220, 255, 220, 255),
    );

    let label = format!("{} ({}x{})", maze.name, maze.width, maze.height);
    draw_text(&label, base_x, base_y + map_h + 28.0, 20.0, TEXT_DIM);
}

/// Always-visible frame counter, top right, plus the adaptive column count so
/// it is obvious when the renderer has traded detail for speed.
pub fn draw_fps(quality: &Quality) {
    let fps = get_fps();
    let text = format!("FPS {fps}");
    let metrics = measure_text(&text, None, 28, 1.0);
    let color = if fps >= FPS_TARGET {
        Color::from_rgba(255, 246, 180, 255)
    } else {
        Color::from_rgba(255, 120, 120, 255)
    };
    let box_w = (metrics.width + 28.0).max(136.0);
    draw_panel(screen_width() - box_w - 16.0, 14.0, box_w, 74.0, false);
    draw_text(&text, screen_width() - metrics.width - 30.0, 42.0, 28.0, color);

    let detail = format!("avg {:.0} fps", quality.avg_fps);
    let dm = measure_text(&detail, None, 18, 1.0);
    draw_text(
        &detail,
        screen_width() - dm.width - 30.0,
        66.0,
        18.0,
        TEXT_MID,
    );

    if fps < FPS_TARGET {
        let warn = format!("below {FPS_TARGET} fps target");
        let wm = measure_text(&warn, None, 18, 1.0);
        draw_text(
            &warn,
            screen_width() - wm.width - 30.0,
            88.0,
            18.0,
            Color::from_rgba(255, 150, 150, 255),
        );
    }
}

/// Vitals bar: health, ammo, score, and connection status.
pub fn draw_vitals(net: &ClientNet, me: &PlayerState, controls: &Controls) {
    let sw = screen_width();
    let sh = screen_height();
    let bar_h = 80.0;
    let y0 = sh - bar_h;
    draw_rectangle(0.0, y0, sw, bar_h, Color::new(0.01, 0.02, 0.04, 0.64));
    draw_rectangle(0.0, y0, sw, 2.0, Color::new(1.0, 1.0, 1.0, 0.06));

    draw_panel(12.0, y0 + 10.0, 286.0, 58.0, false);
    draw_panel(312.0, y0 + 10.0, 156.0, 58.0, false);
    draw_panel(482.0, y0 + 10.0, (sw - 494.0).max(280.0), 58.0, false);

    // --- health ---------------------------------------------------------
    let hp = me.health as f32 / MAX_HEALTH as f32;
    let hp_color = if hp > 0.6 {
        Color::from_rgba(96, 220, 128, 255)
    } else if hp > 0.3 {
        Color::from_rgba(240, 196, 88, 255)
    } else {
        Color::from_rgba(232, 84, 76, 255)
    };
    draw_text("HEALTH", 28.0, y0 + 31.0, 18.0, TEXT_MID);
    draw_rectangle(28.0, y0 + 39.0, 206.0, 12.0, Color::from_rgba(22, 26, 34, 255));
    draw_rectangle(28.0, y0 + 39.0, 206.0 * hp.clamp(0.0, 1.0), 12.0, hp_color);
    draw_text(&format!("{}", me.health), 244.0, y0 + 51.0, 24.0, hp_color);

    // --- ammo -----------------------------------------------------------
    let weapon = &controls.weapon;
    let ammo_row_y = y0 + 37.0;
    draw_text("AMMO", 328.0, ammo_row_y, 16.0, TEXT_MID);
    let ammo_color = if weapon.mag == 0 {
        Color::from_rgba(232, 84, 76, 255)
    } else {
        Color::from_rgba(235, 235, 245, 255)
    };
    draw_text(
        &format!("{:>2} / {}", weapon.mag, weapon.reserve),
        374.0,
        ammo_row_y,
        19.0,
        ammo_color,
    );
    if weapon.reloading > 0.0 {
        draw_rectangle(328.0, y0 + 50.0, 112.0, 4.0, Color::from_rgba(30, 32, 40, 255));
        draw_rectangle(
            328.0,
            y0 + 50.0,
            112.0 * weapon.reload_progress(),
            4.0,
            Color::from_rgba(240, 196, 88, 255),
        );
    } else if weapon.mag < MAG_SIZE {
        draw_text("R to reload", 328.0, y0 + 60.0, 13.0, TEXT_MID);
    }

    // --- session summary ------------------------------------------------
    let player_count = net.players.len();
    let summary = format!(
        "Username: {}   Players: {}",
        net.my_name,
        player_count,
    );
    draw_text(&summary, 500.0, y0 + 40.0, 21.0, ACCENT_WARM);

    let key_h = 22.0;
    let key_y = y0 + 22.0;
    let key_w = 44.0;
    let between_group = 18.0;
    let key_label_gap = 8.0;

    let tab_label = "scores";
    let esc_label = "menu";
    let tab_label_w = measure_text(tab_label, None, 17, 1.0).width;
    let esc_label_w = measure_text(esc_label, None, 17, 1.0).width;

    let tab_group_w = key_w + key_label_gap + tab_label_w;
    let esc_group_w = key_w + key_label_gap + esc_label_w;
    let total_hints_w = tab_group_w + between_group + esc_group_w;
    let hints_x = sw - 28.0 - total_hints_w;

    let tab_x = hints_x;
    draw_rectangle(tab_x, key_y, key_w, key_h, Color::new(0.12, 0.17, 0.24, 0.92));
    draw_rectangle_lines(tab_x, key_y, key_w, key_h, 2.0, PANEL_EDGE);
    let tab_m = measure_text("Tab", None, 16, 1.0);
    draw_text("Tab", tab_x + (key_w - tab_m.width) * 0.5, y0 + 39.0, 16.0, TEXT_DIM);
    draw_text(tab_label, tab_x + key_w + key_label_gap, y0 + 39.0, 17.0, TEXT_MID);

    let esc_x = tab_x + tab_group_w + between_group;
    draw_rectangle(esc_x, key_y, key_w, key_h, Color::new(0.12, 0.17, 0.24, 0.92));
    draw_rectangle_lines(esc_x, key_y, key_w, key_h, 2.0, PANEL_EDGE);
    let esc_m = measure_text("Esc", None, 16, 1.0);
    draw_text("Esc", esc_x + (key_w - esc_m.width) * 0.5, y0 + 39.0, 16.0, TEXT_DIM);
    draw_text(esc_label, esc_x + key_w + key_label_gap, y0 + 39.0, 17.0, TEXT_MID);
}

/// Centre crosshair. Opens up while reloading so the weapon state is readable
/// without looking away from the middle of the screen.
pub fn draw_crosshair(weapon: &Weapon) {
    let cx = screen_width() * 0.5;
    let cy = screen_height() * 0.5;
    let gap = 5.0 + (1.0 - weapon.reload_progress()) * 14.0;
    let len = 9.0;
    let color = if weapon.mag == 0 {
        Color::new(0.91, 0.33, 0.30, 0.9)
    } else {
        Color::new(0.9, 0.95, 1.0, 0.8)
    };

    draw_line(cx - gap - len, cy, cx - gap, cy, 2.0, color);
    draw_line(cx + gap, cy, cx + gap + len, cy, 2.0, color);
    draw_line(cx, cy - gap - len, cx, cy - gap, 2.0, color);
    draw_line(cx, cy + gap, cx, cy + gap + len, 2.0, color);
    draw_circle(cx, cy, 1.5, color);
}

/// Recent kills, joins and level changes, fading out over a few seconds.
pub fn draw_kill_feed(net: &ClientNet) {
    let x = screen_width() - 16.0;
    let mut y = 108.0;
    for entry in net.feed.iter().rev() {
        let alpha = entry.opacity();
        if alpha <= 0.0 {
            continue;
        }
        let base = match entry.kind {
            FeedKind::Personal => Color::new(1.0, 0.85, 0.45, alpha),
            FeedKind::Kill => Color::new(0.92, 0.94, 1.0, alpha * 0.9),
            FeedKind::Join => Color::new(0.65, 0.78, 0.95, alpha * 0.85),
            FeedKind::Level => Color::new(0.6, 0.95, 0.75, alpha),
        };
        let metrics = measure_text(&entry.text, None, 20, 1.0);
        draw_rectangle(
            x - metrics.width - 20.0,
            y - 18.0,
            metrics.width + 16.0,
            24.0,
            Color::new(0.03, 0.04, 0.06, alpha * 0.55),
        );
        draw_text(&entry.text, x - metrics.width, y, 20.0, base);
        y += 24.0;
    }
}

/// Full scoreboard, shown while Tab is held.
pub fn draw_scoreboard(net: &ClientNet) {
    let rows = net.scoreboard();
    let sw = screen_width();
    let width = 560.0f32.min(sw - 60.0);
    let height = 78.0 + rows.len() as f32 * 28.0;
    let x = (sw - width) * 0.5;
    let y = (screen_height() - height) * 0.35;

    draw_panel(x, y, width, height, true);

    draw_text(&net.maze.name, x + 20.0, y + 34.0, 28.0, ACCENT_WARM);
    let sub = format!("level {} — first to {KILLS_TO_WIN} kills", net.maze.level);
    let sm = measure_text(&sub, None, 20, 1.0);
    draw_text(&sub, x + width - sm.width - 20.0, y + 34.0, 20.0, TEXT_DIM);

    draw_text("PLAYER", x + 20.0, y + 64.0, 20.0, TEXT_DIM);
    draw_text("K", x + width - 190.0, y + 64.0, 20.0, TEXT_DIM);
    draw_text("D", x + width - 130.0, y + 64.0, 20.0, TEXT_DIM);
    draw_text("STATE", x + width - 80.0, y + 64.0, 20.0, TEXT_DIM);

    for (i, p) in rows.iter().enumerate() {
        let row_y = y + 92.0 + i as f32 * 28.0;
        let mine = p.id == net.my_id;
        if mine {
            draw_rectangle(x + 12.0, row_y - 18.0, width - 24.0, 26.0, Color::new(0.14, 0.28, 0.29, 0.7));
            draw_rectangle(x + 12.0, row_y - 18.0, 4.0, 26.0, ACCENT_COOL);
        }
        let color = if mine {
            Color::from_rgba(255, 236, 183, 255)
        } else {
            WHITE
        };
        draw_text(&p.name, x + 20.0, row_y, 22.0, color);
        draw_text(&p.kills.to_string(), x + width - 190.0, row_y, 22.0, color);
        draw_text(&p.deaths.to_string(), x + width - 130.0, row_y, 22.0, color);
        let (state, state_color) = if p.alive {
            ("alive", Color::from_rgba(96, 220, 128, 255))
        } else {
            ("dead", Color::from_rgba(232, 84, 76, 255))
        };
        draw_text(state, x + width - 80.0, row_y, 22.0, state_color);
    }
}

/// Red vignette that pulses when the local player takes damage.
pub fn draw_damage_flash(net: &ClientNet) {
    if net.damage_flash <= 0.0 {
        return;
    }
    let a = net.damage_flash.clamp(0.0, 1.0) * 0.45;
    let sw = screen_width();
    let sh = screen_height();
    let band = (sh * 0.12).min(90.0);
    let color = Color::new(0.75, 0.09, 0.09, a);
    draw_rectangle(0.0, 0.0, sw, band, color);
    draw_rectangle(0.0, sh - band, sw, band, color);
    draw_rectangle(0.0, 0.0, band, sh, color);
    draw_rectangle(sw - band, 0.0, band, sh, color);
}

/// Big centred message (respawning, waiting for the first snapshot, ...).
pub fn draw_center_message(text: &str, size: f32, color: Color) {
    let metrics = measure_text(text, None, size as u16, 1.0);
    draw_text(
        text,
        (screen_width() - metrics.width) * 0.5,
        screen_height() * 0.5,
        size,
        color,
    );
}

pub fn draw_winner_banner(text: &str) {
    let sw = screen_width();
    let sh = screen_height();
    let title = "ROUND WINNER";
    let title_size = 28.0;
    let winner_size = 48.0;

    let title_metrics = measure_text(title, None, title_size as u16, 1.0);
    let winner_metrics = measure_text(text, None, winner_size as u16, 1.0);

    let content_w = title_metrics.width.max(winner_metrics.width);
    let w = (content_w + 120.0).clamp(520.0, sw - 80.0);
    let h = 168.0;
    let x = (sw - w) * 0.5;
    let y = sh * 0.17;

    // Subtle backdrop strip so the message reads over bright walls/sky.
    draw_rectangle(0.0, y - 18.0, sw, h + 36.0, Color::new(0.0, 0.0, 0.0, 0.22));
    draw_rectangle(x, y, w, h, Color::new(0.04, 0.07, 0.11, 0.94));
    draw_rectangle_lines(x, y, w, h, 3.0, Color::new(0.30, 0.82, 0.74, 0.98));
    draw_rectangle(x, y, w, 6.0, ACCENT_COOL);

    draw_text(
        title,
        x + (w - title_metrics.width) * 0.5,
        y + 52.0,
        title_size,
        Color::new(0.70, 0.86, 0.95, 0.95),
    );
    draw_text(
        text,
        x + (w - winner_metrics.width) * 0.5,
        y + 120.0,
        winner_size,
        ACCENT_WARM,
    );
}

/// In-game menu. Escape releases the mouse first, so the player can always get
/// their cursor back before deciding to leave.
pub fn draw_pause_menu(net: &ClientNet) {
    let sw = screen_width();
    let sh = screen_height();
    draw_rectangle(0.0, 0.0, sw, sh, Color::new(0.0, 0.0, 0.0, 0.6));

    let outer_margin = 30.0;
    let w = (sw - outer_margin * 2.0).clamp(420.0, 700.0);
    let h = 260.0;
    let x = (sw - w) * 0.5;
    let y = (sh - h) * 0.5;
    draw_panel(x, y, w, h, true);

    draw_text(
        "Paused",
        x + 32.0,
        y + 54.0,
        40.0,
        ACCENT_WARM,
    );
    draw_text(
        &format!("{} as {}", net.server_addr, net.my_name),
        x + 32.0,
        y + 88.0,
        20.0,
        TEXT_DIM,
    );

    draw_line(
        x + 28.0,
        y + 104.0,
        x + w - 28.0,
        y + 104.0,
        2.0,
        Color::new(0.47, 0.53, 0.65, 0.30),
    );

    let lines = [
        ("Esc / Enter", "resume"),
        ("D", "disconnect and pick another server"),
        ("Q", "quit to desktop"),
    ];
    for (i, (key, what)) in lines.iter().enumerate() {
        let row_y = y + 146.0 + i as f32 * 34.0;
        draw_text(key, x + 34.0, row_y, 24.0, ACCENT_WARM);
        draw_text(what, x + 214.0, row_y, 22.0, WHITE);
    }
}

fn draw_panel(x: f32, y: f32, w: f32, h: f32, accent: bool) {
    draw_rectangle(x - 1.0, y - 1.0, w + 2.0, h + 2.0, PANEL_GLOW);
    draw_rectangle(x, y, w, h, PANEL_BG);
    if accent {
        draw_rectangle(x, y, w, 4.0, ACCENT_COOL);
    }
    draw_rectangle_lines(x, y, w, h, 2.0, PANEL_EDGE);
}
