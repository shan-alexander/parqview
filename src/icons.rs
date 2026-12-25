//! Small painted icons, so the UI never depends on a glyph the bundled fonts lack.

use eframe::egui::{self, Color32, Pos2, Rect, Stroke};

/// What kind of file a tree row holds. Picks the painted mark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileKind {
    Parquet,
    Csv,
    Sheet,
    Arrow,
    Json,
    Lines,
    Sql,
    Other,
}

pub fn file_kind(path: &std::path::Path) -> FileKind {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "parquet" => FileKind::Parquet,
        "csv" | "tsv" => FileKind::Csv,
        "xlsx" => FileKind::Sheet,
        "arrow" | "arrows" | "feather" => FileKind::Arrow,
        "json" => FileKind::Json,
        "jsonl" | "ndjson" => FileKind::Lines,
        "sql" => FileKind::Sql,
        _ => FileKind::Other,
    }
}

fn line(painter: &egui::Painter, a: Pos2, b: Pos2, stroke: Stroke) {
    painter.line_segment([a, b], stroke);
}

/// A 14 px mark for a file kind, centered in `rect`.
pub fn paint_file(painter: &egui::Painter, rect: Rect, kind: FileKind, color: Color32) {
    let c = rect.center();
    let s = Stroke::new(1.2_f32, color);
    let page = Rect::from_center_size(c, egui::vec2(10.0, 12.0));
    match kind {
        FileKind::Parquet => {
            // Three columns, the middle one filled: a columnar file.
            for (i, x) in [-4.5_f32, -1.5, 1.5].into_iter().enumerate() {
                let col =
                    Rect::from_min_size(egui::pos2(c.x + x, c.y - 5.0), egui::vec2(3.0, 10.0));
                if i == 1 {
                    painter.rect_filled(col, 0.5, color);
                } else {
                    painter.rect_stroke(col, 0.5, s, egui::StrokeKind::Inside);
                }
            }
        }
        FileKind::Csv | FileKind::Sheet => {
            painter.rect_stroke(page, 1.5, s, egui::StrokeKind::Inside);
            for y in [-2.0_f32, 2.0] {
                line(
                    painter,
                    egui::pos2(page.left(), c.y + y),
                    egui::pos2(page.right(), c.y + y),
                    s,
                );
            }
            let xs: &[f32] = if kind == FileKind::Sheet {
                &[-1.7, 1.7]
            } else {
                &[0.0]
            };
            for x in xs {
                line(
                    painter,
                    egui::pos2(c.x + x, page.top()),
                    egui::pos2(c.x + x, page.bottom()),
                    s,
                );
            }
        }
        FileKind::Arrow => {
            line(
                painter,
                egui::pos2(c.x - 5.0, c.y),
                egui::pos2(c.x + 4.0, c.y),
                s,
            );
            line(
                painter,
                egui::pos2(c.x + 1.0, c.y - 3.5),
                egui::pos2(c.x + 4.5, c.y),
                s,
            );
            line(
                painter,
                egui::pos2(c.x + 1.0, c.y + 3.5),
                egui::pos2(c.x + 4.5, c.y),
                s,
            );
        }
        FileKind::Json => {
            let font = egui::FontId::monospace(11.0);
            painter.text(c, egui::Align2::CENTER_CENTER, "{ }", font, color);
        }
        FileKind::Lines => {
            for y in [-3.5_f32, 0.0, 3.5] {
                painter.circle_filled(egui::pos2(c.x - 4.5, c.y + y), 1.0, color);
                line(
                    painter,
                    egui::pos2(c.x - 2.0, c.y + y),
                    egui::pos2(c.x + 5.0, c.y + y),
                    s,
                );
            }
        }
        FileKind::Sql => {
            let font = egui::FontId::proportional(11.0);
            painter.text(c, egui::Align2::CENTER_CENTER, "Σ", font, color);
        }
        FileKind::Other => {
            painter.circle_filled(c, 1.6, color);
        }
    }
}

/// Folder mark for a directory row.
pub fn paint_folder(painter: &egui::Painter, rect: Rect, color: Color32) {
    let c = rect.center();
    let body = Rect::from_min_max(
        egui::pos2(c.x - 6.0, c.y - 3.5),
        egui::pos2(c.x + 6.0, c.y + 5.0),
    );
    let tab = Rect::from_min_max(
        egui::pos2(c.x - 6.0, c.y - 5.5),
        egui::pos2(c.x - 1.0, c.y - 3.0),
    );
    painter.rect_filled(tab, 1.0, color.gamma_multiply(0.8));
    painter.rect_filled(body, 1.5, color.gamma_multiply(0.8));
}

/// Check mark drawn with two strokes.
pub fn paint_check(painter: &egui::Painter, center: Pos2, size: f32, color: Color32) {
    let s = Stroke::new((size * 0.16).max(1.4), color);
    let a = egui::pos2(center.x - size * 0.45, center.y + size * 0.02);
    let b = egui::pos2(center.x - size * 0.12, center.y + size * 0.36);
    let d = egui::pos2(center.x + size * 0.48, center.y - size * 0.34);
    painter.line_segment([a, b], s);
    painter.line_segment([b, d], s);
}

/// Status text split into a leading mark and the rest.
/// Older status strings start with "✓ " or "● "; those marks are painted instead.
pub fn split_status_mark(status: &str) -> (bool, &str) {
    for mark in ["✓ ", "● "] {
        if let Some(rest) = status.strip_prefix(mark) {
            return (true, rest);
        }
    }
    (false, status)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_marks_are_split_off_for_painting() {
        assert_eq!(
            split_status_mark("✓ query  ·  3 cols"),
            (true, "query  ·  3 cols")
        );
        assert_eq!(
            split_status_mark("● a.parquet (parquet)"),
            (true, "a.parquet (parquet)")
        );
        assert_eq!(
            split_status_mark("copied 3×2 TSV"),
            (false, "copied 3×2 TSV")
        );
    }

    #[test]
    fn file_kinds_follow_extensions() {
        use std::path::Path;
        assert_eq!(file_kind(Path::new("a.CSV")), FileKind::Csv);
        assert_eq!(file_kind(Path::new("a.feather")), FileKind::Arrow);
        assert_eq!(file_kind(Path::new("a.ndjson")), FileKind::Lines);
        assert_eq!(file_kind(Path::new("a.bin")), FileKind::Other);
    }
}
