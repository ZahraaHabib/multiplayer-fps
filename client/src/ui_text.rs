//! Shared UI text helpers so the client uses one consistent font.

use std::sync::OnceLock;

use macroquad::prelude::*;

static UI_FONT: OnceLock<Option<Font>> = OnceLock::new();
const UI_TEXT_SCALE: f32 = 0.8;

fn ui_font() -> Option<&'static Font> {
    UI_FONT
        .get_or_init(|| {
            load_ttf_font_from_bytes(include_bytes!("../assets/fonts/Exo2-Regular.ttf")).ok()
        })
        .as_ref()
}

pub fn draw_text(text: &str, x: f32, y: f32, font_size: f32, color: Color) -> TextDimensions {
    draw_text_ex(
        text,
        x,
        y,
        TextParams {
            font: ui_font(),
            font_size: (font_size * UI_TEXT_SCALE).max(1.0).round() as u16,
            color,
            ..Default::default()
        },
    )
}

pub fn measure_text(
    text: &str,
    fallback_font: Option<&Font>,
    font_size: u16,
    font_scale: f32,
) -> TextDimensions {
    let scaled_size = ((font_size as f32) * UI_TEXT_SCALE).max(1.0).round() as u16;
    macroquad::prelude::measure_text(text, ui_font().or(fallback_font), scaled_size, font_scale)
}
