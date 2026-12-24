//! Excel workbooks. Sheet names and the used range come from the xlsx zip.
//! DuckDB's excel extension does the cell reading.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use anyhow::{bail, Context, Result};
use zip::ZipArchive;

use crate::duck::{self, path_sql};

/// A used range wider than this is clipped. Excel's dimension can name every
/// column on the sheet, and a grid that wide is not a table preview.
const MAX_GRID_COLS: u32 = 64;
const MAX_GRID_ROWS: u32 = 4096;

struct SheetInfo {
    name: String,
    /// Clipped used range. `None` when the sheet has no cells.
    cols: Option<u32>,
    rows: Option<u32>,
}

pub fn is_workbook(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("xlsx"))
}

pub struct Workbook {
    sheets: Vec<SheetInfo>,
}

/// What an open workbook is showing.
pub struct LoadedSheet {
    pub relation: String,
    pub sheets: Vec<String>,
    pub sheet: String,
}

impl Workbook {
    pub fn open(path: &Path) -> Result<Self> {
        let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
        let mut zip = ZipArchive::new(file).context("xlsx is not a zip workbook")?;
        let workbook = read_zip_text(&mut zip, "xl/workbook.xml")?;
        let rels = read_zip_text(&mut zip, "xl/_rels/workbook.xml.rels").unwrap_or_default();
        let targets = relationship_targets(&rels);
        let mut sheets = Vec::new();
        for (name, rid) in sheet_entries(&workbook) {
            let bounds = targets.get(&rid).and_then(|part| {
                read_zip_text(&mut zip, part)
                    .ok()
                    .and_then(|xml| used_bounds(&xml))
            });
            sheets.push(SheetInfo {
                name,
                cols: bounds.map(|(cols, _)| cols),
                rows: bounds.map(|(_, rows)| rows),
            });
        }
        if sheets.is_empty() {
            bail!("workbook has no sheets");
        }
        Ok(Self { sheets })
    }

    pub fn names(&self) -> Vec<String> {
        self.sheets.iter().map(|sheet| sheet.name.clone()).collect()
    }

    pub fn pick<'a>(&'a self, requested: Option<&str>) -> Result<&'a str> {
        let Some(name) = requested else {
            return Ok(self.sheets[0].name.as_str());
        };
        if let Some(sheet) = self.sheets.iter().find(|sheet| sheet.name == name) {
            return Ok(sheet.name.as_str());
        }
        let have = self
            .sheets
            .iter()
            .map(|sheet| sheet.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        bail!("no sheet \"{name}\" (workbook has {have})");
    }

    /// Header row, inferred types. This is the read for a real table.
    pub fn table_sql(&self, path: &Path, sheet: &str) -> String {
        format!(
            "read_xlsx({}, sheet := {}, header := true)",
            path_sql(path),
            sql_quote(sheet)
        )
    }

    /// Column letters and raw cells, including blanks and a title row.
    /// A sheet with no cells is a single blank cell, not an error.
    pub fn grid_sql(&self, path: &Path, sheet: &str) -> String {
        let info = self.sheets.iter().find(|info| info.name == sheet);
        let cols = info.and_then(|info| info.cols).unwrap_or(1);
        let rows = info.and_then(|info| info.rows).unwrap_or(1);
        let range = format!("A1:{}{rows}", col_letters(cols));
        format!(
            "read_xlsx({}, sheet := {}, header := false, all_varchar := true, stop_at_empty := false, empty_as_varchar := true, range := '{}')",
            path_sql(path),
            sql_quote(sheet),
            range
        )
    }
}

/// Open one sheet. A table read that returns no rows, or that DuckDB rejects,
/// is tried again as a spreadsheet grid.
pub fn load(path: &Path, requested: Option<&str>) -> Result<LoadedSheet> {
    let book = Workbook::open(path)?;
    let sheet = book.pick(requested)?.to_string();
    let relation = register_sheet(path, &book, &sheet)?;
    Ok(LoadedSheet {
        relation,
        sheets: book.names(),
        sheet,
    })
}

/// `SELECT` text for a sheet, without running it. The first sheet when `requested` is absent.
pub fn table_relation(path: &Path, requested: Option<&str>) -> Result<String> {
    let book = Workbook::open(path)?;
    let sheet = book.pick(requested)?;
    Ok(book.table_sql(path, sheet))
}

