//! Bonus: the graphical connect screen.
//!
//! Shown when the client is started with `--gui`, when there is no terminal to
//! prompt on, and whenever a session ends — so reconnecting to a different
//! server never means restarting the process. Servers you have played on are
//! remembered (see [`crate::config`]) and can be given a short alias.

use macroquad::prelude::*;

use crate::config::HostHistory;
use crate::ui_text::{draw_text, measure_text};
use crate::util::normalize_addr;
use crate::MAX_NAME_CHARS;

const BG_TOP: Color = Color::new(0.07, 0.09, 0.14, 1.0);
const BG_BOTTOM: Color = Color::new(0.02, 0.03, 0.05, 1.0);
const PANEL_FILL: Color = Color::new(0.05, 0.07, 0.10, 0.93);
const PANEL_EDGE: Color = Color::new(0.38, 0.46, 0.58, 0.95);
const PANEL_GLOW: Color = Color::new(0.25, 0.76, 0.69, 0.12);
const TITLE_ACCENT: Color = Color::new(0.96, 0.89, 0.73, 1.0);
const TEXT_SOFT: Color = Color::new(0.76, 0.82, 0.90, 1.0);
const TEXT_MUTED: Color = Color::new(0.56, 0.63, 0.74, 1.0);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ConnectField {
    Server,
    Name,
    Alias,
}

impl ConnectField {
    fn next(self) -> ConnectField {
        match self {
            ConnectField::Server => ConnectField::Name,
            ConnectField::Name => ConnectField::Alias,
            ConnectField::Alias => ConnectField::Server,
        }
    }
}

pub struct ConnectForm {
    pub server: String,
    pub name: String,
    /// Optional short label saved with the server for next time.
    pub alias: String,
    pub active: ConnectField,
    pub status: String,
    pub history: HostHistory,
    /// Index into `history.entries`, when the player is browsing the list.
    selected: Option<usize>,
    /// Ignore the first buffered text-input batch after opening so the key
    /// that closed the previous screen does not get typed into a field.
    skip_first_typed_batch: bool,
}

impl ConnectForm {
    pub fn new(server: String, name: String, history: HostHistory) -> ConnectForm {
        ConnectForm {
            server,
            name,
            alias: String::new(),
            active: ConnectField::Server,
            status: "Enter a server and name, then press Enter".to_string(),
            history,
            selected: None,
            skip_first_typed_batch: true,
        }
    }

    /// Handle a frame of input. Returns the address and name to connect to once
    /// the player submits the form.
    pub fn update(&mut self, connecting: bool) -> Option<(String, String)> {
        // Always drain the character queue, otherwise keystrokes typed while a
        // connection attempt is running arrive in a burst afterwards.
        let typed: Vec<char> = std::iter::from_fn(get_char_pressed).collect();
        if self.skip_first_typed_batch {
            self.skip_first_typed_batch = false;
            return None;
        }
        if connecting {
            return None;
        }

        if is_key_pressed(KeyCode::Tab) {
            self.active = self.active.next();
        }
        if is_key_pressed(KeyCode::Down) {
            self.move_selection(1);
        }
        if is_key_pressed(KeyCode::Up) {
            self.move_selection(-1);
        }
        if is_key_pressed(KeyCode::Delete) {
            if let Some(i) = self.selected {
                self.history.remove(i);
                self.selected = None;
                self.status = "Removed from history".to_string();
            }
        }

        let target = match self.active {
            ConnectField::Server => &mut self.server,
            ConnectField::Name => &mut self.name,
            ConnectField::Alias => &mut self.alias,
        };
        let max_len = match self.active {
            ConnectField::Name => MAX_NAME_CHARS,
            ConnectField::Server | ConnectField::Alias => 40,
        };
        for c in typed {
            if !c.is_control() && target.chars().count() < max_len {
                target.push(c);
            }
        }
        if is_key_pressed(KeyCode::Backspace) {
            target.pop();
        }

        if is_key_pressed(KeyCode::Enter) {
            return self.submit();
        }
        None
    }

    fn submit(&mut self) -> Option<(String, String)> {
        // An alias or list number typed into the server box resolves to the
        // saved address, so "home" is a valid thing to type here too.
        let raw = self.server.trim().to_string();
        let addr = self
            .history
            .resolve(&raw)
            .unwrap_or_else(|| normalize_addr(&raw));
        let name = self.name.trim().to_string();

        if addr.is_empty() || name.is_empty() {
            self.status = "Server and name cannot be empty".to_string();
            return None;
        }
        if name.chars().count() > MAX_NAME_CHARS {
            self.status = format!(
                "Username is too long. Use {MAX_NAME_CHARS} characters or fewer"
            );
            return None;
        }
        self.status = format!("Starting... connecting to {addr}");
        Some((addr, name))
    }

