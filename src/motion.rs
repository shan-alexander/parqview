//! Short transitions. Each gesture settles in a fraction of a second.
//! A settled value does not ask for another frame.

use eframe::egui::{self, Color32, Pos2, Rect, Shape, Stroke};

use crate::theme;

/// How long a panel, tab, or banner move takes.
pub const SECS: f32 = 0.16;
/// How long the Run bolt and the schema-name flash last.
pub const ZAP_SECS: f64 = 0.20;

/// `1` when `on`, `0` when off. Motion off snaps. Otherwise a cubic-out ease.
/// The first frame of a new id snaps to the target so startup does not play.
pub fn fade(ctx: &egui::Context, enabled: bool, id: egui::Id, on: bool) -> f32 {
    if !enabled {
        return if on { 1.0 } else { 0.0 };
    }
    ctx.animate_bool_with_time_and_easing(id, on, SECS, egui::emath::easing::cubic_out)
}

/// One-shot flash. `1` at `started`, `0` after `ZAP_SECS`.
/// `None` means there is nothing to paint. Clears `started` when the flash
/// ends or motion is turned off.
pub fn zap(ctx: &egui::Context, enabled: bool, started: &mut Option<f64>) -> Option<f32> {
    let Some(at) = *started else {
        return None;
    };
    if !enabled {
        *started = None;
        return None;
    }
    let age = ctx.input(|i| i.time) - at;
    if !(age >= 0.0 && age < ZAP_SECS) {
        *started = None;
        return None;
    }
    ctx.request_repaint();
    Some(1.0 - (age / ZAP_SECS) as f32)
}

/// Blend `base` toward [`theme::bolt()`] while `flash` is `Some`.
pub fn tint(base: Color32, flash: Option<f32>) -> Color32 {
    match flash {
        Some(t) => mix(base, theme::bolt(), (t * 0.85).clamp(0.0, 1.0)),
        None => base,
    }
}

pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    Color32::from_rgba_unmultiplied(
        lerp_u8(a.r(), b.r(), t),
        lerp_u8(a.g(), b.g(), t),
        lerp_u8(a.b(), b.b(), t),
        lerp_u8(a.a(), b.a(), t),
    )
}

fn lerp_u8(a: u8, b: u8, t: f32) -> u8 {
    (a as f32 + (b as f32 - a as f32) * t).round() as u8
}

/// Hover ease, quicker than a panel slide. Motion off snaps.
pub fn hover(ctx: &egui::Context, enabled: bool, id: egui::Id, on: bool) -> f32 {
    if !enabled {
        return if on { 1.0 } else { 0.0 };
    }
    ctx.animate_bool_with_time_and_easing(id, on, 0.10, egui::emath::easing::cubic_out)
}

/// Scale of a disclosure triangle. Settled is 1. Mid-turn it swells, hover adds a little.
fn spin_scale(open_t: f32, hover_t: f32) -> f32 {
    let t = open_t.clamp(0.0, 1.0);
    let travel = 4.0 * t * (1.0 - t);
    1.0 + 0.22 * travel + 0.12 * hover_t.clamp(0.0, 1.0)
}

fn rot(v: egui::Vec2, angle: f32) -> egui::Vec2 {
    let (s, c) = angle.sin_cos();
    egui::vec2(v.x * c - v.y * s, v.x * s + v.y * c)
}

/// Right-pointing when `open_t` is 0, down when it is 1.
fn disclosure_points(center: Pos2, radius: f32, open_t: f32, hover_t: f32) -> [Pos2; 3] {
    let r = radius * spin_scale(open_t, hover_t);
    let angle = open_t.clamp(0.0, 1.0) * std::f32::consts::FRAC_PI_2;
    let local = [
        egui::vec2(r, 0.0),
        egui::vec2(-r * 0.68, r * 0.78),
        egui::vec2(-r * 0.68, -r * 0.78),
    ];
    local.map(|v| center + rot(v, angle))
}

/// Painted triangle. Closed points right, open points down.
pub fn paint_disclosure(
    painter: &egui::Painter,
    center: Pos2,
    radius: f32,
    open_t: f32,
    hover_t: f32,
    pressed: bool,
) {
    let mut points = disclosure_points(center, radius, open_t, hover_t);
    if pressed {
        points = points.map(|p| center + (p - center) * 0.88);
    }
    let lit = open_t.max(hover_t * 0.9);
    let fill = mix(theme::text_muted(), theme::accent(), lit);
    let fill = mix(fill, theme::bolt(), hover_t * 0.45);
    let edge = mix(theme::accent_dim(), theme::bolt(), hover_t);
    painter.add(Shape::convex_polygon(
        points.to_vec(),
        fill,
        Stroke::new(1.0_f32, edge),
    ));
}

