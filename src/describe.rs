//! Intelligent table describe: grain detection + column profiles + ethereal derives.

use std::path::Path;

use anyhow::{bail, Context, Result};

use crate::book;
use crate::derive::{self, DerivedCol};
use crate::duck::{self, read_path_sql, Cell, QueryResult};

#[derive(Debug, Clone)]
struct ColMeta {
    name: String,
    dtype: String,
    /// True for ethereal pv_deriv_* columns (not on disk).
    derived: bool,
}

/// Run full intelligent describe for a tabular file path.
///
/// One DESCRIBE, one aggregate over every column, and one grain check.
/// `derive_columns` adds the currency and numeric-string sample. The aggregate
/// replaces a per-column `UNION ALL`.
pub fn describe_table(
    path: &Path,
    derive_columns: bool,
    sheet: Option<&str>,
) -> Result<(QueryResult, String)> {
    if book::is_workbook(path) {
        book::load(path, sheet)?;
    } else {
        let relation = relation_sql(path)?;
        register_relation(&relation)?;
    }
    let base = "data";
    let described = derive::list_columns(base)?;
    let derived = if derive_columns {
        derive::detect_derived_from(base, &described).unwrap_or_default()
    } else {
        Vec::new()
    };
    let source = derive::enhanced_from(base, &derived);
    let cols = column_metas_from(&described, &derived);
    if cols.is_empty() {
        bail!("no columns found");
    }

    let agg =
        duck::query_json(&profile_aggregate_sql(&source, &cols)).context("column profile query")?;
    let n = agg
        .rows
        .first()
        .and_then(|row| agg.get(row, "n"))
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);

    if n == 0 {
        let profile = shape_profile(&cols, &agg);
        let physical_cols = cols.iter().filter(|c| !c.derived).count();
        let summary = format!("describe · 0 rows · {physical_cols} cols · (empty table)");
        return Ok((profile, summary));
    }

    let physical: Vec<ColMeta> = cols.iter().filter(|c| !c.derived).cloned().collect();
    let unique_map = unique_counts(&cols, &agg);
    let grain = detect_grain(&physical, &unique_map, n);
    let grain_stats = if grain.is_empty() {
        None
    } else {
        query_grain(&source, &grain)?
    };
    let grain_status = grain_note(&grain, grain_stats.as_ref(), n);

    let grain_label = if grain.is_empty() {
        "(none detected)".to_string()
    } else {
        grain.join(", ")
    };
    let derive_note = if derived.is_empty() {
        "none".into()
    } else {
        derived
            .iter()
            .map(|d| d.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };

    let mut profile = shape_profile(&cols, &agg);
    profile.columns.push("detected_grain".into());
    profile.columns.push("grain_note".into());
    profile.columns.push("derived_cols".into());
    profile.types.push("VARCHAR".into());
    profile.types.push("VARCHAR".into());
    profile.types.push("VARCHAR".into());
    for row in &mut profile.rows {
        row.push(Cell::Text(grain_label.clone()));
        row.push(Cell::Text(grain_status.clone()));
        row.push(Cell::Text(derive_note.clone()));
    }
    if let Some(stats) = grain_stats {
        profile = merge_grain_header(profile, &grain, n, &stats, &grain_status);
    }
    profile.row_count_hint = Some(profile.rows.len() as u64);

    let summary = format!(
        "describe · {n} rows · {} cols (+{} derived) · grain: {grain_label} · {grain_status}",
        physical.len(),
        derived.len()
    );
    Ok((profile, summary))
}

struct GrainStats {
    groups: u64,
    max_per: u64,
}

fn merge_grain_header(
    mut profile: QueryResult,
    grain: &[String],
    n: u64,
    stats: &GrainStats,
    note: &str,
) -> QueryResult {
    let cols = profile.columns.clone();
    let mut r = vec![Cell::Null; cols.len()];
    set_col(
        &cols,
        &mut r,
        "metric_type",
        Cell::Text("grain_summary".into()),
    );
    set_col(&cols, &mut r, "column_name", Cell::Text(grain.join(" + ")));
    set_col(&cols, &mut r, "data_type", Cell::Text("GRAIN".into()));
    set_col(&cols, &mut r, "row_count", Cell::Number(n.to_string()));
    set_col(
        &cols,
        &mut r,
        "unique_count",
        Cell::Number(stats.groups.to_string()),
    );
    if n > 0 {
        set_col(
            &cols,
            &mut r,
            "coverage_rate",
            Cell::Number(format!("{:.4}", stats.groups as f64 / n as f64)),
        );
    }
    set_col(
        &cols,
        &mut r,
        "detected_grain",
        Cell::Text(grain.join(", ")),
    );
    set_col(&cols, &mut r, "grain_note", Cell::Text(note.into()));
    let mut header_rows = vec![r];
    header_rows.append(&mut profile.rows);
    profile.rows = header_rows;
    profile
}

fn set_col(cols: &[String], row: &mut [Cell], name: &str, val: Cell) {
    if let Some(i) = cols.iter().position(|c| c == name) {
        if i < row.len() {
            row[i] = val;
        }
    }
}

fn column_metas_from(described: &[(String, String)], derived: &[DerivedCol]) -> Vec<ColMeta> {
    let mut cols: Vec<ColMeta> = described
        .iter()
        .map(|(name, dtype)| ColMeta {
            name: name.clone(),
            dtype: dtype.clone(),
            derived: false,
        })
        .collect();
    for d in derived {
        let dtype = match &d.kind {
            derive::DerivedKind::CurrencySymbol { .. } => "VARCHAR",
            derive::DerivedKind::CurrencyValue { .. }
            | derive::DerivedKind::NumericFromString { .. } => "DOUBLE",
        };
        cols.push(ColMeta {
            name: d.name.clone(),
            dtype: dtype.to_string(),
            derived: true,
        });
    }
    cols
}

/// One SELECT: row count, distinct counts, coverage, and numeric stats.
fn profile_aggregate_sql(source: &str, cols: &[ColMeta]) -> String {
    let mut parts = vec!["count(*)::BIGINT AS n".to_string()];
    for (i, c) in cols.iter().enumerate() {
        let qn = quote_ident(&c.name);
        let filled = filled_predicate(&qn, &c.dtype);
        parts.push(format!("count(DISTINCT {qn})::BIGINT AS u_{i}"));
        parts.push(format!(
            "round(count(*) FILTER (WHERE {filled})::DOUBLE / nullif(count(*), 0), 4) AS cov_{i}"
        ));
        if is_profile_numeric(c) {
            parts.push(format!(
                "round(avg(try_cast({qn} AS DOUBLE)), 6) AS avg_{i}"
            ));
            parts.push(format!("min(try_cast({qn} AS DOUBLE)) AS min_{i}"));
            parts.push(format!(
                "round(quantile_cont(try_cast({qn} AS DOUBLE), 0.25), 6) AS q25_{i}"
            ));
            parts.push(format!(
                "round(quantile_cont(try_cast({qn} AS DOUBLE), 0.50), 6) AS q50_{i}"
            ));
            parts.push(format!(
                "round(quantile_cont(try_cast({qn} AS DOUBLE), 0.75), 6) AS q75_{i}"
            ));
            parts.push(format!("max(try_cast({qn} AS DOUBLE)) AS max_{i}"));
        }
    }
    format!("SELECT {} FROM {source}", parts.join(", "))
}