    /// Persist a connection that actually succeeded.
    pub fn remember_success(&mut self, addr: &str, name: &str) {
        self.history.remember(addr, name);
        let alias = self.alias.trim().to_string();
        if !alias.is_empty() {
            // `remember` puts the entry at the front of the list.
            self.history.set_alias(0, &alias);
        }
    }

    fn move_selection(&mut self, delta: i32) {
        if self.history.entries.is_empty() {
            return;
        }
        let len = self.history.entries.len() as i32;
        let next = match self.selected {
            None if delta > 0 => 0,
            None => len - 1,
            Some(i) => (i as i32 + delta).rem_euclid(len),
        };
        self.selected = Some(next as usize);

        if let Some(entry) = self.history.entries.get(next as usize) {
            self.server = entry.addr.clone();
            self.alias = entry.alias.clone();
            if !entry.name.is_empty() {
                self.name = entry.name.clone();
            }
            self.status = "Enter to connect, Delete to forget".to_string();
        }
    }
}

pub fn draw_connect_screen(form: &ConnectForm, connecting: bool) {
    let sw = screen_width();
    let sh = screen_height();
    let outer_margin = 28.0;
    let gap = 18.0;

    draw_background(sw, sh);

    let title = "Maze Wars";
    let title_w = measure_text(title, None, 70, 1.0).width;
    draw_text(title, (sw - title_w) * 0.5, 100.0, 70.0, TITLE_ACCENT);
    let subtitle = "Multiplayer Client";
    let sub_w = measure_text(subtitle, None, 30, 1.0).width;
    draw_text(subtitle, (sw - sub_w) * 0.5, 136.0, 30.0, TEXT_SOFT);
    let strap = "Authoritative UDP arena shooter";
    let strap_w = measure_text(strap, None, 20, 1.0).width;
    draw_text(strap, (sw - strap_w) * 0.5, 164.0, 20.0, TEXT_MUTED);

    let usable_w = (sw - outer_margin * 2.0).max(200.0);
    let two_col = usable_w >= 980.0;

    let panel_w = if two_col {
        ((usable_w - gap) * 0.5).clamp(360.0, 620.0)
    } else {
        usable_w.clamp(300.0, 760.0)
    };
    let panel_h = 330.0;

    let total_w = if two_col {
        panel_w * 2.0 + gap
    } else {
        panel_w
    };
    let start_x = ((sw - total_w) * 0.5).max(outer_margin);
    let center_y = (sh * 0.57).max(252.0);

    let (left_x, left_y, right_x, right_y) = if two_col {
        (
            start_x,
            center_y - panel_h * 0.5,
            start_x + panel_w + gap,
            center_y - panel_h * 0.5,
        )
    } else {
        (
            start_x,
            center_y - panel_h - 8.0,
            start_x,
            center_y + 12.0,
        )
    };

    draw_panel(left_x, left_y, panel_w, panel_h);

    let fields = [
        ("Server (IP or IP:PORT, or a saved alias)", &form.server, ConnectField::Server),
        ("Username", &form.name, ConnectField::Name),
        ("Alias for this server (optional)", &form.alias, ConnectField::Alias),
    ];
    for (i, &(label, value, field)) in fields.iter().enumerate() {
        let fy = left_y + 44.0 + i as f32 * 92.0;
        draw_field(
            left_x + 30.0,
            fy,
            panel_w - 60.0,
            label,
            value,
            field == form.active && !connecting,
        );
    }

    let hint = if connecting {
        "Connecting... (press Esc to give up)"
    } else {
        "Tab switches fields   Up/Down browse saved servers   Enter connects"
    };
    let text_x = if two_col { left_x } else { start_x };
    let text_y = if two_col {
        left_y + panel_h + 30.0
    } else {
        right_y + panel_h + 30.0
    };
    draw_text(
        hint,
        text_x + 4.0,
        text_y,
        20.0,
        TEXT_SOFT,
    );
    draw_text(
        &form.status,
        text_x + 4.0,
        text_y + 28.0,
        22.0,
        Color::from_rgba(255, 214, 173, 255),
    );

    draw_history(form, right_x, right_y, panel_w, panel_h);
}