/// Folder mark in the tree. The caller decides the hit target.
pub fn paint_tree_disclosure(
    ui: &egui::Ui,
    rect: Rect,
    motion_on: bool,
    id: egui::Id,
    open: bool,
    hovered: bool,
    pressed: bool,
) {
    let open_t = fade(ui.ctx(), motion_on, id, open);
    let hover_t = hover(ui.ctx(), motion_on, id.with("hover"), hovered);
    let center = rect.center();
    if hover_t > 0.01 || open_t > 0.04 {
        let wash = theme::accent().gamma_multiply(0.08 * open_t + 0.20 * hover_t);
        ui.painter()
            .circle_filled(center, rect.height() * 0.36, wash);
    }
    paint_disclosure(ui.painter(), center, 4.6, open_t, hover_t, pressed);
}

/// SQL toolbar control. Closed is a quiet pill with a right-pointing triangle.
/// Open is a lit pill with the triangle turned down.
pub fn sql_toggle(ui: &mut egui::Ui, motion_on: bool, open: bool) -> egui::Response {
    let font = egui::TextStyle::Button.resolve(ui.style());
    let galley = ui.fonts(|fonts| fonts.layout_no_wrap("SQL".to_owned(), font, theme::text()));
    let height = ui.spacing().interact_size.y.max(28.0);
    let width = galley.rect.width() + 48.0;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click());
    let id = egui::Id::new("sql_disclosure");
    let open_t = fade(ui.ctx(), motion_on, id, open);
    let hover_t = hover(ui.ctx(), motion_on, id.with("hover"), resp.hovered());
    let pressed = resp.is_pointer_button_down_on();

    let fill = mix(theme::bg_raised(), theme::bg_selected(), open_t);
    let fill = mix(fill, egui::Color32::from_rgb(52, 70, 104), hover_t);
    let stroke = mix(theme::border(), theme::accent(), hover_t.max(open_t * 0.8));
    ui.painter().rect(
        rect,
        egui::CornerRadius::same(7),
        fill,
        Stroke::new(1.0_f32, stroke),
        egui::StrokeKind::Inside,
    );
    if open_t > 0.02 || hover_t > 0.02 {
        let band = Rect::from_min_max(rect.min, egui::pos2(rect.right(), rect.center().y));
        ui.painter().rect_filled(
            band.shrink(1.0),
            egui::CornerRadius {
                nw: 6,
                ne: 6,
                sw: 0,
                se: 0,
            },
            egui::Color32::WHITE.gamma_multiply(0.045 * open_t.max(hover_t)),
        );
    }

    let center = egui::pos2(rect.left() + 16.0, rect.center().y);
    if hover_t > 0.04 {
        ui.painter()
            .circle_filled(center, 9.0, theme::accent().gamma_multiply(0.16 * hover_t));
    }
    paint_disclosure(ui.painter(), center, 5.0, open_t, hover_t, pressed);

    let text_pos = egui::pos2(
        rect.left() + 28.0,
        rect.center().y - galley.rect.height() * 0.5,
    );
    let color = mix(theme::text_muted(), theme::text(), open_t.max(hover_t));
    ui.painter()
        .galley_with_override_text_color(text_pos, galley, color);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

#[allow(dead_code)] // Kept: S may want the Run bolt back.
/// A bolt across `rect`. `t` is 1 at the click and 0 when the strike is over.
/// The line draws on in the first part of the flash, then fades.
pub fn paint_bolt(painter: &egui::Painter, rect: Rect, t: f32) {
    if rect.width() < 8.0 || rect.height() < 2.0 {
        return;
    }
    let t = t.clamp(0.0, 1.0);
    let age = 1.0 - t;
    let reveal = (age / 0.35).clamp(0.08, 1.0);
    let alpha = if age < 0.35 {
        1.0
    } else {
        (t / 0.65).clamp(0.0, 1.0)
    };
    let points = reveal_points(&bolt_points(rect), reveal);
    if points.len() < 2 {
        return;
    }
    painter.rect_filled(rect, 4.0, theme::accent().gamma_multiply(0.10 * alpha));
    painter.add(Shape::line(
        points.clone(),
        Stroke::new(6.0_f32, theme::accent().gamma_multiply(0.30 * alpha)),
    ));
    painter.add(Shape::line(
        points.clone(),
        Stroke::new(1.6_f32, theme::bolt().gamma_multiply(alpha)),
    ));
    if let Some(&head) = points.last() {
        painter.circle_filled(head, 2.2 + alpha, theme::bolt().gamma_multiply(alpha));
    }
}