fn is_profile_numeric(c: &ColMeta) -> bool {
    let is_currency_symbol = c.name == "pv_deriv_currency"
        || (c.name.ends_with("_currency") && !c.name.ends_with("_currency_value"));
    if is_currency_symbol {
        false
    } else {
        is_numeric_type(&c.dtype)
            || c.name.contains("currency_value")
            || (c.derived && c.name.starts_with("pv_deriv_"))
    }
}

fn shape_profile(cols: &[ColMeta], agg: &QueryResult) -> QueryResult {
    let row = agg.rows.first();
    let n_cell = row
        .and_then(|r| agg.cell(r, "n"))
        .filter(|c| !c.is_null())
        .cloned()
        .unwrap_or_else(|| Cell::Number("0".into()));
    // Copy the aggregate cell so a SQL NULL stays null. A stat we never
    // selected (varchar columns) stays an empty string.
    let copied = |name: &str| {
        row.and_then(|r| agg.cell(r, name))
            .cloned()
            .unwrap_or(Cell::Null)
    };
    let columns: Vec<String> = [
        "metric_type",
        "column_name",
        "data_type",
        "row_count",
        "unique_count",
        "coverage_rate",
        "avg",
        "min",
        "q25",
        "q50",
        "q75",
        "max",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    let types: Vec<String> = columns
        .iter()
        .map(|name| {
            if matches!(
                name.as_str(),
                "row_count"
                    | "unique_count"
                    | "coverage_rate"
                    | "avg"
                    | "min"
                    | "q25"
                    | "q50"
                    | "q75"
                    | "max"
            ) {
                "DOUBLE"
            } else {
                "VARCHAR"
            }
        })
        .map(str::to_string)
        .collect();
    let mut rows = Vec::with_capacity(cols.len());
    for (i, c) in cols.iter().enumerate() {
        let metric = if c.derived {
            "derived_profile"
        } else {
            "column_profile"
        };
        let dtype_label = if c.derived {
            format!("{} (derived)", c.dtype)
        } else {
            c.dtype.clone()
        };
        let numeric = is_profile_numeric(c);
        let stat = |suffix: &str| {
            if numeric {
                copied(&format!("{suffix}_{i}"))
            } else {
                Cell::Text(String::new())
            }
        };
        rows.push(vec![
            Cell::Text(metric.to_string()),
            Cell::Text(c.name.clone()),
            Cell::Text(dtype_label),
            n_cell.clone(),
            copied(&format!("u_{i}")),
            copied(&format!("cov_{i}")),
            stat("avg"),
            stat("min"),
            stat("q25"),
            stat("q50"),
            stat("q75"),
            stat("max"),
        ]);
    }
    QueryResult {
        columns,
        types,
        row_count_hint: Some(rows.len() as u64),
        rows,
        elapsed_ms: agg.elapsed_ms,
        sql: agg.sql.clone(),
    }
}

fn unique_counts(cols: &[ColMeta], agg: &QueryResult) -> Vec<(String, u64)> {
    let Some(row) = agg.rows.first() else {
        return Vec::new();
    };
    cols.iter()
        .enumerate()
        .filter(|(_, c)| !c.derived)
        .map(|(i, c)| {
            let u = agg
                .get(row, &format!("u_{i}"))
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            (c.name.clone(), u)
        })
        .collect()
}

/// How a column is profiled, decided by its outer SQL type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProfileType {
    Numeric,
    Text,
    List,
    Other,
}

/// Classify a DuckDB type without looking inside nested fields or enum values.
/// DuckDB describes lists and arrays with a trailing pair of brackets, as in
/// `INTEGER[]` or `INTEGER[2]`, so the suffix takes precedence over the element type.
fn profile_type(dtype: &str) -> ProfileType {
    let dtype = dtype.trim();
    if let Some(before) = dtype.strip_suffix(']') {
        if let Some((_, size)) = before.rsplit_once('[') {
            if size.bytes().all(|b| b.is_ascii_digit()) {
                return ProfileType::List;
            }
        }
    }
    let base = dtype.split_once('(').map_or(dtype, |(base, _)| base).trim();
    const NUMERIC: &[&str] = &[
        "tinyint",
        "smallint",
        "integer",
        "int",
        "bigint",
        "hugeint",
        "utinyint",
        "usmallint",
        "uinteger",
        "ubigint",
        "uhugeint",
        "float",
        "real",
        "double",
        "double precision",
        "decimal",
        "numeric",
    ];
    const TEXT: &[&str] = &[
        "varchar", "string", "text", "char", "bpchar", "json", "uuid",
    ];
    let matches = |names: &[&str]| names.iter().any(|name| base.eq_ignore_ascii_case(name));
    if matches(NUMERIC) {
        ProfileType::Numeric
    } else if matches(TEXT) {
        ProfileType::Text
    } else if matches(&["list", "array"]) {
        ProfileType::List
    } else {
        ProfileType::Other
    }
}

fn filled_predicate(qn: &str, dtype: &str) -> String {
    match profile_type(dtype) {
        ProfileType::List => format!("{qn} IS NOT NULL AND len({qn}) > 0"),
        ProfileType::Text => {
            format!("{qn} IS NOT NULL AND trim(cast({qn} AS VARCHAR)) <> ''")
        }
        ProfileType::Numeric | ProfileType::Other => format!("{qn} IS NOT NULL"),
    }
}

fn is_numeric_type(dtype: &str) -> bool {
    profile_type(dtype) == ProfileType::Numeric
}

fn detect_grain(cols: &[ColMeta], unique_map: &[(String, u64)], n: u64) -> Vec<String> {
    if n == 0 {
        return vec![];
    }

    let mut candidates: Vec<(f64, String)> = Vec::new();
    for c in cols {
        let u = unique_map
            .iter()
            .find(|(name, _)| name == &c.name)
            .map(|(_, u)| *u)
            .unwrap_or(0);
        if u == 0 {
            continue;
        }
        let uniq_ratio = u as f64 / n as f64;
        if uniq_ratio < 0.999 {
            continue;
        }
        let mut score = uniq_ratio * 10.0;
        let lname = c.name.to_ascii_lowercase();
        if lname == "id" || lname.ends_with("_id") {
            score += 5.0;
        }
        if lname.contains("uuid") || lname.contains("guid") {
            score += 4.0;
        }
        if lname.contains("key") || lname.contains("pk") {
            score += 3.0;
        }
        score += 1.0 / (1.0 + lname.len() as f64 / 20.0);
        candidates.push((score, c.name.clone()));
    }
    candidates.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));

    if let Some((_, name)) = candidates.first() {
        return vec![name.clone()];
    }

    let mut ranked: Vec<(String, u64)> = unique_map.to_vec();
    ranked.sort_by_key(|a| std::cmp::Reverse(a.1));
    let top: Vec<String> = ranked.into_iter().take(6).map(|(n, _)| n).collect();

    let mut pair: Vec<String> = Vec::new();
    for name in &top {
        let lname = name.to_ascii_lowercase();
        if lname.contains("id")
            || lname.contains("key")
            || lname.contains("code")
            || lname.contains("date")
            || lname.contains("uuid")
        {
            pair.push(name.clone());
        }
        if pair.len() == 2 {
            break;
        }
    }
    if pair.len() < 2 && top.len() >= 2 {
        pair = top.into_iter().take(2).collect();
    }
    pair
}