fn register_sheet(path: &Path, book: &Workbook, sheet: &str) -> Result<String> {
    let table = book.table_sql(path, sheet);
    let table_ok = duck::register_data(&table).is_ok();
    let has_rows = table_ok && duck::count_relation("data").ok() != Some(0);
    if table_ok && has_rows {
        return Ok(table);
    }
    let grid = book.grid_sql(path, sheet);
    if duck::register_data(&grid).is_ok() {
        return Ok(grid);
    }
    if table_ok {
        duck::register_data(&table)?;
        return Ok(table);
    }
    duck::register_data(&grid).with_context(|| format!("reading sheet {sheet}"))?;
    Ok(grid)
}

fn read_zip_text<R: Read + std::io::Seek>(zip: &mut ZipArchive<R>, name: &str) -> Result<String> {
    let want = name.replace('\\', "/");
    let index = zip
        .index_for_name(&want)
        .or_else(|| {
            (0..zip.len()).find(|&i| {
                zip.name_for_index(i)
                    .is_some_and(|entry| entry.replace('\\', "/").eq_ignore_ascii_case(&want))
            })
        })
        .with_context(|| format!("xlsx is missing {want}"))?;
    let mut file = zip.by_index(index)?;
    let mut text = String::new();
    file.read_to_string(&mut text)
        .with_context(|| format!("read {want}"))?;
    Ok(text)
}

fn sheet_entries(workbook_xml: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for tag in xml_tags(workbook_xml, "sheet") {
        let Some(name) = attr_value(&tag, "name") else {
            continue;
        };
        let rid = attr_value(&tag, "r:id").unwrap_or_default();
        if !name.is_empty() {
            out.push((name, rid));
        }
    }
    out
}

fn relationship_targets(rels_xml: &str) -> std::collections::HashMap<String, String> {
    let mut out = std::collections::HashMap::new();
    for tag in xml_tags(rels_xml, "Relationship") {
        let Some(id) = attr_value(&tag, "Id") else {
            continue;
        };
        let Some(target) = attr_value(&tag, "Target") else {
            continue;
        };
        out.insert(id, zip_target(&target));
    }
    out
}

fn zip_target(target: &str) -> String {
    let target = target.replace('\\', "/");
    let target = target.trim_start_matches('/');
    if target.starts_with("xl/") {
        target.to_string()
    } else {
        format!("xl/{target}")
    }
}

fn xml_tags<'a>(xml: &'a str, element: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    let needle = format!("<{element}");
    let mut rest = xml;
    while let Some(at) = rest.find(&needle) {
        let after = &rest[at + needle.len()..];
        let boundary_ok = after
            .chars()
            .next()
            .is_some_and(|c| c.is_whitespace() || c == '>' || c == '/');
        if !boundary_ok {
            rest = &rest[at + needle.len()..];
            continue;
        }
        let Some(end) = after.find('>') else {
            break;
        };
        out.push(&after[..end]);
        rest = &after[end + 1..];
    }
    out
}

fn attr_value(tag: &str, name: &str) -> Option<String> {
    let bytes = tag.as_bytes();
    let key = name.as_bytes();
    let mut i = 0;
    while i + key.len() < bytes.len() {
        let starts = bytes[i..].starts_with(key);
        let bounded = i == 0 || bytes[i - 1].is_ascii_whitespace();
        if starts && bounded && bytes.get(i + key.len()) == Some(&b'=') {
            let mut j = i + key.len() + 1;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            let quote = *bytes.get(j)?;
            if quote != b'"' && quote != b'\'' {
                return None;
            }
            j += 1;
            let start = j;
            while j < bytes.len() && bytes[j] != quote {
                j += 1;
            }
            return Some(xml_unescape(&tag[start..j]));
        }
        i += 1;
    }
    None
}

fn xml_unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        let Some(end) = rest.find(';') else {
            out.push('&');
            out.push_str(rest);
            return out;
        };
        let code = &rest[..end];
        rest = &rest[end + 1..];
        match code {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            _ if code.starts_with("#x") || code.starts_with("#X") => {
                if let Some(c) = u32::from_str_radix(&code[2..], 16)
                    .ok()
                    .and_then(char::from_u32)
                {
                    out.push(c);
                }
            }
            _ if code.starts_with('#') => {
                if let Some(c) = code[1..].parse::<u32>().ok().and_then(char::from_u32) {
                    out.push(c);
                }
            }
            _ => {
                out.push('&');
                out.push_str(code);
                out.push(';');
            }
        }
    }
    out.push_str(rest);
    out
}

