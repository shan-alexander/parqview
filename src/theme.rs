//! Visual polish: three looks over one shared layout, type scale, and palette.
//!
//! The theme is a user setting in the View menu, remembered with the other
//! preferences. `PARQVIEW_THEME` overrides it for one launch, for tests and
//! screenshots.
//! Call sites read colors through accessors such as [`accent`], so a look
//! change never needs a call-site edit.

use std::sync::RwLock;

use eframe::egui::{self, Color32, FontFamily, FontId, Stroke, TextStyle, Visuals};

/// One of the three looks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    /// Quiet dark: neutral charcoal, one accent for selection and the primary action.
    QuietDark,
    /// Light: warm off-white, crisp text, for long reading.
    Light,
    /// Ink: deep blue-black, warm ivory text, one brass accent.
    Character,
}

/// Theme for a first launch, and for a saved value that can't be read.
pub const DEFAULT_LOOK: Look = Look::Character;

/// Every theme, in menu order. Adding a theme is one entry here.
pub const THEMES: [Look; 3] = [Look::Character, Look::QuietDark, Look::Light];

impl Look {
    /// Stable id written to storage.
    pub fn id(self) -> &'static str {
        match self {
            Self::QuietDark => "quiet-dark",
            Self::Light => "light",
            Self::Character => "ink",
        }
    }

    /// Name shown in the View menu.
    pub fn name(self) -> &'static str {
        match self {
            Self::QuietDark => "Quiet dark",
            Self::Light => "Light",
            Self::Character => "Ink",
        }
    }

    /// Read a saved or override value. Missing, unreadable, or unknown values
    /// give [`DEFAULT_LOOK`].
    pub fn from_saved(value: Option<&str>) -> Self {
        let Some(v) = value else {
            return DEFAULT_LOOK;
        };
        let v = v.trim().to_ascii_lowercase();
        THEMES
            .iter()
            .copied()
            .find(|look| look.id() == v)
            .or(match v.as_str() {
                "a" => Some(Self::QuietDark),
                "b" => Some(Self::Light),
                "c" => Some(Self::Character),
                _ => None,
            })
            .unwrap_or(DEFAULT_LOOK)
    }

    pub fn palette(self) -> Palette {
        match self {
            Self::QuietDark => QUIET_DARK,
            Self::Light => LIGHT,
            Self::Character => CHARACTER,
        }
    }

    pub fn is_light(self) -> bool {
        matches!(self, Self::Light)
    }
}

/// Every color a look defines. Plain data, so tests can check contrast.
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub look: Look,
    /// Window and grid background.
    pub bg: Color32,
    /// Side panels, top bar, status bar.
    pub panel: Color32,
    /// Buttons, inputs, hovered rows.
    pub raised: Color32,
    /// Hovered control fill.
    pub hover: Color32,
    /// Selected row or tab fill.
    pub selected: Color32,
    /// Hairlines between regions.
    pub border: Color32,
    /// Grid header band.
    pub header_bg: Color32,
    /// Stripe on alternate grid rows.
    pub stripe: Color32,
    pub text: Color32,
    pub muted: Color32,
    /// Column headers and section titles.
    pub header: Color32,
    /// Selection marks and the primary action only.
    pub accent: Color32,
    pub accent_dim: Color32,
    /// Text drawn on top of `accent`.
    #[allow(dead_code)] // Palette field kept for the motion branch stacked on this one.
    pub on_accent: Color32,
    pub ok: Color32,
    pub err: Color32,
    /// Status flash after Run.
    pub bolt: Color32,
    pub sql_keyword: Color32,
    pub sql_string: Color32,
    pub sql_number: Color32,
    /// Cell tooltip.
    pub tip_bg: Color32,
    pub tip_text: Color32,
    pub tip_hint: Color32,
}

const fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

pub const QUIET_DARK: Palette = Palette {
    look: Look::QuietDark,
    bg: rgb(22, 23, 26),
    panel: rgb(27, 29, 33),
    raised: rgb(38, 41, 46),
    hover: rgb(48, 52, 58),
    selected: rgb(38, 52, 74),
    border: rgb(44, 47, 53),
    header_bg: rgb(27, 29, 33),
    stripe: rgb(26, 28, 31),
    text: rgb(226, 228, 232),
    muted: rgb(154, 160, 170),
    header: rgb(236, 238, 241),
    accent: rgb(96, 156, 246),
    accent_dim: rgb(70, 112, 176),
    on_accent: rgb(14, 18, 26),
    ok: rgb(116, 196, 142),
    err: rgb(240, 128, 128),
    bolt: rgb(170, 205, 255),
    sql_keyword: rgb(126, 176, 250),
    sql_string: rgb(226, 184, 128),
    sql_number: rgb(196, 172, 250),
    tip_bg: rgb(44, 48, 56),
    tip_text: rgb(236, 238, 242),
    tip_hint: rgb(170, 205, 255),
};