fn query_grain(source: &str, grain: &[String]) -> Result<Option<GrainStats>> {
    let ge: Vec<String> = grain.iter().map(|c| quote_ident(c)).collect();
    let ge = ge.join(", ");
    let sql = format!(
        "SELECT \
            (SELECT count(*) FROM (SELECT 1 FROM {source} GROUP BY {ge}))::BIGINT AS grain_groups, \
            (SELECT max(c) FROM (SELECT count(*)::BIGINT AS c FROM {source} GROUP BY {ge}))::BIGINT AS max_per_group"
    );
    let r = duck::query_json(&sql)?;
    let Some(row) = r.rows.first() else {
        return Ok(None);
    };
    Ok(Some(GrainStats {
        groups: r.get_u64(row, "grain_groups").unwrap_or(0),
        max_per: r.get_u64(row, "max_per_group").unwrap_or(0),
    }))
}

fn grain_note(grain: &[String], stats: Option<&GrainStats>, n: u64) -> String {
    if grain.is_empty() {
        return "no unique grain found (approx or multi-col needed)".into();
    }
    let Some(stats) = stats else {
        return "grain validated".into();
    };
    if stats.groups == n && stats.max_per <= 1 {
        "unique grain (1 row per key)".into()
    } else {
        format!(
            "approx grain · {} groups · max {} rows/group",
            stats.groups, stats.max_per
        )
    }
}

/// DuckDB relation expression for a path (handles jsonl, directories, and single files).
///
/// A directory is a parquet glob, a csv/tsv glob, or an error when those files
/// are missing or mixed together.
pub fn relation_sql(path: &Path) -> Result<String> {
    relation_for(path, None)
}

/// Like [`relation_sql`], with an Excel sheet name when the file is a workbook.
pub fn relation_for(path: &Path, sheet: Option<&str>) -> Result<String> {
    if path.is_dir() {
        folder_relation(path)
    } else {
        file_relation(path, sheet)
    }
}

fn file_relation(path: &Path, sheet: Option<&str>) -> Result<String> {
    let p = read_path_sql(path);
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "jsonl" | "ndjson" => Ok(format!(
            "read_json_auto({p}, format := 'newline_delimited')"
        )),
        "json" => Ok(format!("read_json_auto({p})")),
        "csv" | "tsv" => Ok(format!("read_csv_auto({p}, header := true)")),
        "xlsx" => book::table_relation(path, sheet),
        "arrow" | "arrows" | "feather" => Ok(arrow_scan(&p)),
        _ => Ok(p),
    }
}

fn arrow_scan(path_literal: &str) -> String {
    format!("read_arrow({path_literal}, hive_partitioning := false, union_by_name := true)")
}

fn note_arrow_ext(path: &Path, exts: &mut Vec<&'static str>) {
    let Some(ext) = path.extension().and_then(|ext| ext.to_str()) else {
        return;
    };
    let label = match ext.to_ascii_lowercase().as_str() {
        "arrow" => "arrow",
        "arrows" => "arrows",
        "feather" => "feather",
        _ => return,
    };
    if !exts.contains(&label) {
        exts.push(label);
    }
}

fn collect_arrow_exts(dir: &Path) -> Vec<&'static str> {
    let mut exts = Vec::new();
    let mut budget = 2000u32;
    walk_arrow_exts(dir, &mut exts, &mut budget);
    exts
}

fn walk_arrow_exts(dir: &Path, exts: &mut Vec<&'static str>, budget: &mut u32) {
    if *budget == 0 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for ent in rd.flatten() {
        if *budget == 0 {
            return;
        }
        if ent.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let path = ent.path();
        if path.is_dir() {
            *budget = budget.saturating_sub(1);
            walk_arrow_exts(&path, exts, budget);
        } else if folder_kind(&path) == Some(FolderKind::Arrow) {
            note_arrow_ext(&path, exts);
        }
    }
}

fn arrow_relation(dir: &Path, recursive: bool, exts: &[&str]) -> String {
    let scans: Vec<String> = exts
        .iter()
        .map(|ext| {
            let pattern = if recursive {
                format!("**/*.{ext}")
            } else {
                format!("*.{ext}")
            };
            let literal = format!("'{}'", sql_glob(dir, &pattern));
            arrow_scan(&literal)
        })
        .collect();
    if scans.is_empty() {
        let pattern = if recursive { "**/*.arrow" } else { "*.arrow" };
        return arrow_scan(&format!("'{}'", sql_glob(dir, pattern)));
    }
    if scans.len() == 1 {
        return scans.into_iter().next().unwrap_or_default();
    }
    let union = scans
        .iter()
        .map(|scan| format!("SELECT * FROM {scan}"))
        .collect::<Vec<_>>()
        .join(" UNION ALL BY NAME ");
    format!("({union})")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FolderKind {
    Parquet,
    Csv,
    Tsv,
    Arrow,
}

fn folder_kind(path: &Path) -> Option<FolderKind> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "parquet" => Some(FolderKind::Parquet),
        "csv" => Some(FolderKind::Csv),
        "tsv" => Some(FolderKind::Tsv),
        "arrow" | "arrows" | "feather" => Some(FolderKind::Arrow),
        _ => None,
    }
}

fn folder_relation(dir: &Path) -> Result<String> {
    let mut parquet = false;
    let mut csv = false;
    let mut tsv = false;
    let mut xlsx = false;
    let mut arrow_exts: Vec<&'static str> = Vec::new();
    let mut subdirs = false;
    if let Ok(rd) = std::fs::read_dir(dir) {
        for ent in rd.flatten() {
            let name = ent.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') {
                continue;
            }
            let path = ent.path();
            if path.is_dir() {
                subdirs = true;
                continue;
            }
            match folder_kind(&path) {
                Some(FolderKind::Parquet) => parquet = true,
                Some(FolderKind::Csv) => csv = true,
                Some(FolderKind::Tsv) => tsv = true,
                Some(FolderKind::Arrow) => note_arrow_ext(&path, &mut arrow_exts),
                None if book::is_workbook(&path) => xlsx = true,
                None => {}
            }
        }
    }
    let arrow = !arrow_exts.is_empty();
    if parquet && (csv || tsv) {
        bail!("folder mixes parquet and csv files");
    }
    if parquet && arrow {
        bail!("folder mixes parquet and arrow files");
    }
    if csv && tsv {
        bail!("folder mixes .csv and .tsv files");
    }
    if (csv || tsv) && arrow {
        bail!("folder mixes csv and arrow files");
    }
    if parquet {
        return Ok(parquet_glob(dir, false));
    }
    if csv {
        return Ok(delimited_glob(dir, "csv", false));
    }
    if tsv {
        return Ok(delimited_glob(dir, "tsv", false));
    }
    if arrow {
        return Ok(arrow_relation(dir, false, &arrow_exts));
    }
    if xlsx {
        bail!("open an .xlsx file; a folder of workbooks is not one table");
    }
    if subdirs {
        let mut budget = 2000u32;
        if let Some(kind) = first_nested_kind(dir, 8, &mut budget) {
            return Ok(match kind {
                FolderKind::Parquet => parquet_glob(dir, true),
                FolderKind::Csv => delimited_glob(dir, "csv", true),
                FolderKind::Tsv => delimited_glob(dir, "tsv", true),
                FolderKind::Arrow => arrow_relation(dir, true, &collect_arrow_exts(dir)),
            });
        }
    }
    bail!("no parquet or csv files in this folder")
}

fn first_nested_kind(dir: &Path, depth: u32, budget: &mut u32) -> Option<FolderKind> {
    if depth == 0 || *budget == 0 {
        return None;
    }
    let rd = std::fs::read_dir(dir).ok()?;
    let mut subdirs = Vec::new();
    for ent in rd.flatten() {
        let name = ent.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') {
            continue;
        }
        let path = ent.path();
        if path.is_dir() {
            subdirs.push(path);
        } else if let Some(kind) = folder_kind(&path) {
            return Some(kind);
        }
    }
    for sub in subdirs {
        if *budget == 0 {
            return None;
        }
        *budget -= 1;
        if let Some(kind) = first_nested_kind(&sub, depth - 1, budget) {
            return Some(kind);
        }
    }
    None
}