/// Largest cell in the worksheet, clipped to the preview grid. `None` when the sheet has no cells.
pub fn used_bounds(xml: &str) -> Option<(u32, u32)> {
    let bytes = xml.as_bytes();
    let mut i = 0;
    let mut max_col = 0u32;
    let mut max_row = 0u32;
    let mut saw = false;
    while i + 3 < bytes.len() {
        if bytes[i] == b'r' && bytes[i + 1] == b'=' && bytes[i + 2] == b'"' {
            let start = i + 3;
            let mut end = start;
            while end < bytes.len() && bytes[end] != b'"' {
                end += 1;
            }
            if let Some((col, row)) = cell_ref(&xml[start..end]) {
                saw = true;
                max_col = max_col.max(col);
                max_row = max_row.max(row);
            }
            i = end.saturating_add(1);
            continue;
        }
        i += 1;
    }
    if !saw {
        return None;
    }
    Some((
        max_col.clamp(1, MAX_GRID_COLS),
        max_row.clamp(1, MAX_GRID_ROWS),
    ))
}

fn cell_ref(token: &str) -> Option<(u32, u32)> {
    let bytes = token.as_bytes();
    let mut cols = 0u32;
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_uppercase() && i < 3 {
        cols = cols * 26 + u32::from(bytes[i] - b'A' + 1);
        i += 1;
    }
    if i == 0 || i == bytes.len() || cols == 0 {
        return None;
    }
    let row: u32 = token[i..].parse().ok()?;
    if row == 0 {
        return None;
    }
    Some((cols, row))
}