pub const LIGHT: Palette = Palette {
    look: Look::Light,
    bg: rgb(250, 248, 244),
    panel: rgb(243, 240, 234),
    raised: rgb(234, 230, 222),
    hover: rgb(226, 221, 211),
    selected: rgb(214, 226, 244),
    border: rgb(216, 211, 201),
    header_bg: rgb(240, 237, 230),
    stripe: rgb(245, 243, 238),
    text: rgb(32, 30, 27),
    muted: rgb(98, 93, 85),
    header: rgb(24, 22, 20),
    accent: rgb(28, 84, 170),
    accent_dim: rgb(70, 116, 186),
    on_accent: rgb(255, 255, 255),
    ok: rgb(30, 112, 62),
    err: rgb(176, 40, 40),
    bolt: rgb(28, 84, 170),
    sql_keyword: rgb(24, 76, 160),
    sql_string: rgb(140, 70, 20),
    sql_number: rgb(104, 52, 160),
    tip_bg: rgb(40, 38, 34),
    tip_text: rgb(248, 246, 242),
    tip_hint: rgb(196, 214, 244),
};

/// Look C, "Ink": deep blue-black surfaces, warm ivory text, one brass accent.
/// Reads like a dark notebook for data: cooler than A, warmer text than A.
pub const CHARACTER: Palette = Palette {
    look: Look::Character,
    bg: rgb(17, 22, 31),
    panel: rgb(22, 28, 39),
    raised: rgb(32, 40, 54),
    hover: rgb(42, 52, 68),
    selected: rgb(52, 48, 36),
    border: rgb(40, 48, 62),
    header_bg: rgb(22, 28, 39),
    stripe: rgb(20, 26, 36),
    text: rgb(236, 230, 218),
    muted: rgb(164, 160, 150),
    header: rgb(244, 238, 226),
    accent: rgb(214, 170, 96),
    accent_dim: rgb(160, 126, 70),
    on_accent: rgb(24, 20, 12),
    ok: rgb(132, 196, 150),
    err: rgb(240, 132, 120),
    bolt: rgb(236, 206, 150),
    sql_keyword: rgb(222, 180, 110),
    sql_string: rgb(150, 196, 170),
    sql_number: rgb(176, 170, 226),
    tip_bg: rgb(36, 44, 58),
    tip_text: rgb(240, 236, 228),
    tip_hint: rgb(222, 190, 130),
};

static PALETTE: RwLock<Palette> = RwLock::new(CHARACTER);

/// The active palette.
pub fn palette() -> Palette {
    *PALETTE.read().unwrap_or_else(|e| e.into_inner())
}

/// Switch theme. Takes effect on the next frame.
pub fn set_look(look: Look) {
    *PALETTE.write().unwrap_or_else(|e| e.into_inner()) = look.palette();
}

/// Startup theme: the saved value, unless `PARQVIEW_THEME` overrides it.
pub fn startup_look(saved: Option<&str>) -> Look {
    match std::env::var("PARQVIEW_THEME") {
        Ok(v) if !v.trim().is_empty() => Look::from_saved(Some(&v)),
        _ => Look::from_saved(saved),
    }
}

#[allow(dead_code)] // Palette accessor kept for the motion branch stacked on this one.
pub fn look() -> Look {
    palette().look
}

pub fn bg() -> Color32 {
    palette().bg
}
pub fn bg_panel() -> Color32 {
    palette().panel
}
pub fn bg_raised() -> Color32 {
    palette().raised
}
#[allow(dead_code)] // Palette accessor kept for the motion branch stacked on this one.
pub fn hover() -> Color32 {
    palette().hover
}
pub fn bg_selected() -> Color32 {
    palette().selected
}
pub fn border() -> Color32 {
    palette().border
}
pub fn header_bg() -> Color32 {
    palette().header_bg
}
pub fn text() -> Color32 {
    palette().text
}
pub fn text_muted() -> Color32 {
    palette().muted
}
pub fn header() -> Color32 {
    palette().header
}
pub fn accent() -> Color32 {
    palette().accent
}
pub fn accent_dim() -> Color32 {
    palette().accent_dim
}
#[allow(dead_code)] // Palette accessor kept for the motion branch stacked on this one.
pub fn on_accent() -> Color32 {
    palette().on_accent
}
pub fn ok() -> Color32 {
    palette().ok
}
pub fn err() -> Color32 {
    palette().err
}
pub fn bolt() -> Color32 {
    palette().bolt
}
pub fn sql_keyword() -> Color32 {
    palette().sql_keyword
}
pub fn sql_string() -> Color32 {
    palette().sql_string
}
pub fn sql_number() -> Color32 {
    palette().sql_number
}
pub fn tip_bg() -> Color32 {
    palette().tip_bg
}
pub fn tip_text() -> Color32 {
    palette().tip_text
}
pub fn tip_hint() -> Color32 {
    palette().tip_hint
}