fn parquet_glob(dir: &Path, recursive: bool) -> String {
    let pattern = if recursive {
        "**/*.parquet"
    } else {
        "*.parquet"
    };
    // Explicit on both sides. DuckDB's default flips between versions, and
    // `true` errors when a hive folder also contains a loose file.
    let hive = if hive_consistent(dir, recursive) {
        "true"
    } else {
        "false"
    };
    format!(
        "read_parquet('{}', hive_partitioning := {hive}, union_by_name := true)",
        sql_glob(dir, pattern)
    )
}

/// Drop hive partitioning so a mixed or oddly typed folder still opens.
pub fn without_hive(sql: &str) -> Option<String> {
    const ON: &str = "hive_partitioning := true";
    if !sql.contains(ON) {
        return None;
    }
    Some(sql.replace(ON, "hive_partitioning := false"))
}

/// Point the `data` view at `relation`. If a hive scan fails, register the
/// plain scan once and keep that.
pub fn register_relation(relation: &str) -> Result<String> {
    match duck::register_data(relation) {
        Ok(()) => Ok(relation.to_string()),
        Err(first) => {
            let Some(plain) = without_hive(relation) else {
                return Err(first);
            };
            duck::register_data(&plain)?;
            Ok(plain)
        }
    }
}

/// Hive reads stay on only when every parquet file shares one key sequence.
///
/// `symbol=AAPL/timeframe=5m` beside `region=US` is a plain folder: DuckDB
/// rejects that mix when `hive_partitioning` is true.
fn hive_consistent(dir: &Path, recursive: bool) -> bool {
    let prefix = hive_key_names(dir);
    if !recursive {
        return !prefix.is_empty();
    }
    let mut first: Option<Vec<String>> = None;
    let mut saw = false;
    let mut mismatch = false;
    let mut budget = 50_000u32;
    walk_hive_keys(
        dir,
        &prefix,
        &mut first,
        &mut saw,
        &mut mismatch,
        &mut budget,
    );
    if mismatch || !saw {
        return false;
    }
    first.is_some_and(|keys| !keys.is_empty())
}

fn hive_key_names(path: &Path) -> Vec<String> {
    let mut keys = Vec::new();
    for component in path.components() {
        let std::path::Component::Normal(name) = component else {
            continue;
        };
        if let Some(key) = hive_key(&name.to_string_lossy()) {
            keys.push(key);
        }
    }
    keys
}

fn hive_key(name: &str) -> Option<String> {
    if !is_hive_segment(name) {
        return None;
    }
    name.split_once('=').map(|(key, _)| key.to_string())
}

fn is_hive_segment(name: &str) -> bool {
    let Some((key, value)) = name.split_once('=') else {
        return false;
    };
    !value.is_empty() && is_hive_key(key)
}

fn is_hive_key(key: &str) -> bool {
    let mut chars = key.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn walk_hive_keys(
    dir: &Path,
    prefix: &[String],
    first: &mut Option<Vec<String>>,
    saw: &mut bool,
    mismatch: &mut bool,
    budget: &mut u32,
) {
    if *mismatch || *budget == 0 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for ent in rd.flatten() {
        if *mismatch || *budget == 0 {
            return;
        }
        let name = ent.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') {
            continue;
        }
        let path = ent.path();
        if path.is_dir() {
            *budget = budget.saturating_sub(1);
            let mut next = prefix.to_vec();
            if let Some(key) = hive_key(&name) {
                next.push(key);
            }
            walk_hive_keys(&path, &next, first, saw, mismatch, budget);
        } else if folder_kind(&path) == Some(FolderKind::Parquet) {
            *saw = true;
            match first {
                None => *first = Some(prefix.to_vec()),
                Some(seen) if seen.as_slice() != prefix => *mismatch = true,
                _ => {}
            }
        }
    }
}

fn delimited_glob(dir: &Path, ext: &str, recursive: bool) -> String {
    let pattern = if recursive {
        format!("**/*.{ext}")
    } else {
        format!("*.{ext}")
    };
    format!(
        "read_csv_auto('{}', header := true, union_by_name := true)",
        sql_glob(dir, &pattern)
    )
}

fn sql_glob(dir: &Path, pattern: &str) -> String {
    // The folder path is literal text; only `pattern` is a glob.
    let mut text = duck::literal_glob(dir);
    if !text.ends_with('/') {
        text.push('/');
    }
    text.push_str(pattern);
    text.replace('\'', "''")
}

fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn meta(name: &str) -> ColMeta {
        ColMeta {
            name: name.into(),
            dtype: "VARCHAR".into(),
            derived: false,
        }
    }

    #[test]
    fn grain_bonus_is_id_or_the_id_suffix() {
        let cols = vec![meta("valid"), meta("grid"), meta("user_id")];
        let unique = vec![
            ("valid".into(), 8u64),
            ("grid".into(), 8),
            ("user_id".into(), 8),
        ];
        assert_eq!(
            detect_grain(&cols, &unique, 8),
            vec!["user_id".to_string()],
            "valid and grid are not keys just because they end in id"
        );

        let cols = vec![meta("paid"), meta("id")];
        let unique = vec![("paid".into(), 4u64), ("id".into(), 4)];
        assert_eq!(detect_grain(&cols, &unique, 4), vec!["id".to_string()]);

        let cols = vec![meta("valid"), meta("name")];
        let unique = vec![("valid".into(), 4u64), ("name".into(), 1)];
        assert_eq!(
            detect_grain(&cols, &unique, 4),
            vec!["valid".to_string()],
            "a unique column is still a grain when nothing else qualifies"
        );
    }

    #[test]
    fn describe_seed_parquet() {
        let p = PathBuf::from(
            "/home/kinna/labs/scala-score-scraper/seed_scala_us_sites_deduped.parquet",
        );
        if !p.exists() {
            return;
        }
        let (r, summary) = describe_table(&p, true, None).expect("describe");
        assert!(!r.rows.is_empty(), "expected profile rows");
        assert!(summary.contains("grain"), "{summary}");
        let has_id = r
            .rows
            .iter()
            .any(|row| row.iter().any(|c| c.as_str() == Some("company_id")));
        assert!(has_id, "expected company_id in profile");
        // revenue/assets should spawn currency-related derived profiles
        let has_cur = r.rows.iter().any(|row| {
            row.iter().any(|c| {
                c.as_str()
                    .is_some_and(|s| s.contains("pv_deriv_") && s.contains("currency"))
            })
        });
        assert!(
            has_cur || summary.contains("derived"),
            "expected currency derives in profile, summary={summary} rows={:?}",
            r.rows.iter().take(3).collect::<Vec<_>>()
        );
    }

    #[test]
    fn describe_datalake_directory() {
        let p = PathBuf::from(
            "/mnt/datalake/kinnalake/nonprod/lake_us/lake/lz/kinnaruns/domain=timberland.com/report_date=2026-07-29/run_id=182459Z-3872/raw_snoop",
        );
        if !p.exists() {
            return;
        }
        let (r, summary) = describe_table(&p, true, None).expect("describe dir");
        assert!(!r.rows.is_empty(), "expected profile rows");
        assert!(summary.contains("describe"), "{summary}");
    }

    #[test]
    fn profile_uses_the_outer_type_of_nested_columns() {
        duck::require_duckdb();
        let root = temp_workspace();
        let path = root.0.join("nested.parquet");
        write_parquet(
            &path,
            r#"SELECT * FROM (VALUES
                (1, {'playlist': 'a', 'count': 2}, [1, 2], MAP {'list': 1}, INTERVAL 1 DAY, 'x'),
                (2, {'playlist': 'b', 'count': 4}, [], MAP {'list': 2}, INTERVAL 2 DAY, ''),
                (3, NULL, NULL, NULL, NULL, NULL)
            ) AS t(id, details, numbers, lookup, duration, note)"#,
        );
        let (profile, _) = describe_table(&path, false, None).expect("profile nested columns");
        let row = |name: &str| {
            profile
                .rows
                .iter()
                .find(|row| {
                    profile.get(row, "column_name") == Some(name)
                        && profile.get(row, "metric_type") == Some("column_profile")
                })
                .unwrap_or_else(|| panic!("missing {name}: {profile:?}"))
        };
        let id = row("id");
        for (stat, expected) in [("avg", 2.0), ("min", 1.0), ("max", 3.0)] {
            let actual: f64 = profile.get(id, stat).unwrap().parse().unwrap();
            assert_eq!(actual, expected, "id.{stat}");
        }
        for name in ["details", "numbers", "lookup", "duration", "note"] {
            for stat in ["avg", "min", "q25", "q50", "q75", "max"] {
                assert_eq!(
                    profile.cell(row(name), stat),
                    Some(&Cell::Text(String::new())),
                    "{name}.{stat} is not a numeric statistic"
                );
            }
        }
        let coverage = |name: &str| -> f64 {
            profile
                .get(row(name), "coverage_rate")
                .unwrap()
                .parse()
                .unwrap()
        };
        assert!((coverage("details") - 0.6667).abs() < 0.0001);
        assert!((coverage("lookup") - 0.6667).abs() < 0.0001);
        assert!((coverage("numbers") - 0.3333).abs() < 0.0001);
        assert!((coverage("note") - 0.3333).abs() < 0.0001);
    }

    #[test]
    fn profile_recognizes_lists_and_arrays_only_at_the_outer_level() {
        for ty in [
            "INTEGER[]",
            "VARCHAR[][]",
            "INTEGER[2][3]",
            "STRUCT(\"a[]\" INTEGER)[]",
            "MAP(VARCHAR, INTEGER)[]",
            "ENUM('a', 'b[]')[]",
        ] {
            assert_eq!(
                filled_predicate("x", ty),
                "x IS NOT NULL AND len(x) > 0",
                "{ty}"
            );
            assert!(!is_numeric_type(ty), "{ty}");
        }
        for ty in [
            "STRUCT(playlist VARCHAR)",
            "STRUCT(\"array[]\" INTEGER)",
            "MAP(VARCHAR, STRUCT(list INTEGER))",
            "UNION(list INTEGER)",
            "ENUM('a', 'list', 'x[]')",
            "ENUM('it''s', 'array[]')",
            "INTERVAL",
        ] {
            assert_eq!(filled_predicate("x", ty), "x IS NOT NULL", "{ty}");
            assert!(!is_numeric_type(ty), "{ty}");
        }
        for ty in [
            "TINYINT",
            "SMALLINT",
            "INTEGER",
            "BIGINT",
            "HUGEINT",
            "UTINYINT",
            "USMALLINT",
            "UINTEGER",
            "UBIGINT",
            "UHUGEINT",
            "FLOAT",
            "REAL",
            "DOUBLE",
            "DECIMAL(10,2)",
        ] {
            assert!(is_numeric_type(ty), "{ty}");
        }
        for ty in ["VARCHAR", "JSON", "UUID"] {
            assert_eq!(
                filled_predicate("x", ty),
                "x IS NOT NULL AND trim(cast(x AS VARCHAR)) <> ''",
                "{ty}"
            );
        }
    }

    #[test]
    fn profile_aggregate_is_a_single_select() {
        let cols = [
            ColMeta {
                name: "id".into(),
                dtype: "BIGINT".into(),
                derived: false,
            },
            ColMeta {
                name: "revenue".into(),
                dtype: "VARCHAR".into(),
                derived: false,
            },
        ];
        let sql = profile_aggregate_sql("read_csv_auto('t.csv')", &cols);
        assert_eq!(sql.matches("SELECT").count(), 1, "{sql}");
        assert!(!sql.contains("UNION"));
        assert!(sql.contains("AS u_0"));
        assert!(sql.contains("AS u_1"));
        assert!(sql.contains("AS avg_0"));
        assert!(!sql.contains("AS avg_1"), "varchar revenue is not numeric");
    }

    #[test]
    fn describe_csv_profiles_grain_and_currency_in_one_pass() {
        let path = std::env::temp_dir().join(format!(
            "parqview-describe-{}-{}.csv",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::write(
            &path,
            "id,revenue\n\
             1,\"$10\"\n\
             2,\"€20\"\n\
             3,\"$30\"\n\
             4,\"€40\"\n\
             5,\"$50\"\n",
        )
        .unwrap();
        if !duck::require_duckdb() {
            let _ = std::fs::remove_file(&path);
            return;
        }
        let (plain, plain_summary) = describe_table(&path, false, None).expect("describe");
        assert!(plain_summary.contains("(+0 derived)"), "{plain_summary}");
        let plain_names: Vec<&str> = plain
            .rows
            .iter()
            .filter_map(|row| plain.get(row, "column_name"))
            .collect();
        assert!(
            plain_names.iter().all(|n| !n.contains("currency")),
            "{plain_names:?}"
        );
        let (profile, summary) = describe_table(&path, true, None).expect("describe");
        let _ = std::fs::remove_file(&path);
        assert!(summary.contains("5 rows"), "{summary}");
        assert!(summary.contains("unique grain"), "{summary}");
        assert!(summary.contains("id"), "expected id grain, {summary}");
        let names: Vec<&str> = profile
            .rows
            .iter()
            .filter_map(|row| profile.get(row, "column_name"))
            .collect();
        assert!(names.contains(&"id"), "{names:?}");
        assert!(names.contains(&"revenue"), "{names:?}");
        assert!(
            names.iter().any(|n| n.contains("currency")),
            "expected a currency derive, {names:?}"
        );
        let id_row = profile
            .rows
            .iter()
            .find(|row| profile.get(row, "column_name") == Some("id"))
            .expect("id row");
        assert_eq!(profile.get(id_row, "unique_count"), Some("5"));
        assert!(
            profile.sql.matches("SELECT").count() >= 1 && !profile.sql.contains("UNION"),
            "profile sql should be one aggregate:\n{}",
            profile.sql
        );
    }

    #[test]
    fn profile_keeps_sql_null_distinct_from_an_unselected_stat() {
        let cols = [
            ColMeta {
                name: "id".into(),
                dtype: "BIGINT".into(),
                derived: false,
            },
            ColMeta {
                name: "note".into(),
                dtype: "VARCHAR".into(),
                derived: false,
            },
        ];
        let agg = QueryResult {
            columns: vec![
                "n".into(),
                "u_0".into(),
                "cov_0".into(),
                "avg_0".into(),
                "min_0".into(),
                "q25_0".into(),
                "q50_0".into(),
                "q75_0".into(),
                "max_0".into(),
                "u_1".into(),
                "cov_1".into(),
            ],
            rows: vec![vec![
                Cell::Number("3".into()),
                Cell::Number("3".into()),
                Cell::Number("1".into()),
                Cell::Null,
                Cell::Number("1".into()),
                Cell::Null,
                Cell::Null,
                Cell::Null,
                Cell::Number("9".into()),
                Cell::Number("2".into()),
                Cell::Number("1".into()),
            ]],
            ..Default::default()
        };
        let profile = shape_profile(&cols, &agg);
        let id = profile
            .rows
            .iter()
            .find(|row| profile.get(row, "column_name") == Some("id"))
            .expect("id");
        assert_eq!(profile.cell(id, "avg"), Some(&Cell::Null));
        assert_eq!(profile.get(id, "min"), Some("1"));
        assert_eq!(
            profile.types[profile.columns.iter().position(|c| c == "avg").unwrap()],
            "DOUBLE"
        );
        let note = profile
            .rows
            .iter()
            .find(|row| profile.get(row, "column_name") == Some("note"))
            .expect("note");
        assert_eq!(profile.cell(note, "avg"), Some(&Cell::Text(String::new())));
    }

    struct TempDir(PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn temp_workspace() -> TempDir {
        let path = std::env::temp_dir().join(format!(
            "parqview-folder-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&path).unwrap();
        TempDir(path)
    }

    #[test]
    fn folder_relation_picks_parquet_csv_or_refuses() {
        let parquet_dir = temp_workspace();
        std::fs::write(parquet_dir.0.join("a.parquet"), b"").unwrap();
        std::fs::write(parquet_dir.0.join("b.parquet"), b"").unwrap();
        let parquet_sql = relation_sql(&parquet_dir.0).expect("parquet folder");
        assert!(parquet_sql.contains("read_parquet"), "{parquet_sql}");
        assert!(parquet_sql.contains("*.parquet"), "{parquet_sql}");
        assert!(!parquet_sql.contains("**"), "{parquet_sql}");
        assert!(
            parquet_sql.contains("hive_partitioning := false"),
            "{parquet_sql}"
        );

        let csv_dir = temp_workspace();
        std::fs::write(csv_dir.0.join("a.csv"), "id\n1\n").unwrap();
        std::fs::write(csv_dir.0.join("b.csv"), "id\n2\n").unwrap();
        let csv_sql = relation_sql(&csv_dir.0).expect("csv folder");
        assert!(csv_sql.contains("read_csv_auto"), "{csv_sql}");
        assert!(csv_sql.contains("*.csv"), "{csv_sql}");
        assert!(!csv_sql.contains("read_parquet"), "{csv_sql}");

        let nested = temp_workspace();
        std::fs::create_dir(nested.0.join("part")).unwrap();
        std::fs::write(nested.0.join("part").join("rows.csv"), "id\n1\n").unwrap();
        let nested_sql = relation_sql(&nested.0).expect("nested csv");
        assert!(nested_sql.contains("**/*.csv"), "{nested_sql}");
        assert!(nested_sql.contains("read_csv_auto"), "{nested_sql}");

        let hive = temp_workspace();
        std::fs::create_dir(hive.0.join("part")).unwrap();
        std::fs::write(hive.0.join("part").join("rows.parquet"), b"").unwrap();
        let hive_sql = relation_sql(&hive.0).expect("nested parquet");
        assert!(hive_sql.contains("**/*.parquet"), "{hive_sql}");
        assert!(
            !hive_sql.contains("hive_partitioning := true"),
            "{hive_sql}"
        );
        assert!(
            hive_sql.contains("hive_partitioning := false"),
            "{hive_sql}"
        );

        let mixed = temp_workspace();
        std::fs::write(mixed.0.join("a.parquet"), b"").unwrap();
        std::fs::write(mixed.0.join("b.csv"), "id\n").unwrap();
        let mixed_err = relation_sql(&mixed.0).expect_err("mixed").to_string();
        assert!(mixed_err.contains("mixes parquet and csv"), "{mixed_err}");

        let empty = temp_workspace();
        std::fs::write(empty.0.join("notes.json"), "{}\n").unwrap();
        let empty_err = relation_sql(&empty.0).expect_err("json only").to_string();
        assert!(empty_err.contains("no parquet or csv files"), "{empty_err}");
    }

    #[test]
    fn hive_folders_opt_in_and_plain_folders_stay_off() {
        let flat = temp_workspace();
        std::fs::write(flat.0.join("symbol=AAPL.parquet"), b"").unwrap();
        let flat_sql = relation_sql(&flat.0).expect("equals in a filename");
        assert!(
            flat_sql.contains("hive_partitioning := false"),
            "{flat_sql}"
        );

        let leaf = temp_workspace();
        let leaf_dir = leaf.0.join("symbol=AAPL").join("timeframe=5m");
        std::fs::create_dir_all(&leaf_dir).unwrap();
        std::fs::write(leaf_dir.join("obt.parquet"), b"").unwrap();
        let leaf_sql = relation_sql(&leaf_dir).expect("leaf hive folder");
        assert!(leaf_sql.contains("hive_partitioning := true"), "{leaf_sql}");
        assert!(leaf_sql.contains("*.parquet"), "{leaf_sql}");
        assert!(!leaf_sql.contains("**"), "{leaf_sql}");

        let hive = temp_workspace();
        for (symbol, timeframe) in [("AAPL", "5m"), ("AAOI", "15m")] {
            let part = hive
                .0
                .join(format!("symbol={symbol}"))
                .join(format!("timeframe={timeframe}"));
            std::fs::create_dir_all(&part).unwrap();
            std::fs::write(part.join("obt.parquet"), b"").unwrap();
        }
        let hive_sql = relation_sql(&hive.0).expect("hive folder");
        assert!(hive_sql.contains("hive_partitioning := true"), "{hive_sql}");
        assert!(hive_sql.contains("union_by_name := true"), "{hive_sql}");

        let parent = hive.0.join("symbol=AAPL");
        let parent_sql = relation_sql(&parent).expect("opened inside a hive tree");
        assert!(
            parent_sql.contains("hive_partitioning := true"),
            "{parent_sql}"
        );

        let mixed = temp_workspace();
        let loose = mixed.0.join("loose");
        std::fs::create_dir_all(&loose).unwrap();
        std::fs::write(loose.join("file.parquet"), b"").unwrap();
        let parted = mixed.0.join("symbol=AAPL").join("timeframe=5m");
        std::fs::create_dir_all(&parted).unwrap();
        std::fs::write(parted.join("obt.parquet"), b"").unwrap();
        let mixed_sql = relation_sql(&mixed.0).expect("mixed hive folder");
        assert!(
            mixed_sql.contains("hive_partitioning := false"),
            "{mixed_sql}"
        );

        let uneven = temp_workspace();
        std::fs::create_dir_all(uneven.0.join("symbol=AAPL")).unwrap();
        std::fs::write(uneven.0.join("symbol=AAPL").join("a.parquet"), b"").unwrap();
        std::fs::create_dir_all(uneven.0.join("region=US")).unwrap();
        std::fs::write(uneven.0.join("region=US").join("b.parquet"), b"").unwrap();
        let uneven_sql = relation_sql(&uneven.0).expect("different hive keys");
        assert!(
            uneven_sql.contains("hive_partitioning := false"),
            "{uneven_sql}"
        );

        let blank = temp_workspace();
        std::fs::create_dir_all(blank.0.join("symbol=")).unwrap();
        std::fs::write(blank.0.join("symbol=").join("a.parquet"), b"").unwrap();
        let blank_sql = relation_sql(&blank.0).expect("empty hive value");
        assert!(
            blank_sql.contains("hive_partitioning := false"),
            "{blank_sql}"
        );
    }

    #[test]
    fn without_hive_only_flips_an_enabled_flag() {
        let on = "read_parquet('x', hive_partitioning := true, union_by_name := true)";
        let off = without_hive(on).expect("flag");
        assert_eq!(
            off,
            "read_parquet('x', hive_partitioning := false, union_by_name := true)"
        );
        assert!(without_hive(&off).is_none());
        assert!(without_hive("read_csv_auto('x')").is_none());
    }

    #[test]
    fn csv_folder_glob_counts_every_file() {
        duck::require_duckdb();
        let dir = temp_workspace();
        std::fs::write(dir.0.join("a.csv"), "id\n1\n").unwrap();
        std::fs::write(dir.0.join("b.csv"), "id\n2\n").unwrap();
        let relation = relation_sql(&dir.0).expect("csv folder");
        let counted = duck::query_json(&format!("SELECT count(*)::BIGINT AS n FROM {relation}"))
            .expect("count csv folder");
        assert_eq!(counted.get(&counted.rows[0], "n"), Some("2"));
    }

    /// Fails the test when the DuckDB CLI cannot be started.
    fn duckdb_ready() -> bool {
        duck::require_duckdb()
    }

    fn write_parquet(path: &std::path::Path, select_sql: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let dest = duck::duckdb_path(path).replace('\'', "''");
        let sql = format!("COPY ({select_sql}) TO '{dest}' (FORMAT PARQUET)");
        let out = std::process::Command::new(duck::duckdb_bin())
            .arg("-c")
            .arg(sql)
            .output()
            .expect("spawn duckdb");
        assert!(
            out.status.success(),
            "write parquet: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn hive_and_plain_folders_both_query() {
        if !duckdb_ready() {
            return;
        }
        let hive = temp_workspace();
        write_parquet(
            &hive
                .0
                .join("symbol=AAPL")
                .join("timeframe=5m")
                .join("obt.parquet"),
            "SELECT 10 AS px",
        );
        write_parquet(
            &hive
                .0
                .join("symbol=AAOI")
                .join("timeframe=15m")
                .join("obt.parquet"),
            "SELECT 20 AS px",
        );
        let hive_sql = relation_sql(&hive.0).expect("hive");
        assert!(hive_sql.contains("hive_partitioning := true"), "{hive_sql}");
        let rows = duck::query_json(&format!("SELECT * FROM {hive_sql}")).expect("hive query");
        assert!(
            rows.columns.iter().any(|c| c == "symbol"),
            "{:?}",
            rows.columns
        );
        assert!(
            rows.columns.iter().any(|c| c == "timeframe"),
            "{:?}",
            rows.columns
        );
        assert_eq!(rows.rows.len(), 2);

        let leaf = hive.0.join("symbol=AAPL").join("timeframe=5m");
        let leaf_sql = relation_sql(&leaf).expect("leaf");
        let leaf_rows = duck::query_json(&format!("SELECT * FROM {leaf_sql}")).expect("leaf query");
        assert!(
            leaf_rows.columns.iter().any(|c| c == "symbol"),
            "parent key stays visible: {:?}",
            leaf_rows.columns
        );
        assert!(leaf_rows.columns.iter().any(|c| c == "timeframe"));

        let flat = temp_workspace();
        write_parquet(&flat.0.join("a.parquet"), "SELECT 1 AS px");
        write_parquet(&flat.0.join("b.parquet"), "SELECT 2 AS px");
        let flat_sql = relation_sql(&flat.0).expect("flat");
        let flat_rows = duck::query_json(&format!("SELECT * FROM {flat_sql}")).expect("flat query");
        assert_eq!(flat_rows.rows.len(), 2);
        assert!(
            !flat_rows.columns.iter().any(|c| c == "symbol"),
            "{:?}",
            flat_rows.columns
        );

        let mixed = temp_workspace();
        write_parquet(
            &mixed.0.join("loose").join("file.parquet"),
            "SELECT 3 AS px",
        );
        write_parquet(
            &mixed.0.join("symbol=AAPL").join("obt.parquet"),
            "SELECT 4 AS px",
        );
        let mixed_sql = relation_sql(&mixed.0).expect("mixed");
        assert!(
            mixed_sql.contains("hive_partitioning := false"),
            "{mixed_sql}"
        );
        let mixed_rows =
            duck::query_json(&format!("SELECT * FROM {mixed_sql}")).expect("mixed query");
        assert_eq!(mixed_rows.rows.len(), 2);
        assert!(!mixed_rows.columns.iter().any(|c| c == "symbol"));

        let forced = mixed_sql.replace("hive_partitioning := false", "hive_partitioning := true");
        assert!(
            duck::query_json(&format!("SELECT * FROM {forced}")).is_err(),
            "explicit hive on a mixed folder should fail"
        );
        let plain = without_hive(&forced).expect("fallback sql");
        let recovered =
            duck::query_json(&format!("SELECT count(*)::BIGINT AS n FROM {plain}")).expect("plain");
        assert_eq!(recovered.get(&recovered.rows[0], "n"), Some("2"));
    }

    #[test]
    fn arrow_reads_use_nanoarrow_and_xlsx_folders_stay_files() {
        let feather = relation_sql(Path::new("bars.feather")).expect("feather");
        assert!(feather.contains("read_arrow"), "{feather}");
        assert!(feather.contains("hive_partitioning := false"), "{feather}");

        let dir = temp_workspace();
        std::fs::write(dir.0.join("a.arrow"), b"").unwrap();
        std::fs::write(dir.0.join("b.feather"), b"").unwrap();
        let mixed = relation_sql(&dir.0).expect("arrow folder");
        assert!(mixed.contains("*.arrow"), "{mixed}");
        assert!(mixed.contains("*.feather"), "{mixed}");
        assert!(mixed.contains("UNION ALL BY NAME"), "{mixed}");
        assert!(mixed.contains("hive_partitioning := false"), "{mixed}");

        let books = temp_workspace();
        std::fs::write(books.0.join("book.xlsx"), b"").unwrap();
        let err = relation_sql(&books.0).expect_err("xlsx folder").to_string();
        assert!(err.contains("folder of workbooks"), "{err}");

        if !duckdb_ready() {
            return;
        }
        let arrows = temp_workspace();
        write_arrow(&arrows.0.join("a.arrow"), "SELECT 1 AS id, 'a' AS name");
        write_arrow(&arrows.0.join("b.arrow"), "SELECT 2 AS id, 'b' AS name");
        let scan = relation_sql(&arrows.0).expect("arrow folder");
        let rows = duck::query_json(&format!("SELECT * FROM {scan}")).expect("arrow query");
        assert_eq!(rows.rows.len(), 2, "{:?}", rows.columns);
        assert!(rows.columns.iter().any(|c| c == "id"), "{:?}", rows.columns);

        let one = arrows.0.join("a.feather");
        write_arrow(&one, "SELECT 7 AS id");
        let feather = relation_sql(&one).expect("feather file");
        let feather_rows = duck::query_json(&format!("SELECT * FROM {feather}")).expect("feather");
        assert_eq!(feather_rows.rows.len(), 1);
        assert_eq!(feather_rows.get(&feather_rows.rows[0], "id"), Some("7"));
    }

    fn write_arrow(path: &std::path::Path, select_sql: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let dest = duck::duckdb_path(path).replace('\'', "''");
        let sql = format!("LOAD nanoarrow; COPY ({select_sql}) TO '{dest}' (FORMAT arrow)");
        let out = std::process::Command::new(duck::duckdb_bin())
            .arg("-c")
            .arg(sql)
            .output()
            .expect("spawn duckdb");
        assert!(
            out.status.success(),
            "write arrow: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn folder_glob_treats_the_folder_name_as_literal_text() {
        let sql = sql_glob(Path::new("/data/sales*"), "*.parquet");
        assert!(sql.ends_with("/data/sales[*]/*.parquet"), "{sql}");
        let sql = sql_glob(Path::new("/data/run[1]?"), "**/*.csv");
        assert!(sql.ends_with("/data/run[[]1][?]/**/*.csv"), "{sql}");
        let sql = sql_glob(Path::new("/data/it's [a]"), "*.parquet");
        assert!(sql.ends_with("/data/it''s [[]a]/*.parquet"), "{sql}");
        let sql = sql_glob(Path::new("/data/plain"), "*.parquet");
        assert!(sql.ends_with("/data/plain/*.parquet"), "{sql}");
    }

    #[test]
    fn folders_named_with_glob_characters_open_only_their_own_files() {
        if !duckdb_ready() {
            return;
        }
        let root = temp_workspace();
        // `*` and `?` in the name would also match the sibling folder;
        // `[` would match no file. `*` and `?` are not legal Windows names.
        let mut cases = vec![("run[1]", "run1", 5)];
        if cfg!(unix) {
            cases.push(("sales*", "sales-2024", 1));
            cases.push(("q?x", "qzx", 3));
        }
        for (name, sibling, value) in cases {
            let dir = root.0.join(name);
            write_parquet(&dir.join("a.parquet"), &format!("SELECT {value} AS v"));
            write_parquet(
                &root.0.join(sibling).join("b.parquet"),
                &format!("SELECT {} AS v", value + 1),
            );
            let relation = relation_sql(&dir).expect("folder relation");
            let rows = duck::query_json(&format!("SELECT v FROM {relation} ORDER BY v"))
                .unwrap_or_else(|e| panic!("{name}: {e:#}\n{relation}"));
            let values: Vec<_> = rows
                .rows
                .iter()
                .map(|row| rows.get(row, "v").unwrap_or("").to_string())
                .collect();
            assert_eq!(values, vec![value.to_string()], "{name}: {relation}");
        }

        // A nested hive layout under a folder whose name has `*`.
        if cfg!(unix) {
            let hive = root.0.join("lake*");
            write_parquet(&hive.join("part=a").join("x.parquet"), "SELECT 7 AS v");
            write_parquet(
                &root.0.join("lake-other").join("part=b").join("y.parquet"),
                "SELECT 8 AS v",
            );
            let relation = relation_sql(&hive).expect("hive relation");
            let rows = duck::query_json(&format!("SELECT v FROM {relation}")).expect("hive query");
            assert_eq!(rows.rows.len(), 1, "{relation}");
            assert_eq!(rows.get(&rows.rows[0], "v"), Some("7"));
        }

        // CSV folders too.
        let csv = root.0.join("csv[a]");
        std::fs::create_dir_all(&csv).unwrap();
        std::fs::write(csv.join("a.csv"), "id\n1\n").unwrap();
        let relation = relation_sql(&csv).expect("csv folder");
        let rows = duck::query_json(&format!("SELECT id FROM {relation}"))
            .unwrap_or_else(|e| panic!("csv[a]: {e:#}\n{relation}"));
        assert_eq!(rows.rows.len(), 1);
    }

    #[test]
    fn single_files_with_glob_characters_open_only_the_chosen_file() {
        duck::require_duckdb();
        let root = temp_workspace();
        let formats = [
            ("parquet", "FORMAT parquet"),
            ("csv", "FORMAT csv, HEADER"),
            ("tsv", ""),
            ("json", "FORMAT json"),
            ("jsonl", "FORMAT json"),
            ("ndjson", "FORMAT json"),
            ("xlsx", "FORMAT xlsx, HEADER true"),
            ("arrow", "FORMAT arrow"),
            ("feather", "FORMAT arrow"),
        ];
        let mut sql = String::from("LOAD excel; LOAD nanoarrow;");
        for (ext, options) in formats {
            for value in ["chosen", "other"] {
                if ext != "tsv" {
                    let dest = duck::path_sql(&root.0.join(format!("seed-{value}.{ext}")));
                    sql.push_str(&format!(
                        "COPY (SELECT '{value}' AS v) TO {dest} ({options});"
                    ));
                } else {
                    std::fs::write(
                        root.0.join(format!("seed-{value}.tsv")),
                        format!("v\tid\n{value}\t1\n"),
                    )
                    .unwrap();
                }
            }
        }
        let out = std::process::Command::new(duck::duckdb_bin())
            .arg("-c")
            .arg(&sql)
            .output()
            .expect("spawn duckdb");
        assert!(
            out.status.success(),
            "write files: {}",
            String::from_utf8_lossy(&out.stderr)
        );

        // (chosen file, a different file that the unescaped name also matches)
        let mut cases = vec![
            ("run[1]", "run1"),
            ("parent[1]/a", "parent1/a"),
            ("it's ]", "it's plain"),
        ];
        if cfg!(unix) {
            cases.push(("sales*", "sales-2024"));
            cases.push(("q?x", "qzx"));
        }

        let mut failures = Vec::new();
        for (ext, _) in formats {
            for (chosen, other) in &cases {
                for (name, value) in [(*chosen, "chosen"), (*other, "other")] {
                    let path = root.0.join(format!("{name}.{ext}"));
                    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                    std::fs::copy(root.0.join(format!("seed-{value}.{ext}")), path).unwrap();
                }
            }
        }
        for (ext, _) in formats {
            for (chosen, _) in &cases {
                // Every format with brackets in the file name and in a parent
                // folder; the other characters on the most common formats.
                let common = matches!(ext, "parquet" | "csv");
                if !common && !chosen.contains('[') {
                    continue;
                }
                let path = root.0.join(format!("{chosen}.{ext}"));
                match crate::jobs::open_file(path.clone(), 20, false, None) {
                    crate::jobs::OpenOutcome::Rejected { message } => {
                        failures.push(format!("{}: {message}", path.display()));
                    }
                    crate::jobs::OpenOutcome::Loaded(loaded) => {
                        let values: Vec<&str> = loaded
                            .result
                            .as_ref()
                            .map(|r| {
                                r.rows
                                    .iter()
                                    .map(|row| r.get(row, "v").unwrap_or(""))
                                    .collect()
                            })
                            .unwrap_or_default();
                        if loaded.error.is_some()
                            || loaded.total_rows != Some(1)
                            || values != ["chosen"]
                        {
                            failures.push(format!(
                                "{}: got {values:?} (rows {:?}, error {:?}); {}",
                                path.display(),
                                loaded.total_rows,
                                loaded.error,
                                loaded.relation
                            ));
                        }
                    }
                }
            }
        }

        // The grid fallback for a workbook reads the same file.
        let workbook = root.0.join("run[1].xlsx");
        let book = book::Workbook::open(&workbook).unwrap();
        let grid = book.grid_sql(&workbook, "Sheet1");
        match duck::query_json(&format!("SELECT A FROM {grid}")) {
            Ok(rows) => {
                let values: Vec<&str> = rows
                    .rows
                    .iter()
                    .map(|row| rows.get(row, "A").unwrap_or(""))
                    .collect();
                if values != ["v", "chosen"] {
                    failures.push(format!("{grid}: {values:?}"));
                }
            }
            Err(e) => failures.push(format!("{grid}: {e:#}")),
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }
}
