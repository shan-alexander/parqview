//! SQL coloring for the editor. egui paints the sections. No syntax crate.

use std::sync::Arc;

use eframe::egui::{self, Color32};

use crate::theme;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tone {
    Keyword,
    String,
    Number,
    Comment,
    Text,
}

/// Last highlighted statement, so a quiet frame does not lex again.
#[derive(Default)]
pub struct SqlPaint {
    text: String,
    font_size: f32,
    job: egui::text::LayoutJob,
}

/// A brief background on a byte range. Applied to a clone, never the cache.
#[derive(Clone, Copy, Debug)]
pub struct NameGlow {
    pub start_byte: usize,
    pub end_byte: usize,
    pub alpha: f32,
}

pub fn galley(
    paint: &mut SqlPaint,
    ui: &egui::Ui,
    text: &str,
    wrap: f32,
    glow: Option<NameGlow>,
) -> Arc<egui::Galley> {
    let font = egui::TextStyle::Monospace.resolve(ui.style());
    if paint.text != text || (paint.font_size - font.size).abs() > 0.1 {
        paint.text.clear();
        paint.text.push_str(text);
        paint.font_size = font.size;
        paint.job = layout_job(text, font);
    }
    let mut job = paint.job.clone();
    job.wrap.max_width = wrap;
    if let Some(glow) = glow {
        paint_glow(&mut job, glow);
    }
    ui.fonts(|fonts| fonts.layout_job(job))
}

fn paint_glow(job: &mut egui::text::LayoutJob, glow: NameGlow) {
    if glow.alpha <= 0.01 || glow.start_byte >= glow.end_byte {
        return;
    }
    let bg = theme::accent().gamma_multiply(0.45 * glow.alpha.clamp(0.0, 1.0));
    let mut next = Vec::with_capacity(job.sections.len() + 2);
    for section in std::mem::take(&mut job.sections) {
        let start = section.byte_range.start;
        let end = section.byte_range.end;
        let lo = start.max(glow.start_byte);
        let hi = end.min(glow.end_byte);
        if lo >= hi {
            next.push(section);
            continue;
        }
        if start < lo {
            let mut left = section.clone();
            left.byte_range = start..lo;
            next.push(left);
        }
        let mut mid = section.clone();
        mid.byte_range = lo..hi;
        mid.format.background = bg;
        if start < lo {
            mid.leading_space = 0.0;
        }
        next.push(mid);
        if hi < end {
            let mut right = section;
            right.byte_range = hi..end;
            right.leading_space = 0.0;
            next.push(right);
        }
    }
    job.sections = next;
}

fn layout_job(text: &str, font: egui::FontId) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    for (tone, start, end) in sql_tones(text) {
        job.append(
            &text[start..end],
            0.0,
            egui::TextFormat {
                font_id: font.clone(),
                color: tone_color(tone),
                ..Default::default()
            },
        );
    }
    job
}

fn tone_color(tone: Tone) -> Color32 {
    match tone {
        Tone::Keyword => theme::sql_keyword(),
        Tone::String => theme::sql_string(),
        Tone::Number => theme::sql_number(),
        Tone::Comment => theme::text_muted(),
        Tone::Text => theme::text(),
    }
}

const KEYWORDS: &[&str] = &[
    "all",
    "alter",
    "and",
    "as",
    "asc",
    "between",
    "by",
    "case",
    "cast",
    "collate",
    "copy",
    "create",
    "cross",
    "current",
    "delete",
    "desc",
    "describe",
    "distinct",
    "drop",
    "else",
    "end",
    "except",
    "exists",
    "explain",
    "extract",
    "false",
    "fetch",
    "filter",
    "first",
    "following",
    "from",
    "full",
    "glob",
    "group",
    "groups",
    "having",
    "ilike",
    "in",
    "inner",
    "insert",
    "intersect",
    "interval",
    "into",
    "is",
    "join",
    "last",
    "lateral",
    "left",
    "like",
    "limit",
    "natural",
    "next",
    "not",
    "null",
    "nulls",
    "offset",
    "on",
    "only",
    "or",
    "order",
    "outer",
    "over",
    "partition",
    "preceding",
    "qualify",
    "range",
    "replace",
    "right",
    "row",
    "rows",
    "sample",
    "select",
    "set",
    "show",
    "summarize",
    "table",
    "tablesample",
    "then",
    "to",
    "true",
    "try_cast",
    "unbounded",
    "union",
    "unnest",
    "update",
    "using",
    "values",
    "view",
    "when",
    "where",
    "window",
    "with",
    "within",
];

fn is_sql_keyword(word: &str) -> bool {
    KEYWORDS.iter().any(|kw| kw.eq_ignore_ascii_case(word))
}