/// Semibold proportional text, for headers and titles.
pub fn semibold() -> FontFamily {
    FontFamily::Name("semibold".into())
}

const SANS_REGULAR: &[u8] = include_bytes!("../assets/fonts/SourceSansPro-Regular.ttf");
const SANS_SEMIBOLD: &[u8] = include_bytes!("../assets/fonts/SourceSansPro-Semibold.ttf");

fn install_fonts(ctx: &egui::Context) {
    use egui::epaint::text::{
        FontData, FontDefinitions, FontInsert, FontPriority, InsertFontFamily,
    };
    let mut fonts = FontDefinitions::default();
    // Semibold falls back to the regular face, then to egui's emoji fonts.
    let mut chain = vec!["SourceSansPro-Semibold".to_owned()];
    chain.extend(fonts.families[&FontFamily::Proportional].iter().cloned());
    fonts.families.insert(semibold(), chain);
    ctx.set_fonts(fonts);
    let fallback = |family: FontFamily| InsertFontFamily {
        family,
        priority: FontPriority::Highest,
    };
    ctx.add_font(FontInsert::new(
        "SourceSansPro-Regular",
        FontData::from_static(SANS_REGULAR),
        vec![fallback(FontFamily::Proportional)],
    ));
    ctx.add_font(FontInsert::new(
        "SourceSansPro-Semibold",
        FontData::from_static(SANS_SEMIBOLD),
        vec![InsertFontFamily {
            family: semibold(),
            priority: FontPriority::Highest,
        }],
    ));
}

/// Type scale, in points.
pub const SIZE_SMALL: f32 = 12.0;
pub const SIZE_BODY: f32 = 14.0;
pub const SIZE_GRID: f32 = 13.5;
pub const SIZE_BUTTON: f32 = 13.5;
pub const SIZE_HEADING: f32 = 17.0;

pub fn apply_theme(ctx: &egui::Context) {
    // Fonts are installed once. Reinstalling them on a theme switch dropped the
    // semibold face and panicked.
    static FONTS: std::sync::Once = std::sync::Once::new();
    FONTS.call_once(|| install_fonts(ctx));
    let p = palette();
    let mut style = (*ctx.style()).clone();
    style.text_styles = [
        (
            TextStyle::Small,
            FontId::new(SIZE_SMALL, FontFamily::Proportional),
        ),
        (
            TextStyle::Body,
            FontId::new(SIZE_BODY, FontFamily::Proportional),
        ),
        (
            TextStyle::Button,
            FontId::new(SIZE_BUTTON, FontFamily::Proportional),
        ),
        (TextStyle::Heading, FontId::new(SIZE_HEADING, semibold())),
        (
            TextStyle::Monospace,
            FontId::new(SIZE_GRID, FontFamily::Monospace),
        ),
    ]
    .into();
    style.spacing.item_spacing = egui::vec2(8.0, 6.0);
    style.spacing.button_padding = egui::vec2(10.0, 4.0);
    style.spacing.interact_size.y = 24.0;
    style.spacing.indent = 16.0;
    style.spacing.scroll = egui::style::ScrollStyle {
        bar_width: 8.0,
        handle_min_length: 28.0,
        bar_inner_margin: 2.0,
        bar_outer_margin: 0.0,
        floating: true,
        ..Default::default()
    };
    style.visuals = visuals(&p);
    ctx.set_style(style);
}

fn visuals(p: &Palette) -> Visuals {
    let mut v = if p.look.is_light() {
        Visuals::light()
    } else {
        Visuals::dark()
    };
    v.override_text_color = Some(p.text);
    v.hyperlink_color = p.accent;
    v.faint_bg_color = p.stripe;
    v.extreme_bg_color = p.bg;
    v.code_bg_color = p.raised;
    v.window_fill = p.panel;
    v.panel_fill = p.bg;
    v.selection.bg_fill = p.selected;
    v.selection.stroke = Stroke::new(1.0_f32, p.accent);
    v.widgets.noninteractive.bg_fill = p.panel;
    v.widgets.noninteractive.weak_bg_fill = p.panel;
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, p.muted);
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, p.border);
    v.widgets.inactive.bg_fill = p.raised;
    v.widgets.inactive.weak_bg_fill = p.raised;
    v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, p.text);
    v.widgets.inactive.bg_stroke = Stroke::NONE;
    v.widgets.hovered.bg_fill = p.hover;
    v.widgets.hovered.weak_bg_fill = p.hover;
    v.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, p.text);
    v.widgets.hovered.bg_stroke = Stroke::NONE;
    v.widgets.active.bg_fill = p.selected;
    v.widgets.active.weak_bg_fill = p.selected;
    v.widgets.active.fg_stroke = Stroke::new(1.0_f32, p.text);
    v.widgets.active.bg_stroke = Stroke::NONE;
    v.widgets.open.bg_fill = p.raised;
    v.widgets.open.weak_bg_fill = p.raised;
    v.widgets.open.fg_stroke = Stroke::new(1.0_f32, p.text);
    v.window_stroke = Stroke::new(1.0_f32, p.border);
    v
}

