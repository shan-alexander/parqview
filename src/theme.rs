//! Visual polish — dark-first data-tool palette.

use eframe::egui::{self, Color32, CornerRadius, Stroke, Visuals};

pub const ACCENT: Color32 = Color32::from_rgb(88, 166, 255);
pub const ACCENT_DIM: Color32 = Color32::from_rgb(56, 110, 180);
pub const BG: Color32 = Color32::from_rgb(18, 20, 26);
pub const BG_PANEL: Color32 = Color32::from_rgb(24, 28, 36);
pub const BG_RAISED: Color32 = Color32::from_rgb(32, 38, 48);
pub const BG_SELECTED: Color32 = Color32::from_rgb(40, 58, 88);
pub const BORDER: Color32 = Color32::from_rgb(48, 56, 72);
pub const TEXT: Color32 = Color32::from_rgb(230, 234, 242);
pub const TEXT_MUTED: Color32 = Color32::from_rgb(140, 150, 168);
pub const OK: Color32 = Color32::from_rgb(110, 200, 140);
pub const ERR: Color32 = Color32::from_rgb(255, 120, 120);
/// Cool spark on the Run bolt and the status flash.
pub const BOLT: Color32 = Color32::from_rgb(186, 224, 255);
pub const SQL_STRING: Color32 = Color32::from_rgb(232, 184, 122);
pub const SQL_NUMBER: Color32 = Color32::from_rgb(196, 168, 255);

pub fn apply_theme(ctx: &egui::Context) {
    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = egui::vec2(8.0, 6.0);
    style.spacing.button_padding = egui::vec2(10.0, 5.0);
    style.spacing.indent = 16.0;
    style.spacing.scroll = egui::style::ScrollStyle {
        bar_width: 10.0,
        handle_min_length: 28.0,
        bar_inner_margin: 2.0,
        bar_outer_margin: 0.0,
        floating: true,
        ..Default::default()
    };
    style.visuals = dark_visuals();
    ctx.set_style(style);
}

fn dark_visuals() -> Visuals {
    let mut v = Visuals::dark();
    v.override_text_color = Some(TEXT);
    v.hyperlink_color = ACCENT;
    v.faint_bg_color = BG_PANEL;
    v.extreme_bg_color = BG;
    v.code_bg_color = BG_RAISED;
    v.window_fill = BG_PANEL;
    v.panel_fill = BG;
    v.selection.bg_fill = BG_SELECTED;
    v.selection.stroke = Stroke::new(1.0_f32, ACCENT_DIM);
    v.widgets.noninteractive.bg_fill = BG_PANEL;
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT_MUTED);
    v.widgets.inactive.bg_fill = BG_RAISED;
    v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT);
    v.widgets.hovered.bg_fill = Color32::from_rgb(48, 58, 78);
    v.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, ACCENT);
    v.widgets.active.bg_fill = ACCENT_DIM;
    v.widgets.active.fg_stroke = Stroke::new(1.0_f32, TEXT);
    v.widgets.open.bg_fill = BG_SELECTED;
    v.window_stroke = Stroke::new(1.0_f32, BORDER);
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER);
    v.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER);
    v
}

pub fn panel_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(BG_PANEL)
        .stroke(Stroke::new(1.0_f32, BORDER))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(egui::Margin::same(10))
}

pub fn section_label(ui: &mut egui::Ui, text: &str) {
    ui.label(egui::RichText::new(text).strong().color(ACCENT).size(13.0));
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{self, FontFamily, FontId};

    /// Characters the UI draws itself, outside user data. Icons that the
    /// default fonts lack are painted instead (see `icons`).
    const UI_TEXT: &[&str] = &[
        crate::app::IDLE_HINT_FOR_TEST,
        "parquet · csv · json · jsonl · xlsx · arrow · sql",
        "DuckDB v2.0.1 (Cyanoptera) 8d78114e90",
        "⚠ DuckDB missing • …",
        "▶  Run SELECT * LIMIT … Clear Σ .sql -> click to load",
        "× ⬆ ↻ ▣ ☰ € £ ¥ ₹ — é",
        "copied 3×2 TSV  ·  13 × 100 shown / 3000000 in file ∅",
    ];

    #[test]
    fn every_ui_character_has_a_glyph_in_its_font_family() {
        let ctx = egui::Context::default();
        apply_theme(&ctx);
        let _ = ctx.run(egui::RawInput::default(), |_| {});
        let proportional = FontId::new(14.0, FontFamily::Proportional);
        let mono = FontId::new(13.0, FontFamily::Monospace);
        let mut missing = Vec::new();
        for text in UI_TEXT {
            for c in text.chars() {
                if c.is_whitespace() {
                    continue;
                }
                // ∅ marks an empty cell and is drawn in the monospace grid font.
                let fonts: &[FontId] = if c == '∅' {
                    std::slice::from_ref(&mono)
                } else {
                    &[proportional.clone(), mono.clone()]
                };
                for font in fonts {
                    if !ctx.fonts(|f| f.has_glyph(font, c)) {
                        missing.push(format!("{c:?} U+{:04X} in {:?}", c as u32, font.family));
                    }
                }
            }
        }
        assert!(missing.is_empty(), "missing glyphs: {missing:#?}");
    }
}