/// Byte ranges. Quoted identifiers stay [`Tone::Text`], so `"SELECT"` is not a keyword.
fn sql_tones(text: &str) -> Vec<(Tone, usize, usize)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'-' && bytes.get(i + 1) == Some(&b'-') {
            let start = i;
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            out.push((Tone::Comment, start, i));
            continue;
        }
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let start = i;
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            if i + 1 < bytes.len() {
                i += 2;
            } else {
                i = bytes.len();
            }
            out.push((Tone::Comment, start, i));
            continue;
        }
        if bytes[i] == b'\'' {
            let start = i;
            i = consume_quoted(bytes, i, b'\'');
            out.push((Tone::String, start, i));
            continue;
        }
        if bytes[i] == b'"' || bytes[i] == b'`' {
            let start = i;
            i = consume_quoted(bytes, i, bytes[i]);
            out.push((Tone::Text, start, i));
            continue;
        }
        if is_number_start(bytes, i) {
            let start = i;
            i = consume_number(bytes, i);
            out.push((Tone::Number, start, i));
            continue;
        }
        if is_ident_start(bytes[i]) {
            let start = i;
            i += 1;
            while i < bytes.len() && is_ident_byte(bytes[i]) {
                i += 1;
            }
            let tone = if is_sql_keyword(&text[start..i]) {
                Tone::Keyword
            } else {
                Tone::Text
            };
            out.push((tone, start, i));
            continue;
        }
        let start = i;
        i += text[i..]
            .chars()
            .next()
            .map(|ch| ch.len_utf8())
            .unwrap_or(1);
        while i < bytes.len() && is_plain(bytes, i) {
            i += text[i..]
                .chars()
                .next()
                .map(|ch| ch.len_utf8())
                .unwrap_or(1);
        }
        out.push((Tone::Text, start, i));
    }
    out
}

fn consume_quoted(bytes: &[u8], start: usize, quote: u8) -> usize {
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == quote {
            if bytes.get(i + 1) == Some(&quote) {
                i += 2;
                continue;
            }
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

fn is_number_start(bytes: &[u8], i: usize) -> bool {
    if bytes[i].is_ascii_digit() {
        return i == 0 || !is_ident_byte(bytes[i - 1]);
    }
    bytes[i] == b'.'
        && bytes.get(i + 1).is_some_and(|b| b.is_ascii_digit())
        && (i == 0 || !is_ident_byte(bytes[i - 1]))
}

fn consume_number(bytes: &[u8], start: usize) -> usize {
    let mut i = start;
    let mut saw_dot = false;
    if bytes[i] == b'.' {
        saw_dot = true;
        i += 1;
    }
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if !saw_dot && i < bytes.len() && bytes[i] == b'.' {
        let next = i + 1;
        if next < bytes.len() && bytes[next].is_ascii_digit() {
            i = next + 1;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
        }
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        let mut j = i + 1;
        if j < bytes.len() && (bytes[j] == b'+' || bytes[j] == b'-') {
            j += 1;
        }
        if j < bytes.len() && bytes[j].is_ascii_digit() {
            i = j + 1;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
        }
    }
    i
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_plain(bytes: &[u8], i: usize) -> bool {
    let b = bytes[i];
    if b == b'-' && bytes.get(i + 1) == Some(&b'-') {
        return false;
    }
    if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
        return false;
    }
    if b == b'\'' || b == b'"' || b == b'`' {
        return false;
    }
    if is_number_start(bytes, i) || is_ident_start(b) {
        return false;
    }
    b < 128
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pieces(sql: &str) -> Vec<(Tone, &str)> {
        sql_tones(sql)
            .into_iter()
            .map(|(tone, start, end)| (tone, &sql[start..end]))
            .collect()
    }

    #[test]
    fn keywords_strings_numbers_and_comments_keep_their_tones() {
        assert_eq!(
            pieces("SELECT 1"),
            vec![
                (Tone::Keyword, "SELECT"),
                (Tone::Text, " "),
                (Tone::Number, "1")
            ]
        );
        assert_eq!(pieces("'it''s'"), vec![(Tone::String, "'it''s'")]);
        assert_eq!(
            pieces("SELECT 'SELECT'"),
            vec![
                (Tone::Keyword, "SELECT"),
                (Tone::Text, " "),
                (Tone::String, "'SELECT'"),
            ]
        );
        assert_eq!(pieces("selected"), vec![(Tone::Text, "selected")]);
        assert_eq!(pieces("\"SELECT\""), vec![(Tone::Text, "\"SELECT\"")]);
        assert_eq!(
            pieces("-- hi\nFROM"),
            vec![
                (Tone::Comment, "-- hi"),
                (Tone::Text, "\n"),
                (Tone::Keyword, "FROM")
            ]
        );
        assert_eq!(pieces("/* a */"), vec![(Tone::Comment, "/* a */")]);
        assert_eq!(pieces("1.5e-2"), vec![(Tone::Number, "1.5e-2")]);
        assert!(pieces("SELECT * FROM t")
            .iter()
            .any(|(tone, text)| { *tone == Tone::Keyword && *text == "FROM" }));
    }

    #[test]
    fn a_name_glow_splits_only_the_bytes_it_covers() {
        let mut job = egui::text::LayoutJob::default();
        job.append(
            "SELECT",
            4.0,
            egui::TextFormat {
                font_id: egui::FontId::monospace(14.0),
                ..Default::default()
            },
        );
        paint_glow(
            &mut job,
            NameGlow {
                start_byte: 2,
                end_byte: 5,
                alpha: 1.0,
            },
        );
        assert_eq!(job.sections.len(), 3);
        assert_eq!(job.sections[0].byte_range, 0..2);
        assert_eq!(job.sections[0].leading_space, 4.0);
        assert_eq!(job.sections[1].byte_range, 2..5);
        assert_eq!(job.sections[1].leading_space, 0.0);
        assert!(job.sections[1].format.background.a() > 0);
        assert_eq!(job.sections[2].byte_range, 5..6);
        assert_eq!(job.sections[2].leading_space, 0.0);
        assert_eq!(job.sections[2].format.background.a(), 0);
    }
}