fn draw_background(sw: f32, sh: f32) {
    let bands = 28;
    for i in 0..bands {
        let t = i as f32 / (bands - 1) as f32;
        let color = Color::new(
            BG_TOP.r + (BG_BOTTOM.r - BG_TOP.r) * t,
            BG_TOP.g + (BG_BOTTOM.g - BG_TOP.g) * t,
            BG_TOP.b + (BG_BOTTOM.b - BG_TOP.b) * t,
            1.0,
        );
        let y = sh * t;
        draw_rectangle(0.0, y, sw, sh / bands as f32 + 2.0, color);
    }

    draw_circle(sw * 0.24, sh * 0.16, 180.0, Color::new(0.25, 0.80, 0.72, 0.08));
    draw_circle(sw * 0.78, sh * 0.22, 220.0, Color::new(0.95, 0.76, 0.40, 0.06));
    draw_rectangle(0.0, sh * 0.34, sw, sh * 0.66, Color::new(0.01, 0.02, 0.04, 0.42));
}

fn draw_panel(x: f32, y: f32, w: f32, h: f32) {
    draw_rectangle(x - 1.0, y - 1.0, w + 2.0, h + 2.0, PANEL_GLOW);
    draw_rectangle(x, y, w, h, PANEL_FILL);
    draw_rectangle(x, y, w, 4.0, Color::new(0.24, 0.74, 0.68, 0.85));
    draw_rectangle_lines(x, y, w, h, 2.0, PANEL_EDGE);
}

fn draw_field(x: f32, y: f32, w: f32, label: &str, value: &str, active: bool) {
    draw_text(label, x, y, 22.0, TEXT_SOFT);
    let bg = if active {
        Color::from_rgba(38, 54, 78, 255)
    } else {
        Color::from_rgba(18, 23, 34, 255)
    };
    draw_rectangle(x, y + 12.0, w, 46.0, bg);
    draw_rectangle(
        x + 2.0,
        y + 14.0,
        w - 4.0,
        20.0,
        Color::new(1.0, 1.0, 1.0, if active { 0.04 } else { 0.02 }),
    );
    draw_rectangle_lines(x, y + 12.0, w, 46.0, 2.0, Color::from_rgba(118, 136, 166, 220));
    if active {
        draw_rectangle(x + 1.0, y + 11.0, 4.0, 48.0, Color::new(0.25, 0.76, 0.69, 0.95));
    }

    let shown = if active {
        // A blinking caret makes it obvious which box receives typing.
        let on = (get_time() * 2.0).rem_euclid(2.0) < 1.0;
        format!("{value}{}", if on { "_" } else { " " })
    } else {
        value.to_string()
    };
    draw_text(&shown, x + 16.0, y + 45.0, 28.0, Color::from_rgba(235, 240, 248, 255));
}

fn draw_history(form: &ConnectForm, x: f32, y: f32, w: f32, h: f32) {
    draw_panel(x, y, w, h);
    draw_text("Recent servers", x + 24.0, y + 40.0, 26.0, TITLE_ACCENT);

    if form.history.entries.is_empty() {
        draw_text(
            "None yet — connect once and it will",
            x + 24.0,
            y + 84.0,
            20.0,
            TEXT_MUTED,
        );
        draw_text("show up here.", x + 24.0, y + 108.0, 20.0, TEXT_MUTED);
        return;
    }

    for (i, entry) in form.history.entries.iter().enumerate() {
        let row_y = y + 74.0 + i as f32 * 28.0;
        if row_y > y + h - 20.0 {
            break;
        }
        if form.selected == Some(i) {
            draw_rectangle(x + 14.0, row_y - 19.0, w - 28.0, 26.0, Color::new(0.16, 0.29, 0.30, 0.72));
            draw_rectangle(x + 14.0, row_y - 19.0, 4.0, 26.0, Color::new(0.26, 0.82, 0.74, 0.95));
        }
        draw_text(&format!("{}.", i + 1), x + 24.0, row_y, 20.0, TEXT_MUTED);
        draw_text(&entry.label(), x + 52.0, row_y, 20.0, WHITE);
        if !entry.name.is_empty() {
            let as_who = format!("as {}", entry.name);
            let m = measure_text(&as_who, None, 18, 1.0);
            draw_text(&as_who, x + w - m.width - 24.0, row_y, 18.0, TEXT_MUTED);
        }
    }
}