fn col_letters(mut n: u32) -> String {
    let mut out = Vec::new();
    while n > 0 {
        n -= 1;
        out.push(b'A' + (n % 26) as u8);
        n /= 26;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_else(|_| "A".into())
}

fn sql_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sheet_names_keep_order_and_unescape() {
        let xml = r#"<sheets>
            <sheet name="Sales" sheetId="1" r:id="rId1"/>
            <sheet name="Notes &amp; Ideas" sheetId="2" r:id="rId2"/>
        </sheets>"#;
        let sheets = sheet_entries(xml);
        assert_eq!(sheets[0].0, "Sales");
        assert_eq!(sheets[0].1, "rId1");
        assert_eq!(sheets[1].0, "Notes & Ideas");
    }

    #[test]
    fn used_bounds_follow_cells_and_clip_a_huge_sheet() {
        let xml = r#"<dimension ref="A1:XFD1048576"/>
            <row r="1"><c r="A1" t="inlineStr"><is><t>Quarterly notes</t></is></c></row>
            <row r="3"><c r="A3"><v>see</v></c><c r="C3"><v>42</v></c></row>"#;
        assert_eq!(used_bounds(xml), Some((3, 3)));

        let wide = r#"<c r="A1"/><c r="BZ9"/><c r="ZZ100000"/>"#;
        assert_eq!(used_bounds(wide), Some((MAX_GRID_COLS, MAX_GRID_ROWS)));
        assert!(used_bounds("<sheetData/>").is_none());
        assert_eq!(col_letters(1), "A");
        assert_eq!(col_letters(26), "Z");
        assert_eq!(col_letters(64), "BL");
    }

    fn fixture_xlsx(path: &Path) {
        use std::io::Write;
        use zip::write::SimpleFileOptions;
        use zip::CompressionMethod;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        let files = [
            (
                "[Content_Types].xml",
                r#"<?xml version="1.0" encoding="UTF-8"?>
                <Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
                  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
                  <Default Extension="xml" ContentType="application/xml"/>
                  <Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
                  <Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
                  <Override PartName="/xl/worksheets/sheet2.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
                </Types>"#,
            ),
            (
                "_rels/.rels",
                r#"<?xml version="1.0" encoding="UTF-8"?>
                <Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
                  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
                </Relationships>"#,
            ),
            (
                "xl/workbook.xml",
                r#"<?xml version="1.0" encoding="UTF-8"?>
                <workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
                  <sheets>
                    <sheet name="Sales" sheetId="1" r:id="rId1"/>
                    <sheet name="Notes &amp; Ideas" sheetId="2" r:id="rId2"/>
                  </sheets>
                </workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<?xml version="1.0" encoding="UTF-8"?>
                <Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
                  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
                  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/>
                </Relationships>"#,
            ),
            (
                "xl/worksheets/sheet1.xml",
                r#"<?xml version="1.0" encoding="UTF-8"?>
                <worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
                  <sheetData>
                    <row r="1">
                      <c r="A1" t="inlineStr"><is><t>id</t></is></c>
                      <c r="B1" t="inlineStr"><is><t>name</t></is></c>
                    </row>
                    <row r="2">
                      <c r="A2"><v>1</v></c>
                      <c r="B2" t="inlineStr"><is><t>Ada</t></is></c>
                    </row>
                  </sheetData>
                </worksheet>"#,
            ),
            (
                "xl/worksheets/sheet2.xml",
                r#"<?xml version="1.0" encoding="UTF-8"?>
                <worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
                  <sheetData>
                    <row r="1"><c r="A1" t="inlineStr"><is><t>Quarterly notes</t></is></c></row>
                    <row r="3">
                      <c r="A3" t="inlineStr"><is><t>see</t></is></c>
                      <c r="C3"><v>42</v></c>
                    </row>
                  </sheetData>
                </worksheet>"#,
            ),
        ];
        for (name, body) in files {
            zip.start_file(name, opts).unwrap();
            zip.write_all(body.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn workbook_lists_sheets_and_grids_a_title_sheet() {
        let path = std::env::temp_dir().join(format!(
            "parqview-xlsx-{}-{}.xlsx",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fixture_xlsx(&path);
        let book = Workbook::open(&path).expect("workbook");
        assert_eq!(
            book.names(),
            vec!["Sales".to_string(), "Notes & Ideas".to_string()]
        );
        let sales = book.table_sql(&path, "Sales");
        assert!(sales.contains("header := true"), "{sales}");
        assert!(sales.contains("sheet := 'Sales'"), "{sales}");
        let notes = book.grid_sql(&path, "Notes & Ideas");
        assert!(notes.contains("header := false"), "{notes}");
        assert!(notes.contains("all_varchar := true"), "{notes}");
        assert!(notes.contains("range := 'A1:C3'"), "{notes}");
        assert!(notes.contains("sheet := 'Notes & Ideas'"), "{notes}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_table_sheet_keeps_headers_and_a_title_sheet_stays_a_grid() {
        if std::process::Command::new(duck::duckdb_bin())
            .arg("--version")
            .output()
            .is_err()
        {
            return;
        }
        let path = std::env::temp_dir().join(format!(
            "parqview-xlsx-read-{}-{}.xlsx",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fixture_xlsx(&path);
        let sales = load(&path, Some("Sales")).expect("sales");
        assert_eq!(sales.sheet, "Sales");
        assert_eq!(
            sales.sheets,
            vec!["Sales".to_string(), "Notes & Ideas".to_string()]
        );
        assert!(
            sales.relation.contains("header := true"),
            "{}",
            sales.relation
        );
        let table = duck::query_json("SELECT * FROM data").expect("sales rows");
        assert!(
            table.columns.iter().any(|c| c == "id"),
            "{:?}",
            table.columns
        );
        assert!(
            table.columns.iter().any(|c| c == "name"),
            "{:?}",
            table.columns
        );
        assert_eq!(table.rows.len(), 1);

        let opened = crate::jobs::open_file(path.clone(), 20, false, Some("Notes & Ideas".into()));
        let _ = std::fs::remove_file(&path);
        match opened {
            crate::jobs::OpenOutcome::Loaded(loaded) => {
                assert!(loaded.error.is_none(), "{:?}", loaded.error);
                assert_eq!(loaded.sheet.as_deref(), Some("Notes & Ideas"));
                assert_eq!(loaded.sheets.len(), 2);
                assert!(
                    loaded.relation.contains("range := 'A1:C3'"),
                    "{}",
                    loaded.relation
                );
                let grid = loaded.result.expect("grid");
                assert!(grid.columns.iter().any(|c| c == "A"), "{:?}", grid.columns);
                assert!(grid.columns.iter().any(|c| c == "C"), "{:?}", grid.columns);
                let mut saw_title = false;
                let mut saw_value = false;
                for row in &grid.rows {
                    for cell in row {
                        let Some(text) = cell.as_str() else { continue };
                        if text.contains("Quarterly") {
                            saw_title = true;
                        }
                        if text.contains('4') && text.contains('2') {
                            saw_value = true;
                        }
                    }
                }
                assert!(saw_title, "title cell should stay visible: {grid:?}");
                assert!(saw_value, "sparse cell should stay visible: {grid:?}");
            }
            crate::jobs::OpenOutcome::Rejected { message } => panic!("{message}"),
        }
    }
}