/// Side panel: a flat fill with one hairline toward the grid, no rounded box.
pub fn panel_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(bg_panel())
        .inner_margin(egui::Margin::symmetric(12, 10))
}

/// Section title: semibold, in the header color, not the accent.
pub fn section_label(ui: &mut egui::Ui, text: &str) {
    ui.label(
        egui::RichText::new(text)
            .family(semibold())
            .color(header())
            .size(SIZE_BODY),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(c: Color32) -> f64 {
        let lin = |v: u8| {
            let v = v as f64 / 255.0;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(c.r()) + 0.7152 * lin(c.g()) + 0.0722 * lin(c.b())
    }

    pub fn contrast(a: Color32, b: Color32) -> f64 {
        let (x, y) = (luminance(a), luminance(b));
        let (hi, lo) = if x > y { (x, y) } else { (y, x) };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn saved_theme_parses_and_falls_back_to_ink() {
        assert_eq!(Look::from_saved(None), Look::Character);
        assert_eq!(Look::from_saved(Some("quiet-dark")), Look::QuietDark);
        assert_eq!(Look::from_saved(Some(" Light ")), Look::Light);
        assert_eq!(Look::from_saved(Some("ink")), Look::Character);
        assert_eq!(Look::from_saved(Some("nope")), Look::Character);
        assert_eq!(Look::from_saved(Some("")), Look::Character);
        assert_eq!(Look::from_saved(Some("\u{fffd}??")), Look::Character);
        for look in THEMES {
            assert_eq!(Look::from_saved(Some(look.id())), look);
            assert_eq!(look.palette().look, look);
        }
        assert_eq!(THEMES.map(Look::name), ["Ink", "Quiet dark", "Light"]);
    }

    #[test]
    fn switching_theme_changes_the_active_palette() {
        set_look(Look::Light);
        assert_eq!(look(), Look::Light);
        assert_eq!(bg(), LIGHT.bg);
        set_look(Look::Character);
        assert_eq!(text(), CHARACTER.text);
        set_look(Look::QuietDark);
        assert_eq!(look(), Look::QuietDark);
        set_look(DEFAULT_LOOK);
        assert_eq!(palette().look, DEFAULT_LOOK);
    }

    #[test]
    fn body_and_muted_text_reach_4_5_to_1_in_every_look() {
        for p in [QUIET_DARK, LIGHT, CHARACTER] {
            for bg in [p.bg, p.panel, p.stripe, p.header_bg, p.selected] {
                assert!(contrast(p.text, bg) >= 4.5, "{:?} text {bg:?}", p.look);
                assert!(contrast(p.muted, bg) >= 4.5, "{:?} muted {bg:?}", p.look);
                assert!(contrast(p.header, bg) >= 4.5, "{:?} header {bg:?}", p.look);
            }
            assert!(
                contrast(p.on_accent, p.accent) >= 4.5,
                "{:?} on accent",
                p.look
            );
            assert!(contrast(p.tip_text, p.tip_bg) >= 4.5, "{:?} tip", p.look);
        }
    }

    /// Characters the UI draws itself, outside user data.
    const UI_TEXT: &[&str] = &[
        crate::app::IDLE_HINT_FOR_TEST,
        "parquet · csv · json · jsonl · xlsx · arrow · sql",
        "DuckDB v2.0.1 (Cyanoptera) 8d78114e90",
        "⚠ DuckDB missing • …",
        "▶  Run SELECT * LIMIT … Clear Σ .sql → click to load",
        "▲ ▼ × ● ⬆ ↻ ▣ ☰ € £ ¥ ₹ — é",
        "copied 3×2 TSV  ·  13 × 100 shown / 3000000 in file ∅",
    ];

    #[test]
    fn every_ui_character_has_a_glyph_in_its_font_family() {
        let ctx = egui::Context::default();
        apply_theme(&ctx);
        let _ = ctx.run(egui::RawInput::default(), |_| {});
        let proportional = FontId::new(SIZE_BODY, FontFamily::Proportional);
        let mono = FontId::new(SIZE_GRID, FontFamily::Monospace);
        let semi = FontId::new(SIZE_BODY, semibold());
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
                    &[proportional.clone(), mono.clone(), semi.clone()]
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