#[allow(dead_code)] // Kept: S may want the Run bolt back.
fn bolt_points(rect: Rect) -> Vec<Pos2> {
    let y = rect.center().y;
    let left = rect.left() + 6.0;
    let right = rect.right() - 6.0;
    let span = (right - left).max(1.0);
    let amp = (rect.height() * 0.28).clamp(3.0, 8.0);
    let xs = [0.0, 0.16, 0.30, 0.46, 0.62, 0.78, 1.0];
    let ys = [0.15, -0.85, 0.70, -0.55, 0.40, -0.20, 0.0];
    xs.into_iter()
        .zip(ys)
        .map(|(x, dy)| egui::pos2(left + span * x, y + amp * dy))
        .collect()
}

#[allow(dead_code)] // Kept: S may want the Run bolt back.
fn reveal_points(points: &[Pos2], reveal: f32) -> Vec<Pos2> {
    if points.len() < 2 || reveal <= 0.0 {
        return Vec::new();
    }
    if reveal >= 1.0 {
        return points.to_vec();
    }
    let mut total = 0.0;
    let mut lens = Vec::with_capacity(points.len() - 1);
    for pair in points.windows(2) {
        let len = pair[0].distance(pair[1]);
        lens.push(len);
        total += len;
    }
    if total <= f32::EPSILON {
        return vec![points[0]];
    }
    let budget = total * reveal;
    let mut out = vec![points[0]];
    let mut walked = 0.0;
    for (i, len) in lens.iter().enumerate() {
        if walked + *len >= budget {
            let frac = if *len <= f32::EPSILON {
                1.0
            } else {
                (budget - walked) / *len
            };
            let a = points[i];
            let b = points[i + 1];
            out.push(a + (b - a) * frac.clamp(0.0, 1.0));
            break;
        }
        walked += *len;
        out.push(points[i + 1]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mix_holds_the_endpoints_and_the_midpoint() {
        let a = Color32::from_rgb(0, 0, 0);
        let b = Color32::from_rgb(100, 50, 0);
        assert_eq!(mix(a, b, 0.0), a);
        assert_eq!(mix(a, b, 1.0), b);
        assert_eq!(mix(a, b, 0.5), Color32::from_rgb(50, 25, 0));
        assert_eq!(mix(a, b, -1.0), a);
        assert_eq!(mix(a, b, 2.0), b);
    }

    #[test]
    fn bolt_runs_from_the_left_of_the_toolbar_to_the_right() {
        let rect = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(200.0, 24.0));
        let points = bolt_points(rect);
        assert_eq!(points.len(), 7);
        assert!(points[0].x < points[6].x);
        assert!(points[0].x > rect.left());
        assert!(points[6].x < rect.right());
        let tip = reveal_points(&points, 0.25);
        assert!(tip.len() >= 2);
        assert!(tip.last().unwrap().x < points[6].x);
        assert_eq!(reveal_points(&points, 1.0).len(), 7);
        assert!(reveal_points(&points, 0.0).is_empty());
    }

    #[test]
    fn the_disclosure_triangle_turns_from_right_to_down() {
        let center = egui::pos2(40.0, 40.0);
        let closed = disclosure_points(center, 6.0, 0.0, 0.0);
        let open = disclosure_points(center, 6.0, 1.0, 0.0);
        assert!(closed[0].x > center.x, "closed tip points right");
        assert!((closed[0].y - center.y).abs() < 0.01);
        assert!(open[0].y > center.y, "open tip points down");
        assert!((open[0].x - center.x).abs() < 0.01);
        assert!(spin_scale(0.5, 0.0) > spin_scale(0.0, 0.0));
        assert!(spin_scale(0.0, 1.0) > spin_scale(0.0, 0.0));
        assert!((spin_scale(0.0, 0.0) - 1.0).abs() < 0.001);
        assert!((spin_scale(1.0, 0.0) - 1.0).abs() < 0.001);
    }
}
