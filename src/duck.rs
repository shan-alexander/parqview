//! Thin DuckDB CLI backend — uses system `duckdb` (no native lib link / no SSL UI).
//!
//! Each thread keeps one interactive `duckdb -json` process. `query_json` writes
//! SQL to that process, so a view created by one call is still there for the next.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};

/// One grid value. Null stays distinct from an empty string.
#[derive(Debug, Clone, PartialEq)]
pub enum Cell {
    Null,
    Text(String),
    Number(String),
    Bool(bool),
}

impl Cell {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Cell::Null => None,
            Cell::Text(s) | Cell::Number(s) => Some(s.as_str()),
            Cell::Bool(true) => Some("true"),
            Cell::Bool(false) => Some("false"),
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Cell::Null)
    }
}

#[derive(Debug, Clone, Default)]
pub struct QueryResult {
    pub columns: Vec<String>,
    /// Parallel to `columns`. Empty string means the type was not observed.
    pub types: Vec<String>,
    pub rows: Vec<Vec<Cell>>,
    pub row_count_hint: Option<u64>,
    pub elapsed_ms: u128,
    pub sql: String,
}

/// Marker error: this DuckDB call lost the race to a newer job.
#[derive(Debug)]
struct Superseded;

impl std::fmt::Display for Superseded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("superseded")
    }
}

impl std::error::Error for Superseded {}

pub fn is_superseded(err: &anyhow::Error) -> bool {
    err.chain()
        .any(|e| e.downcast_ref::<Superseded>().is_some())
}

/// Shared between the UI thread and the DuckDB worker.
///
/// The worker installs `(control, job_id)` on its thread. The UI stores a new
/// id and kills the running child; in-flight reads then return [`Superseded`].
#[derive(Clone)]
pub struct JobControl {
    latest: Arc<AtomicU64>,
    child: Arc<Mutex<Option<std::process::Child>>>,
}

impl JobControl {
    pub fn new() -> Self {
        Self {
            latest: Arc::new(AtomicU64::new(0)),
            child: Arc::new(Mutex::new(None)),
        }
    }

    pub fn set_latest(&self, id: u64) {
        self.latest.store(id, Ordering::SeqCst);
    }

    pub fn latest(&self) -> u64 {
        self.latest.load(Ordering::SeqCst)
    }

    pub fn cancel_running(&self) {
        let mut guard = self.child.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(child) = guard.as_mut() {
            let _ = child.kill();
        }
    }

    fn park_child(&self, child: Child) {
        let mut guard = lock_child(self);
        if let Some(mut old) = guard.take() {
            let _ = old.kill();
            let _ = old.wait();
        }
        *guard = Some(child);
    }

    fn take_child(&self) -> Option<Child> {
        lock_child(self).take()
    }
}

thread_local! {
    static ACTIVE_JOB: RefCell<Option<(JobControl, u64)>> = const { RefCell::new(None) };
}

/// Install cancel control for DuckDB calls on this thread. `None` clears it.
pub fn set_active_job(job: Option<(JobControl, u64)>) {
    ACTIVE_JOB.with(|slot| *slot.borrow_mut() = job);
}

fn superseded() -> anyhow::Error {
    anyhow::Error::new(Superseded)
}

/// The persistent DuckDB process exited or could not be read. Holds what it
/// wrote to stderr, which is empty when it was killed.
#[derive(Debug)]
struct SessionDied(String);

impl std::fmt::Display for SessionDied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("duckdb session exited")?;
        if !self.0.is_empty() {
            write!(f, ": {}", self.0)?;
        }
        Ok(())
    }
}

impl std::error::Error for SessionDied {}

fn is_session_died(err: &anyhow::Error) -> bool {
    err.chain()
        .any(|e| e.downcast_ref::<SessionDied>().is_some())
}

fn lock_child(ctl: &JobControl) -> std::sync::MutexGuard<'_, Option<std::process::Child>> {
    ctl.child.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn duckdb_bin() -> PathBuf {
    std::env::var_os("DUCKDB_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("duckdb"))
}

/// How long DuckDB may take to print its version before it counts as stuck.
const VERSION_LIMIT: Duration = Duration::from_secs(10);

/// Ask DuckDB for its version. The error text is written for the person using
/// the app: what is wrong with DuckDB and what to do about it.
pub fn check_duckdb_version() -> Result<String> {
    let from_env = std::env::var_os("DUCKDB_BIN").is_some();
    version_of(&duckdb_bin(), from_env, VERSION_LIMIT)
}

/// `from_env` says that `bin` came from `DUCKDB_BIN` and not from a search of `PATH`.
fn version_of(bin: &Path, from_env: bool, limit: Duration) -> Result<String> {
    let shown = bin.display();
    let mut cmd = Command::new(bin);
    cmd.arg("--version").stdin(Stdio::null());
    let out = match spawn_output(&mut cmd, limit) {
        Ok(out) => out,
        Err(e) if is_superseded(&e) => return Err(e),
        Err(e) if e.is::<TimedOut>() => bail!(
            "DuckDB did not answer within {} seconds.\n\
             Check that `{shown} --version` works in a terminal, then try again.",
            limit.as_secs()
        ),
        // A file that is there can still fail with NotFound, when its
        // interpreter or loader is missing. That is not a wrong path.
        Err(e) if is_not_found(&e) && !(from_env && bin.exists()) => {
            if from_env {
                bail!(
                    "DuckDB was not found at {shown}, the path in DUCKDB_BIN.\n\
                     Put DuckDB there and try again, or correct DUCKDB_BIN and restart parqview."
                );
            }
            bail!(
                "DuckDB was not found. parqview needs the `duckdb` command to read files.\n\
                 Install it from https://duckdb.org/install/ or set DUCKDB_BIN to its full path.\n\
                 Then try again. If you changed PATH or DUCKDB_BIN, restart parqview first."
            );
        }
        Err(e) => bail!("DuckDB could not be started ({shown}): {e:#}"),
    };
    // Cancelling kills the process, which can look like a failed one here.
    if job_cancelled() {
        return Err(superseded());
    }
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        bail!(
            "DuckDB could not be started: `{shown} --version` failed ({}).\n{}",
            out.status,
            stderr.trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn is_not_found(err: &anyhow::Error) -> bool {
    err.downcast_ref::<std::io::Error>()
        .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

/// Run SQL; expect JSON array of objects (duckdb -json).
///
/// Uses this thread's persistent DuckDB process. If that process has died,
/// it is started again and the statement runs once more.
pub fn query_json(sql: &str) -> Result<QueryResult> {
    match query_json_once(sql) {
        Err(e) if is_session_died(&e) => {
            drop_session();
            query_json_once(sql)
        }
        other => other,
    }
}

fn query_json_once(sql: &str) -> Result<QueryResult> {
    SESSION.with(|slot| {
        let mut guard = slot.borrow_mut();
        if guard.as_ref().is_some_and(|session| !session.is_alive()) {
            *guard = None;
        }
        let fresh = guard.is_none();
        if fresh {
            *guard = Some(DuckSession::spawn()?);
        }
        let session = guard.as_mut().expect("duckdb session");
        if fresh {
            replay_data_view(session)?;
        }
        session.query_json(sql)
    })
}

thread_local! {
    static DATA_RELATION: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Point the `data` view at `relation` (`read_parquet(...)`, a subquery, …).
///
/// The view lives in this thread's DuckDB process. A new process restores it.
pub fn register_data(relation: &str) -> Result<()> {
    let sql = format!("CREATE OR REPLACE VIEW data AS SELECT * FROM {relation}");
    query_json(&sql)?;
    DATA_RELATION.with(|slot| *slot.borrow_mut() = Some(relation.to_string()));
    Ok(())
}

/// The relation behind the `data` view on this thread, for [`restore_data`].
pub fn data_relation() -> Option<String> {
    DATA_RELATION.with(|slot| slot.borrow().clone())
}

/// Point `data` back at `relation` after an open that did not finish.
///
/// The DuckDB process still holds the unfinished view, so it is dropped. The
/// next statement starts a new one with `relation` in place.
pub fn restore_data(relation: Option<String>) {
    if data_relation() == relation {
        return;
    }
    DATA_RELATION.with(|slot| *slot.borrow_mut() = relation);
    drop_session();
}

fn replay_data_view(session: &mut DuckSession) -> Result<()> {
    let Some(relation) = DATA_RELATION.with(|slot| slot.borrow().clone()) else {
        return Ok(());
    };
    let sql = format!("CREATE OR REPLACE VIEW data AS SELECT * FROM {relation}");
    match session.exec(&sql) {
        Ok(_) => Ok(()),
        Err(e) if is_superseded(&e) || is_session_died(&e) => Err(e),
        Err(_) => {
            // The file may be gone. Drop the view so later statements still run.
            DATA_RELATION.with(|slot| *slot.borrow_mut() = None);
            Ok(())
        }
    }
}

fn drop_session() {
    SESSION.with(|slot| *slot.borrow_mut() = None);
}

#[cfg(test)]
fn columns_and_rows(arr: &[Value]) -> Result<(Vec<String>, Vec<Vec<Cell>>)> {
    cell_rows(arr, true)
}

/// Column order follows the first object's key order (`serde_json` preserve_order).
/// Encoded results contain markers for bare non-finite numbers.
/// Otherwise every string is text from the data.
fn cell_rows(arr: &[Value], encoded: bool) -> Result<(Vec<String>, Vec<Vec<Cell>>)> {
    let mut columns: Vec<String> = Vec::new();
    if let Some(Value::Object(map)) = arr.first() {
        columns = map.keys().cloned().collect();
    }

    let mut rows = Vec::with_capacity(arr.len());
    for item in arr {
        let Value::Object(map) = item else {
            bail!("expected object rows in JSON array");
        };
        let mut row = Vec::with_capacity(columns.len());
        for c in &columns {
            let cell = match map.get(c) {
                Some(v) => json_cell(v, encoded),
                None => Cell::Null,
            };
            row.push(cell);
        }
        rows.push(row);
    }
    Ok((columns, rows))
}

fn json_cell(v: &Value, encoded: bool) -> Cell {
    match v {
        Value::Null => Cell::Null,
        Value::Bool(b) => Cell::Bool(*b),
        Value::Number(n) => Cell::Number(n.to_string()),
        // Bare NaN / Infinity are rewritten into these strings before parse.
        // A quoted JSON string "NaN" does not use the prefix and stays text.
        Value::String(s) if encoded => {
            if let Some(n) = nonfinite_name(s) {
                Cell::Number(n.into())
            } else if s.starts_with("\u{1}\u{1}") {
                Cell::Text(s[1..].to_owned())
            } else {
                Cell::Text(s.clone())
            }
        }
        Value::String(s) => Cell::Text(s.clone()),
        other if encoded => Cell::Text(restore_nonfinite_display(other.to_string())),
        other => Cell::Text(other.to_string()),
    }
}

fn nonfinite_name(s: &str) -> Option<&'static str> {
    match s {
        NONFINITE_NAN => Some("NaN"),
        NONFINITE_INF => Some("Infinity"),
        NONFINITE_NEG_INF => Some("-Infinity"),
        _ => None,
    }
}

/// Index of the closing quote of a JSON string whose content starts at `start`,
/// or the end of the input when there is none.
fn json_string_end(bytes: &[u8], start: usize) -> usize {
    let mut i = start;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i = (i + 2).min(bytes.len()),
            b'"' => return i,
            _ => i += 1,
        }
    }
    bytes.len()
}

fn json_string_is_key(bytes: &[u8], end: usize) -> bool {
    let mut i = end + 1;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    bytes.get(i) == Some(&b':')
}

/// Show nested non-finite numbers as DuckDB writes them, and restore text
/// that was escaped to distinguish it from the internal markers.
fn restore_nonfinite_display(text: String) -> String {
    const MARK: &str = r"\u0001";
    if !text.contains(MARK) {
        return text;
    }
    let bytes = text.as_bytes();
    let mut out: Option<String> = None;
    let mut last = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'"' {
            i += 1;
            continue;
        }
        let start = i;
        let end = json_string_end(bytes, i + 1);
        if end == bytes.len() {
            break;
        }
        i = end + 1;
        let content = &text[start + 1..end];
        let Some(rest) = content.strip_prefix(MARK) else {
            continue;
        };
        if json_string_is_key(bytes, end) {
            continue;
        }
        let number = match rest {
            "NaN" => Some("NaN"),
            "Infinity" => Some("Infinity"),
            "-Infinity" => Some("-Infinity"),
            _ => None,
        };
        if number.is_some() || rest.starts_with(MARK) {
            let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
            buf.push_str(&text[last..start]);
            if let Some(n) = number {
                buf.push_str(n);
                last = end + 1;
            } else {
                buf.push('"');
                last = start + 1 + MARK.len();
            }
        }
    }
    match out {
        Some(mut buf) => {
            buf.push_str(&text[last..]);
            buf
        }
        None => text,
    }
}

const NONFINITE_NAN: &str = "\u{1}NaN";
const NONFINITE_INF: &str = "\u{1}Infinity";
const NONFINITE_NEG_INF: &str = "\u{1}-Infinity";

/// Parse one DuckDB `-json` value.
///
/// DuckDB emits bare `NaN`, `Infinity`, and `-Infinity`. Those are not JSON.
/// DuckDB 1.4 writes the infinities as `1e999` and `-1e999`, which no `f64` can
/// hold. All of them become numbers in the grid. A JSON string `"NaN"` is left as text.
fn parse_duckdb_json(text: &str) -> Result<Value> {
    parse_duckdb_json_encoded(text).map(|(value, _)| value)
}

fn parse_duckdb_json_encoded(text: &str) -> Result<(Value, bool)> {
    let normalized = normalize_nonfinite_json(text);
    // Not `from_str::<Value>`: that drops all but one of the columns that share a name.
    let mut de = serde_json::Deserializer::from_str(normalized.as_ref());
    de.deserialize_any(ResultSet)
        .and_then(|value| de.end().map(|()| value))
        .map(|value| (value, matches!(normalized, Cow::Owned(_))))
        .with_context(|| format!("parse duckdb JSON:\n{text}"))
}

/// Reads an array of rows. A plain [`Value`] would drop columns, because
/// `SELECT a.id, b.id` arrives as `{"id":1,"id":null}` and a map keeps one `id`.
struct ResultSet;

impl<'de> Visitor<'de> for ResultSet {
    type Value = Value;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a JSON array of rows")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut rows = Vec::new();
        let Some((columns, first)) = seq.next_element_seed(FirstRow)? else {
            return Ok(Value::Array(rows));
        };
        rows.push(first);
        while let Some(row) = seq.next_element_seed(NextRow(&columns))? {
            rows.push(row);
        }
        Ok(Value::Array(rows))
    }
}

/// The first row, and the column names the other rows reuse.
struct FirstRow;

impl<'de> DeserializeSeed<'de> for FirstRow {
    type Value = (Vec<String>, Value);

    fn deserialize<D: Deserializer<'de>>(self, de: D) -> Result<Self::Value, D::Error> {
        de.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for FirstRow {
    type Value = (Vec<String>, Value);

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a row object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut columns = Vec::new();
        let mut cells = Vec::new();
        while let Some((name, cell)) = map.next_entry::<String, Value>()? {
            columns.push(name);
            cells.push(cell);
        }
        let columns = unique_columns(columns);
        let row = columns.iter().cloned().zip(cells).collect();
        Ok((columns, Value::Object(row)))
    }
}

/// A later row. DuckDB writes every column in the same order in every row, so
/// a cell belongs to the column at its position.
struct NextRow<'a>(&'a [String]);

impl<'de> DeserializeSeed<'de> for NextRow<'_> {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, de: D) -> Result<Value, D::Error> {
        de.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for NextRow<'_> {
    type Value = Value;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "a row object with {} columns", self.0.len())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut row = Map::with_capacity(self.0.len());
        for name in self.0 {
            let Some((IgnoredAny, cell)) = map.next_entry()? else {
                return Err(serde::de::Error::invalid_length(row.len(), &self));
            };
            row.insert(name.clone(), cell);
        }
        if map.next_key::<IgnoredAny>()?.is_some() {
            return Err(serde::de::Error::invalid_length(row.len() + 1, &self));
        }
        Ok(Value::Object(row))
    }
}

/// Rename repeated columns the way DuckDB does inside a subquery: `id`, `id`
/// becomes `id`, `id_1`. Names that differ only in ASCII case count as repeats.
///
/// Sorting by a header wraps the statement in `SELECT * FROM (…)`, so these are
/// the names DuckDB will accept there.
fn unique_columns(mut names: Vec<String>) -> Vec<String> {
    // Lowercase name to the next suffix to try for it.
    let mut taken: HashMap<String, usize> = HashMap::with_capacity(names.len());
    for name in &mut names {
        let key = name.to_ascii_lowercase();
        let Some(&next) = taken.get(&key) else {
            taken.insert(key, 1);
            continue;
        };
        let mut suffix = next;
        while taken.contains_key(&format!("{key}_{suffix}")) {
            suffix += 1;
        }
        taken.insert(format!("{key}_{suffix}"), 1);
        taken.insert(key, suffix + 1);
        *name = format!("{name}_{suffix}");
    }
    names
}

fn normalize_nonfinite_json(text: &str) -> Cow<'_, str> {
    normalize_json(text, true)
}

fn normalize_json(text: &str, overflow_is_infinite: bool) -> Cow<'_, str> {
    if !text.contains("NaN")
        && !text.contains("Infinity")
        && !(overflow_is_infinite && text.contains("1e999"))
    {
        return Cow::Borrowed(text);
    }
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len() + 16);
    let mut last = 0;
    let mut i = 0;
    let mut in_str = false;
    let mut changed = false;
    while i < bytes.len() {
        if in_str {
            if bytes[i] == b'\\' {
                i = (i + 2).min(bytes.len());
                continue;
            }
            if bytes[i] == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if bytes[i] == b'"' {
            in_str = true;
            i += 1;
            // Distinguish data that starts with the marker prefix from the
            // markers themselves by adding one more prefix to that data.
            let rest = &bytes[i..];
            if rest.starts_with(br"\u0001") || rest.starts_with(&[1]) {
                let end = json_string_end(bytes, i);
                if !json_string_is_key(bytes, end) {
                    out.push_str(&text[last..i]);
                    out.push_str(r"\u0001");
                    last = i;
                }
            }
            continue;
        }
        if let Some((len, replacement)) = nonfinite_at(bytes, i) {
            if overflow_is_infinite || !bytes[i..i + len].ends_with(b"1e999") {
                changed = true;
                out.push_str(&text[last..i]);
                out.push_str(replacement);
                i += len;
                last = i;
                continue;
            }
        }
        i += 1;
    }
    if !changed {
        return Cow::Borrowed(text);
    }
    out.push_str(&text[last..]);
    Cow::Owned(out)
}

fn nonfinite_at(bytes: &[u8], i: usize) -> Option<(usize, &'static str)> {
    if i > 0 && is_json_ident_byte(bytes[i - 1]) {
        return None;
    }
    if bytes[i] == b'-' {
        let rest = i + 1;
        if token_at(bytes, rest, b"Infinity") {
            return Some((1 + "Infinity".len(), "\"\\u0001-Infinity\""));
        }
        if token_at(bytes, rest, b"1e999") {
            return Some((1 + "1e999".len(), "\"\\u0001-Infinity\""));
        }
        return None;
    }
    if token_at(bytes, i, b"Infinity") {
        return Some(("Infinity".len(), "\"\\u0001Infinity\""));
    }
    if token_at(bytes, i, b"1e999") {
        return Some(("1e999".len(), "\"\\u0001Infinity\""));
    }
    if token_at(bytes, i, b"NaN") {
        return Some((3, "\"\\u0001NaN\""));
    }
    None
}

fn token_at(bytes: &[u8], i: usize, word: &[u8]) -> bool {
    let end = i + word.len();
    if end > bytes.len() || &bytes[i..end] != word {
        return false;
    }
    end == bytes.len() || !is_json_ident_byte(bytes[end])
}

fn is_json_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn infer_types(columns: &[String], rows: &[Vec<Cell>]) -> Vec<String> {
    columns
        .iter()
        .enumerate()
        .map(|(i, _)| {
            let mut saw_number = false;
            let mut saw_bool = false;
            let mut saw_text = false;
            for row in rows {
                match row.get(i) {
                    Some(Cell::Number(_)) => saw_number = true,
                    Some(Cell::Bool(_)) => saw_bool = true,
                    Some(Cell::Text(_)) => saw_text = true,
                    _ => {}
                }
            }
            if saw_text {
                "VARCHAR"
            } else if saw_number && !saw_bool {
                "DOUBLE"
            } else if saw_bool && !saw_number {
                "BOOLEAN"
            } else {
                ""
            }
        })
        .map(str::to_string)
        .collect()
}

/// Pretty-print a JSON object or array. Other text is returned unchanged.
///
/// Called when a cell is inspected, not while rows are parsed.
pub(crate) fn pretty_json_text(s: &str) -> std::borrow::Cow<'_, str> {
    let t = s.trim();
    let looks_json =
        (t.starts_with('{') && t.ends_with('}')) || (t.starts_with('[') && t.ends_with(']'));
    if looks_json {
        let mut encoded = false;
        let parsed = serde_json::from_str::<Value>(t).or_else(|err| {
            let normalized = normalize_json(t, false);
            match normalized {
                Cow::Owned(n) => {
                    encoded = true;
                    serde_json::from_str::<Value>(&n)
                }
                Cow::Borrowed(_) => Err(err),
            }
        });
        if let Ok(v) = parsed {
            if matches!(v, Value::Object(_) | Value::Array(_)) {
                if let Ok(pretty) = serde_json::to_string_pretty(&v) {
                    return std::borrow::Cow::Owned(if encoded {
                        restore_nonfinite_display(pretty)
                    } else {
                        pretty
                    });
                }
            }
        }
    }
    std::borrow::Cow::Borrowed(s)
}

pub fn count_relation(relation: &str) -> Result<u64> {
    let sql = format!("SELECT count(*)::BIGINT AS n FROM {relation}");
    let r = query_json(&sql)?;
    let n = r
        .rows
        .first()
        .and_then(|row| row.first())
        .and_then(Cell::as_str)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    Ok(n)
}

/// Filesystem path in the form DuckDB accepts: forward slashes, no `\\?\` prefix.
pub fn duckdb_path(path: &Path) -> String {
    let mut text = path.to_string_lossy().into_owned();
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        text = rest.to_string();
        if let Some(unc) = text.strip_prefix(r"UNC\") {
            text = format!("//{unc}");
        }
    }
    text.replace('\\', "/")
}

/// Quote a filesystem path for a DuckDB string literal, without escaping glob
/// characters. Use this when the quoted path is an ordinary string, such as
/// the destination of `COPY`.
#[cfg(test)]
pub fn path_sql(path: &Path) -> String {
    let s = duckdb_path(path).replace('\'', "''");
    format!("'{s}'")
}

/// The path as DuckDB glob text that matches only this path. Not quoted for SQL.
///
/// DuckDB reads the paths given to its file readers as glob patterns.
/// `*`, `?` and `[` in a file or folder name act as wildcards, so
/// `sales*.csv` would also read `sales-2024.csv`, and `run[1].parquet` could
/// read `run1.parquet`. Each one is wrapped in a character class so it only
/// matches itself. `]` outside a class is already literal.
pub(crate) fn literal_glob(path: &Path) -> String {
    let path = duckdb_path(path);
    if !path.contains(['*', '?', '[']) {
        return path;
    }
    let extra = path
        .chars()
        .filter(|c| matches!(c, '*' | '?' | '['))
        .count()
        * 2;
    let mut text = String::with_capacity(path.len() + extra);
    for ch in path.chars() {
        match ch {
            '*' | '?' | '[' => {
                text.push('[');
                text.push(ch);
                text.push(']');
            }
            _ => text.push(ch),
        }
    }
    text
}

/// Quote the path of one chosen file for a DuckDB read, so that only that
/// file is read even when its name or a parent folder has glob characters.
///
/// For example, `/data/it's [1].csv` becomes `'/data/it''s [[]1].csv'`.
/// This escaping is only for file reads. An ordinary SQL string, such as the
/// destination of `COPY`, needs only SQL quoting of [`duckdb_path`].
pub(crate) fn read_path_sql(path: &Path) -> String {
    let path = literal_glob(path).replace('\'', "''");
    format!("'{path}'")
}

impl QueryResult {
    /// TSV for clipboard (headers + rows). Newlines in cells become spaces.
    pub fn to_tsv(&self) -> String {
        let mut out = String::new();
        out.push_str(&self.columns.join("\t"));
        out.push('\n');
        for row in &self.rows {
            let line: Vec<String> = row
                .iter()
                .map(|c| c.as_str().unwrap_or("").replace(['\t', '\n', '\r'], " "))
                .collect();
            out.push_str(&line.join("\t"));
            out.push('\n');
        }
        out
    }

    /// Look up a cell by column name (stable across DuckDB JSON key ordering).
    pub fn cell<'a>(&self, row: &'a [Cell], col: &str) -> Option<&'a Cell> {
        let i = self.columns.iter().position(|c| c == col)?;
        row.get(i)
    }

    /// Text of a cell. SQL NULL and a missing column are both `None`.
    pub fn get<'a>(&self, row: &'a [Cell], col: &str) -> Option<&'a str> {
        self.cell(row, col).and_then(Cell::as_str)
    }

    pub fn get_u64(&self, row: &[Cell], col: &str) -> Option<u64> {
        self.get(row, col)?.parse().ok()
    }

    /// True when this column should be drawn right-aligned.
    ///
    /// A declared SQL type wins. Otherwise a column of only numbers (and nulls)
    /// counts as numeric.
    pub fn column_is_numeric(&self, index: usize) -> bool {
        if let Some(ty) = self.types.get(index) {
            if !ty.is_empty() {
                return is_numeric_sql_type(ty);
            }
        }
        let mut saw_number = false;
        for row in &self.rows {
            match row.get(index) {
                Some(Cell::Number(_)) => saw_number = true,
                Some(Cell::Null) => {}
                Some(_) => return false,
                None => {}
            }
        }
        saw_number
    }
}

fn is_numeric_sql_type(dtype: &str) -> bool {
    let d = dtype.to_ascii_lowercase();
    d.contains("int")
        || d.contains("float")
        || d.contains("double")
        || d.contains("decimal")
        || d.contains("numeric")
        || d.contains("hugeint")
        || d == "real"
}

thread_local! {
    static SESSION: RefCell<Option<DuckSession>> = const { RefCell::new(None) };
}

/// One interactive `duckdb -json` process.
///
/// Each statement is followed by `SELECT '<token>' AS pv_marker`. Lines before
/// that marker are the result. Cancelling parks the child where [`JobControl`]
/// can kill it; the next query starts a new process.
struct DuckSession {
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    stdout_rx: Receiver<std::io::Result<String>>,
    stdout_thread: Option<thread::JoinHandle<()>>,
    stderr_buf: Arc<Mutex<String>>,
    stderr_thread: Option<thread::JoinHandle<()>>,
    parked: Option<JobControl>,
    shut: bool,
    excel: bool,
    nanoarrow: bool,
    /// Set while INSTALL/LOAD runs, so that statement does not load itself again.
    preparing: bool,
    /// Stderr set aside until the first statement is answered, then `None`.
    /// A DuckDB that rejects our arguments explains itself here and exits.
    startup_stderr: Option<String>,
}

/// Set once this DuckDB has rejected `-no-init`, which 1.5.0 and older lack.
static NO_INIT_REJECTED: AtomicBool = AtomicBool::new(false);

/// Arguments for a session that ignores the user's `~/.duckdbrc`.
///
/// `-no-init` is preferred. Older versions get an empty init file instead.
fn session_args(no_init_rejected: bool) -> &'static [&'static str] {
    if !no_init_rejected {
        &["-json", "-interactive", "-no-init"]
    } else if cfg!(windows) {
        &["-json", "-interactive", "-init", "NUL"]
    } else {
        &["-json", "-interactive", "-init", "/dev/null"]
    }
}

impl DuckSession {
    fn spawn() -> Result<Self> {
        let mut cmd = Command::new(duckdb_bin());
        cmd.args(session_args(NO_INIT_REJECTED.load(Ordering::Relaxed)));
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().with_context(|| {
            format!(
                "failed to spawn duckdb ({}). Is duckdb on PATH?",
                duckdb_bin().display()
            )
        })?;
        let stdin = child.stdin.take().context("duckdb stdin")?;
        let stdout = child.stdout.take().context("duckdb stdout")?;
        let stderr = child.stderr.take().context("duckdb stderr")?;

        let (tx, stdout_rx) = mpsc::channel();
        let stdout_thread = thread::Builder::new()
            .name("parqview-duck-out".into())
            .spawn(move || pump_stdout(stdout, tx))
            .context("spawn stdout reader")?;
        let stderr_buf = Arc::new(Mutex::new(String::new()));
        let stderr_for_thread = Arc::clone(&stderr_buf);
        let stderr_thread = thread::Builder::new()
            .name("parqview-duck-err".into())
            .spawn(move || pump_stderr(stderr, stderr_for_thread))
            .context("spawn stderr reader")?;

        Ok(Self {
            child: Some(child),
            stdin: Some(stdin),
            stdout_rx,
            stdout_thread: Some(stdout_thread),
            stderr_buf,
            stderr_thread: Some(stderr_thread),
            parked: None,
            shut: false,
            excel: false,
            nanoarrow: false,
            preparing: false,
            startup_stderr: Some(String::new()),
        })
    }

    /// Excel and nanoarrow are downloaded once per process, then loaded again
    /// after this session is respawned.
    fn prepare_extensions(&mut self, sql: &str) -> Result<()> {
        let lower = sql.to_ascii_lowercase();
        if !self.excel && needs_excel(&lower) {
            self.install("INSTALL excel; LOAD excel;")?;
            self.excel = true;
        }
        if !self.nanoarrow && needs_arrow(&lower) {
            self.install("INSTALL nanoarrow FROM community; LOAD nanoarrow;")?;
            self.nanoarrow = true;
        }
        Ok(())
    }

    fn install(&mut self, sql: &str) -> Result<()> {
        self.preparing = true;
        let result = self.exec(sql);
        self.preparing = false;
        result.map(|_| ())
    }

    fn is_alive(&self) -> bool {
        !self.shut
    }

    fn query_json(&mut self, sql: &str) -> Result<QueryResult> {
        let start = std::time::Instant::now();
        let line = self.exec(sql)?;
        let elapsed_ms = start.elapsed().as_millis();
        if line.is_empty() {
            return Ok(empty_result(sql, elapsed_ms));
        }
        let (val, encoded): (Value, bool) = parse_duckdb_json_encoded(&line)?;
        let arr = match val {
            Value::Array(a) => a,
            other => bail!("expected JSON array from duckdb, got {other}"),
        };
        if arr.is_empty() {
            let (columns, types) = self.describe_columns(sql)?;
            return Ok(QueryResult {
                columns,
                types,
                rows: vec![],
                row_count_hint: Some(0),
                elapsed_ms,
                sql: sql.to_string(),
            });
        }
        let (columns, rows) = cell_rows(&arr, encoded)?;
        let n = rows.len() as u64;
        let types = infer_types(&columns, &rows);
        Ok(QueryResult {
            columns,
            types,
            rows,
            row_count_hint: Some(n),
            elapsed_ms,
            sql: sql.to_string(),
        })
    }

    /// Column names and types for an empty result. Cancel and a dead process
    /// propagate; a describe failure leaves the columns blank.
    fn describe_columns(&mut self, sql: &str) -> Result<(Vec<String>, Vec<String>)> {
        // A closing semicolon or comment would end or hide the parentheses.
        let body = scan_sql(sql)?.body;
        let q = format!("SELECT column_name, column_type FROM (DESCRIBE ({body}))");
        match self.exec(&q) {
            Ok(line) => Ok(columns_from_describe_json(&line)),
            Err(e) if is_superseded(&e) || is_session_died(&e) => Err(e),
            Err(_) => Ok((vec![], vec![])),
        }
    }

    /// Run `sql`. `Ok("")` means it produced no JSON row set (a view, for
    /// example). When any of several statements fails, the whole call fails.
    fn exec(&mut self, sql: &str) -> Result<String> {
        if !self.preparing {
            self.prepare_extensions(sql)?;
        }
        let scan = scan_sql(sql)?;
        let stmt = format!("{};", scan.body);
        if job_cancelled() {
            return Err(superseded());
        }
        self.ensure_running()?;
        {
            let mut buf = self.stderr_buf.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(startup) = &mut self.startup_stderr {
                startup.push_str(&buf);
            }
            buf.clear();
        }
        self.park();
        if job_cancelled() {
            self.reclaim_or_die();
            return Err(superseded());
        }
        let token = marker_token();
        if let Err(e) = self.write_statement(&stmt, &token) {
            return Err(self.died().context(e));
        }

        // DuckDB splits a JSON array across lines once it has more than one
        // row. Several statements produce several arrays; the last one is
        // the result. The marker statement is a single row, so it stays one line.
        let mut pending = JsonStream::default();
        let mut last_json: Option<String> = None;
        loop {
            if job_cancelled() {
                self.shutdown();
                return Err(superseded());
            }
            match self.stdout_rx.recv_timeout(Duration::from_millis(5)) {
                Ok(Ok(line)) => {
                    if let Some(before) = split_marker(&line, &token) {
                        self.startup_stderr = None;
                        // DuckDB 2.0 leaves a result open when a row fails, and
                        // the marker then follows on the same line.
                        let piece = if pending.is_empty() {
                            bracket_payload(before)
                        } else {
                            Some(before)
                        };
                        if let Some(value) = piece.and_then(|piece| pending.push(piece)) {
                            last_json = Some(value);
                        }
                        break;
                    }
                    let piece = if pending.is_empty() {
                        let Some(payload) = bracket_payload(&line) else {
                            continue;
                        };
                        payload
                    } else {
                        line.trim()
                    };
                    if let Some(value) = pending.push(piece) {
                        last_json = Some(value);
                    }
                }
                Ok(Err(e)) => {
                    return Err(self.died().context(e));
                }
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    if job_cancelled() {
                        self.shutdown();
                        return Err(superseded());
                    }
                    return Err(self.died());
                }
            }
        }
        if !self.reclaim_or_die() {
            return if job_cancelled() {
                Err(superseded())
            } else {
                Err(self.died())
            };
        }
        if job_cancelled() {
            self.shutdown();
            return Err(superseded());
        }
        // A complete result from a single statement cannot come with an error.
        // Otherwise a row may have failed part way, or another statement failed.
        if !pending.is_empty() || (last_json.is_some() && scan.several) {
            let err = self.wait_stderr();
            if has_error_line(&err) {
                bail!("{err}");
            }
        }
        if last_json.is_none() && !pending.is_empty() {
            last_json = Some(pending.text);
        }
        if last_json.is_none() {
            let err = self.wait_stderr();
            if !err.is_empty() {
                bail!("{err}");
            }
            return Ok(String::new());
        }
        Ok(last_json.unwrap_or_default())
    }

    fn write_statement(&mut self, stmt: &str, token: &str) -> std::io::Result<()> {
        let stdin = self.stdin.as_mut().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::BrokenPipe, "duckdb stdin closed")
        })?;
        // Reset the mode in case an earlier statement changed it.
        writeln!(stdin, ".mode json")?;
        writeln!(stdin, "{stmt}")?;
        writeln!(stdin, "SELECT '{token}' AS pv_marker;")?;
        stdin.flush()
    }

    fn ensure_running(&mut self) -> Result<()> {
        let running = self
            .child
            .as_mut()
            .is_some_and(|child| matches!(child.try_wait(), Ok(None)));
        if running {
            Ok(())
        } else {
            Err(self.died())
        }
    }

    /// Shut the session and report why the process went away.
    fn died(&mut self) -> anyhow::Error {
        let reader = self.stderr_thread.take();
        self.shutdown();
        // The process is gone, so its stderr ends as soon as the reader catches
        // up. The bound covers a pipe that something else still holds open.
        if let Some(reader) = reader {
            for _ in 0..100 {
                if reader.is_finished() {
                    break;
                }
                thread::sleep(Duration::from_millis(5));
            }
        }
        let mut stderr = self.startup_stderr.take().unwrap_or_default();
        stderr.push_str(&self.stderr_text());
        // `query_json` retries a dead session once, now without the flag.
        if stderr.contains("-no-init") {
            NO_INIT_REJECTED.store(true, Ordering::Relaxed);
        }
        anyhow::Error::new(SessionDied(stderr.trim().to_string()))
    }

    fn park(&mut self) {
        let Some(child) = self.child.take() else {
            return;
        };
        let Some((ctl, _)) = active_job() else {
            self.child = Some(child);
            return;
        };
        ctl.park_child(child);
        self.parked = Some(ctl);
    }

    /// Take the child back. `false` means it is gone and the session is shut.
    fn reclaim_or_die(&mut self) -> bool {
        if let Some(ctl) = self.parked.take() {
            self.child = ctl.take_child();
        }
        let running = self
            .child
            .as_mut()
            .is_some_and(|child| matches!(child.try_wait(), Ok(None)));
        if running {
            true
        } else {
            self.shutdown();
            false
        }
    }

    fn wait_stderr(&self) -> String {
        for _ in 0..8 {
            let err = self.stderr_text();
            if !err.is_empty() {
                return err;
            }
            thread::sleep(Duration::from_millis(5));
        }
        self.stderr_text()
    }

    fn stderr_text(&self) -> String {
        self.stderr_buf
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .trim()
            .to_string()
    }

    fn shutdown(&mut self) {
        if self.shut {
            return;
        }
        self.shut = true;
        // Drop our stdin first. `Child::wait` only closes the handle still
        // inside `Child`, and we already took that one out.
        drop(self.stdin.take());
        if let Some(ctl) = self.parked.take() {
            self.child = ctl.take_child();
        }
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            // Reap on another thread. Waiting here deadlocks on Windows when
            // the stdio pipes are still open in the reader threads.
            thread::spawn(move || {
                let _ = child.wait();
            });
        }
        self.stdout_thread.take();
        self.stderr_thread.take();
    }
}

impl Drop for DuckSession {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn pump_stdout(pipe: impl Read, tx: std::sync::mpsc::Sender<std::io::Result<String>>) {
    let mut reader = BufReader::new(pipe);
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {
                if tx.send(Ok(line)).is_err() {
                    break;
                }
            }
            Err(e) => {
                let _ = tx.send(Err(e));
                break;
            }
        }
    }
}

fn pump_stderr(mut pipe: impl Read, buf: Arc<Mutex<String>>) {
    let mut chunk = [0u8; 4096];
    loop {
        match pipe.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                let text = String::from_utf8_lossy(&chunk[..n]);
                buf.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push_str(&text);
            }
            Err(_) => break,
        }
    }
}

fn active_job() -> Option<(JobControl, u64)> {
    ACTIVE_JOB.with(|slot| slot.borrow().clone())
}

fn job_cancelled() -> bool {
    active_job().is_some_and(|(ctl, id)| ctl.latest() != id)
}

fn marker_token() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("pvm{:x}{n:x}", std::process::id())
}

fn needs_excel(sql_lower: &str) -> bool {
    sql_lower.contains("read_xlsx") || sql_lower.contains(".xlsx")
}

fn needs_arrow(sql_lower: &str) -> bool {
    sql_lower.contains("read_arrow")
        || sql_lower.contains(".feather")
        || sql_lower.contains(".arrow")
}

/// What a statement needs before it goes to DuckDB's shell.
#[derive(Debug, PartialEq)]
struct SqlScan<'a> {
    /// The SQL without the semicolons, comments and blanks after its last token.
    body: &'a str,
    /// More than one statement.
    several: bool,
}

/// Find where `sql` really ends, by the shell's own quoting rules.
///
/// The shell reads until it meets a semicolon outside quotes and comments. SQL
/// that leaves one open would take in the marker statement too, and no answer
/// would ever come, so that is an error here.
fn scan_sql(sql: &str) -> Result<SqlScan<'_>> {
    let sql = sql.trim_start();
    let bytes = sql.as_bytes();
    let mut i = 0;
    let mut end = 0;
    let mut ended = false;
    let mut several = false;
    while i < bytes.len() {
        let start = i;
        let rest = &bytes[i..];
        let (what, close) = match bytes[i] {
            b if b.is_ascii_whitespace() => {
                i += 1;
                continue;
            }
            b';' => {
                ended = end > 0;
                i += 1;
                continue;
            }
            b'-' if rest.starts_with(b"--") => {
                i = find_from(bytes, i, b"\n").unwrap_or(bytes.len());
                continue;
            }
            b'/' if rest.starts_with(b"/*") => match find_from(bytes, i + 2, b"*/") {
                Some(at) => {
                    i = at + 2;
                    continue;
                }
                None => ("comment", None),
            },
            b'\'' => (
                "quoted text",
                quote_end(bytes, i, b'\'', is_escape_string(bytes, i)),
            ),
            b'"' => ("quoted name", quote_end(bytes, i, b'"', false)),
            b'$' => match dollar_tag(bytes, i) {
                Some(tag) => (
                    "dollar-quoted text",
                    find_from(bytes, i + tag.len(), tag).map(|at| at + tag.len()),
                ),
                None => ("", Some(i + 1)),
            },
            _ => ("", Some(i + 1)),
        };
        let Some(close) = close else {
            let line = 1 + bytes[..start].iter().filter(|b| **b == b'\n').count();
            bail!("unfinished SQL: the {what} that starts on line {line} is never closed");
        };
        several |= ended;
        i = close;
        end = close;
    }
    if end == 0 {
        bail!("empty SQL");
    }
    Ok(SqlScan {
        body: &sql[..end],
        several,
    })
}

fn find_from(bytes: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    bytes[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|at| from + at)
}

/// Index past the quote that closes the one at `start`.
fn quote_end(bytes: &[u8], start: usize, quote: u8, escapes: bool) -> Option<usize> {
    let mut i = start + 1;
    while i < bytes.len() {
        if escapes && bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == quote {
            // A doubled quote is one quote character, still inside the text.
            if bytes.get(i + 1) != Some(&quote) {
                return Some(i + 1);
            }
            i += 1;
        }
        i += 1;
    }
    None
}

/// `E'...'` takes backslash escapes. In `DATE'...'` the `E` is part of a word.
fn is_escape_string(bytes: &[u8], quote: usize) -> bool {
    quote > 0
        && matches!(bytes[quote - 1], b'e' | b'E')
        && (quote < 2 || !is_word_byte(bytes[quote - 2]))
}

/// The opening `$$` or `$tag$` at `start`. `$1`, `$name` and `a$b$c` are not.
fn dollar_tag(bytes: &[u8], start: usize) -> Option<&[u8]> {
    if start > 0 && is_word_byte(bytes[start - 1]) {
        return None;
    }
    let len = bytes[start + 1..].iter().position(|b| *b == b'$')?;
    let name = &bytes[start + 1..start + 1 + len];
    if name.first().is_some_and(u8::is_ascii_digit) || !name.iter().all(|b| is_word_byte(*b)) {
        return None;
    }
    Some(&bytes[start..start + len + 2])
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || !b.is_ascii()
}

/// True for DuckDB's `Binder Error: ...` and the like, not for a plain notice.
fn has_error_line(stderr: &str) -> bool {
    stderr.lines().any(|line| {
        line.split_once("Error:")
            .is_some_and(|(kind, _)| kind.chars().all(|c| c.is_ascii_alphabetic() || c == ' '))
    })
}

/// Text from the first `[` that opens JSON.
///
/// DuckDB 1.5 colors its startup hint and resets the color at the start of the
/// first result line (`ESC[00m[{"a":1}]`). The `[` of an escape is not JSON.
fn bracket_payload(line: &str) -> Option<&str> {
    let t = line.trim();
    let (i, _) = t
        .match_indices('[')
        .find(|(i, _)| !t[..*i].ends_with('\u{1b}'))?;
    // DuckDB 1.5.0 writes an empty result as an unclosed object.
    Some(match &t[i..] {
        "[{]" => "[]",
        payload => payload,
    })
}

/// JSON values read from text that arrives in pieces.
///
/// DuckDB sends one line per row. The scan position and state are kept between
/// pieces, so each byte is looked at once however many rows a result has.
#[derive(Default)]
struct JsonStream {
    /// Text after the last complete value.
    text: String,
    scanned: usize,
    depth: i32,
    in_str: bool,
    escape: bool,
    started: bool,
}

impl JsonStream {
    fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Add `piece`. Returns the last array or object it completes, if any.
    fn push(&mut self, piece: &str) -> Option<String> {
        self.text.push_str(piece);
        let mut last = None;
        while let Some(end) = self.value_end() {
            let rest = self.text[end..].trim_start().to_string();
            self.text.truncate(end);
            last = Some(std::mem::take(&mut self.text));
            *self = Self {
                text: rest,
                ..Self::default()
            };
        }
        last
    }

    /// Byte index just past the first complete array or object, if there is one.
    /// Otherwise the next call goes on from the end of the text.
    fn value_end(&mut self) -> Option<usize> {
        // Every byte matched here is ASCII, so none is part of a longer character.
        for (i, b) in self.text.bytes().enumerate().skip(self.scanned) {
            if self.in_str {
                if self.escape {
                    self.escape = false;
                } else if b == b'\\' {
                    self.escape = true;
                } else if b == b'"' {
                    self.in_str = false;
                }
                continue;
            }
            match b {
                b'"' => self.in_str = true,
                b'[' | b'{' => {
                    self.depth += 1;
                    self.started = true;
                }
                b']' | b'}' => {
                    self.depth -= 1;
                    if self.started && self.depth == 0 {
                        return Some(i + 1);
                    }
                }
                _ => {}
            }
        }
        self.scanned = self.text.len();
        None
    }
}

/// Text before the marker if `line` ends with it. Usually that is empty.
fn split_marker<'a>(line: &'a str, token: &str) -> Option<&'a str> {
    let (before, after) = line.rsplit_once("\"pv_marker\"")?;
    let value = after.trim_start().strip_prefix(':')?.trim_start();
    let close = value.strip_prefix('"')?.strip_prefix(token)?;
    let close = close.strip_prefix('"')?.trim_start().strip_prefix('}')?;
    if close.trim() != "]" {
        return None;
    }
    let before = before.trim_end().strip_suffix('{')?.trim_end();
    before.strip_suffix('[')
}

fn empty_result(sql: &str, elapsed_ms: u128) -> QueryResult {
    QueryResult {
        columns: vec![],
        types: vec![],
        rows: vec![],
        row_count_hint: Some(0),
        elapsed_ms,
        sql: sql.to_string(),
    }
}

/// Names and DuckDB types in DESCRIBE order. Used when a query returns no rows,
/// so JSON key order cannot be observed.
fn columns_from_describe_json(stdout: &str) -> (Vec<String>, Vec<String>) {
    let Ok(Value::Array(arr)) = parse_duckdb_json(stdout.trim()) else {
        return (vec![], vec![]);
    };
    let mut cols = Vec::new();
    let mut types = Vec::new();
    for item in arr {
        let Value::Object(map) = item else {
            continue;
        };
        let Some(Value::String(c)) = map.get("column_name") else {
            continue;
        };
        cols.push(c.clone());
        let ty = match map.get("column_type") {
            Some(Value::String(t)) => t.clone(),
            _ => String::new(),
        };
        types.push(ty);
    }
    (unique_columns(cols), types)
}

/// The process was still running at its time limit and has been killed.
#[derive(Debug)]
struct TimedOut;

impl std::fmt::Display for TimedOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("timed out")
    }
}

impl std::error::Error for TimedOut {}

/// Run `cmd` to completion, for at most `limit`.
///
/// Stdout and stderr are drained on side threads (so a large result cannot fill
/// the pipe and stall). The child is killed when the limit passes, giving
/// [`TimedOut`], or once [`JobControl::latest`] moves on from the active job.
fn spawn_output(cmd: &mut Command, limit: Duration) -> Result<Output> {
    // With no active job, a fresh control never moves on from job 0.
    let (ctl, job_id) = active_job().unwrap_or_else(|| (JobControl::new(), 0));
    if ctl.latest() != job_id {
        return Err(superseded());
    }

    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let started = Instant::now();
    let mut child = cmd.spawn()?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let stdout_thread = thread::spawn(move || read_pipe(stdout));
    let stderr_thread = thread::spawn(move || read_pipe(stderr));

    {
        let mut guard = lock_child(&ctl);
        if ctl.latest() != job_id {
            drop(guard);
            reap_cancelled(Some(child));
            return Err(superseded());
        }
        *guard = Some(child);
    }

    let status = loop {
        if ctl.latest() != job_id {
            reap_cancelled(ctl.take_child());
            return Err(superseded());
        }
        let mut guard = lock_child(&ctl);
        let Some(child) = guard.as_mut() else {
            return Err(superseded());
        };
        match child.try_wait() {
            Ok(Some(status)) => {
                *guard = None;
                break status;
            }
            Ok(None) => {
                drop(guard);
                if started.elapsed() >= limit {
                    reap_cancelled(ctl.take_child());
                    return Err(anyhow::Error::new(TimedOut));
                }
                thread::sleep(Duration::from_millis(5));
            }
            Err(e) => {
                drop(guard);
                reap_cancelled(ctl.take_child());
                return Err(e.into());
            }
        }
    };

    let stdout = join_pipe(stdout_thread);
    let stderr = join_pipe(stderr_thread);
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

fn read_pipe(pipe: Option<impl Read>) -> Vec<u8> {
    let mut buf = Vec::new();
    if let Some(mut pipe) = pipe {
        let _ = pipe.read_to_end(&mut buf);
    }
    buf
}

fn join_pipe(handle: thread::JoinHandle<Vec<u8>>) -> Vec<u8> {
    handle.join().unwrap_or_default()
}

/// Kill `child` without waiting for its pipe readers. When DuckDB is started by
/// a wrapper script, the script's own child can hold the pipes open long after
/// the script is gone. The readers end by themselves when the pipes close.
fn reap_cancelled(child: Option<Child>) {
    if let Some(mut child) = child {
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// Panics when the DuckDB CLI (`DUCKDB_BIN`, or `duckdb` on `PATH`) cannot be
/// started, so a test that needs DuckDB fails instead of passing silently.
#[cfg(test)]
pub(crate) fn require_duckdb() -> bool {
    let bin = duckdb_bin();
    if Command::new(&bin).arg("--version").output().is_err() {
        panic!(
            "DuckDB CLI `{}` could not be started; this test needs it. \
             Install duckdb or set DUCKDB_BIN.",
            bin.display()
        );
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_sql_uses_forward_slashes() {
        assert_eq!(
            path_sql(std::path::Path::new(r"C:\data\it's.parquet")),
            "'C:/data/it''s.parquet'"
        );
        assert_eq!(
            path_sql(std::path::Path::new(r"\\?\C:\data\file.parquet")),
            "'C:/data/file.parquet'"
        );
        assert_eq!(
            duckdb_path(std::path::Path::new(r"\\?\UNC\server\share\file.csv")),
            "//server/share/file.csv"
        );
    }

    #[test]
    fn excel_and_arrow_sql_ask_for_their_extensions() {
        assert!(needs_excel("read_xlsx('book.xlsx', header := true)"));
        assert!(needs_excel("select * from 'c:/data/book.xlsx'"));
        assert!(!needs_excel("read_parquet('bars.parquet')"));
        assert!(needs_arrow("read_arrow('t.feather')"));
        assert!(needs_arrow("read_arrow('t.arrows')"));
        assert!(!needs_arrow("read_parquet('bars.parquet')"));
    }

    #[test]
    fn superseded_error_is_recognized_through_context() {
        let err = anyhow::Error::new(Superseded).context("while querying");
        assert!(is_superseded(&err));
        let other = anyhow::Error::msg("parse duckdb JSON");
        assert!(!is_superseded(&other));
    }

    #[test]
    fn newer_job_cancels_running_process() {
        let ctl = JobControl::new();
        ctl.set_latest(1);
        set_active_job(Some((ctl.clone(), 1)));

        let ctl2 = ctl.clone();
        let killer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(150));
            ctl2.set_latest(2);
            ctl2.cancel_running();
        });

        let start = std::time::Instant::now();
        let mut cmd = slow_command();
        let err = spawn_output(&mut cmd, Duration::from_secs(60))
            .expect_err("slow command should be cancelled");
        assert!(is_superseded(&err), "{err:#}");
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "cancel took {:?}",
            start.elapsed()
        );
        killer.join().unwrap();
        set_active_job(None);
    }

    #[test]
    fn a_missing_duckdb_says_how_to_get_one() {
        let bin = Path::new("parqview-no-such-duckdb");
        let on_path = version_of(bin, false, VERSION_LIMIT)
            .unwrap_err()
            .to_string();
        assert!(on_path.contains("https://duckdb.org/install/"), "{on_path}");
        assert!(on_path.contains("DUCKDB_BIN"), "{on_path}");

        let from_env = version_of(bin, true, VERSION_LIMIT)
            .unwrap_err()
            .to_string();
        assert!(from_env.contains("parqview-no-such-duckdb"), "{from_env}");
        assert!(from_env.contains("correct DUCKDB_BIN"), "{from_env}");
        assert!(!on_path.contains("  ") && !from_env.contains("  "));
    }

    #[cfg(unix)]
    #[test]
    fn a_stuck_duckdb_is_given_up_on() {
        // The script waits on its own child, which keeps the pipes open after
        // the script is killed.
        let script = Script::new("#!/bin/sh\nsleep 20\ntrue");
        let start = Instant::now();
        let err = version_of(&script.0, true, Duration::from_secs(1))
            .unwrap_err()
            .to_string();
        assert!(err.contains("did not answer within 1 seconds"), "{err}");
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "gave up after {:?}",
            start.elapsed()
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_broken_duckdb_shows_what_it_printed() {
        let script = Script::new("#!/bin/sh\necho 'libfoo.so: not found' >&2\nexit 127");
        let err = version_of(&script.0, true, VERSION_LIMIT)
            .unwrap_err()
            .to_string();
        assert!(err.contains("libfoo.so: not found"), "{err}");

        // The file is there, so the message must not say the path is wrong.
        let script = Script::new("#!/no/such/interpreter");
        let err = version_of(&script.0, true, VERSION_LIMIT)
            .unwrap_err()
            .to_string();
        assert!(err.contains("could not be started"), "{err}");
    }

    /// An executable script, deleted on drop.
    #[cfg(unix)]
    struct Script(PathBuf);

    #[cfg(unix)]
    impl Script {
        /// A shell writes the file. If this process did, a test starting a
        /// process at that moment could pass on the open file, and running the
        /// script would fail with "Text file busy".
        fn new(text: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "parqview-fake-duckdb-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let written = Command::new("sh")
                .args(["-c", r#"printf '%s\n' "$1" > "$0" && chmod +x "$0""#])
                .arg(&path)
                .arg(text)
                .status()
                .unwrap();
            assert!(written.success());
            Self(path)
        }
    }

    #[cfg(unix)]
    impl Drop for Script {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    #[test]
    fn interruptible_path_reads_large_stdout() {
        require_duckdb();
        let ctl = JobControl::new();
        ctl.set_latest(7);
        set_active_job(Some((ctl, 7)));
        let mut cmd = Command::new(duckdb_bin());
        cmd.args(["-c", "SELECT repeat('x', 200000) AS s"]);
        let out = spawn_output(&mut cmd, Duration::from_secs(60)).expect("duckdb large read");
        set_active_job(None);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.stdout.len() > 100_000, "len {}", out.stdout.len());
    }

    #[test]
    fn json_text_stays_compact_until_pretty_is_asked() {
        let val: Value =
            serde_json::from_str(r#"[{"doc":"{\"b\":1,\"a\":2}","plain":"hi"}]"#).unwrap();
        let Value::Array(arr) = val else {
            panic!("expected array");
        };
        let (_, rows) = columns_and_rows(&arr).unwrap();
        let Cell::Text(doc) = &rows[0][0] else {
            panic!("{:?}", rows[0][0]);
        };
        assert!(!doc.contains('\n'), "{doc}");
        let pretty = pretty_json_text(doc);
        assert!(pretty.contains('\n'), "{pretty}");
        assert!(pretty.find("\"b\"").unwrap() < pretty.find("\"a\"").unwrap());
        assert_eq!(pretty_json_text("hi"), "hi");

        let nested: Value = serde_json::from_str(r#"[{"doc":{"b":1,"a":2}}]"#).unwrap();
        let Value::Array(arr) = nested else {
            panic!("expected array");
        };
        let (_, rows) = columns_and_rows(&arr).unwrap();
        let Cell::Text(doc) = &rows[0][0] else {
            panic!("{:?}", rows[0][0]);
        };
        assert!(!doc.contains('\n'), "{doc}");
    }

    #[test]
    fn json_chunks_keep_the_last_complete_value() {
        let mut stream = JsonStream::default();
        assert_eq!(stream.push("[{\"a\":1}]").as_deref(), Some("[{\"a\":1}]"));
        assert_eq!(stream.push("[{\"b\":2}]").as_deref(), Some("[{\"b\":2}]"));
        assert!(stream.is_empty());
        let both = stream.push("[{\"a\":1}] [{\"b\":2}]");
        assert_eq!(both.as_deref(), Some("[{\"b\":2}]"));
        assert!(stream.is_empty());

        let head = "[{\"column_name\":\"id\",\"column_type\":\"BIGINT\"},";
        let tail = "{\"column_name\":\"revenue\",\"column_type\":\"VARCHAR\"}]";
        assert_eq!(stream.push(head), None);
        assert_eq!(stream.push(tail), Some(format!("{head}{tail}")));
        assert!(stream.is_empty());
    }

    #[test]
    fn a_json_value_can_be_split_anywhere() {
        // Brackets, quotes and backslashes inside strings must not end the value,
        // even when the split falls between a backslash and what it escapes.
        let first = r#"[{"a":"]}\\"},{"b":"\"[é{","c":[1,{"d":null}]}]"#;
        let second = r#"[{"x":"日本"}]"#;
        let text = format!("{first}{second}");
        for (i, _) in text.char_indices() {
            let mut stream = JsonStream::default();
            let mut seen = Vec::new();
            for piece in [&text[..i], &text[i..]] {
                seen.extend(stream.push(piece));
            }
            assert_eq!(
                seen.last().map(String::as_str),
                Some(second),
                "split at {i}"
            );
            if i >= first.len() {
                assert_eq!(seen[0], first, "split at {i}");
            }
            assert!(stream.is_empty(), "split at {i}");
        }
        let mut stream = JsonStream::default();
        let mut seen = Vec::new();
        for c in text.chars() {
            seen.extend(stream.push(c.encode_utf8(&mut [0; 4])));
        }
        assert_eq!(seen, [first, second]);
    }

    #[test]
    fn a_long_result_is_scanned_once() {
        // One piece per row, as DuckDB sends them. Scanning from the start on
        // each piece would read about 40 GB here and take minutes.
        let rows = 50_000;
        let mut stream = JsonStream::default();
        for n in 0..rows {
            let open = if n == 0 { "[" } else { "" };
            assert_eq!(
                stream.push(&format!("{open}{{\"id\":{n},\"name\":\"row {n}\"}},")),
                None
            );
            assert_eq!(stream.scanned, stream.text.len());
        }
        let whole = stream
            .push("{\"id\":-1,\"name\":\"end\"}]")
            .expect("complete");
        let value = parse_duckdb_json(&whole).expect("valid JSON");
        assert_eq!(value.as_array().map(Vec::len), Some(rows + 1));
    }

    #[test]
    fn a_color_reset_before_the_json_is_not_part_of_it() {
        let result = "\u{1b}[00m[{\"a\":[1,2]}]\n";
        assert_eq!(bracket_payload(result), Some("[{\"a\":[1,2]}]"));
        assert_eq!(bracket_payload("[{\"a\":1}]"), Some("[{\"a\":1}]"));
        let hint = "\u{1b}[90mEnter \".help\" for usage hints.\n";
        assert_eq!(bracket_payload(hint), None);
        // A first statement with no rows puts the marker on the reset line.
        // Missing it leaves the reader waiting forever.
        let marker = "\u{1b}[00m[{\"pv_marker\":\"pvm1\"}]\n";
        assert_eq!(split_marker(marker, "pvm1").and_then(bracket_payload), None);
        assert_eq!(split_marker(marker, "pvm2"), None);
    }

    #[test]
    fn a_marker_can_follow_a_result_that_was_left_open() {
        let marker = "[{\"pv_marker\":\"pvm1\"}]\n";
        assert_eq!(split_marker(marker, "pvm1"), Some(""));
        assert_eq!(split_marker(&format!("[{marker}"), "pvm1"), Some("["));
        let text = "{\"a\":\"[{\\\"pv_marker\\\":\\\"pvm1\\\"}]\"}]\n";
        assert_eq!(split_marker(text, "pvm1"), None);
    }

    #[test]
    fn sql_ends_at_its_last_token() {
        for (sql, body, several) in [
            ("SELECT 1", "SELECT 1", false),
            (" SELECT 1 ; ;\n", "SELECT 1", false),
            ("SELECT 1 -- it's done;", "SELECT 1", false),
            ("SELECT 1; /* a;b */ -- c", "SELECT 1", false),
            ("-- a\nSELECT 1", "-- a\nSELECT 1", false),
            ("SELECT 1; SELECT 2;", "SELECT 1; SELECT 2", true),
            ("SELECT ';--' AS \"a;'\"", "SELECT ';--' AS \"a;'\"", false),
            ("SELECT 'it''s; ok'", "SELECT 'it''s; ok'", false),
            // A backslash is plain text, except in an E string.
            (r"SELECT 'C:\'", r"SELECT 'C:\'", false),
            (r"SELECT DATE'\'", r"SELECT DATE'\'", false),
            (r"SELECT E'\';' -- x", r"SELECT E'\';'", false),
            (
                "SELECT $$a;'$$, $t$b;$$c$t$;",
                "SELECT $$a;'$$, $t$b;$$c$t$",
                false,
            ),
            ("SELECT $1, a$b$c, $d", "SELECT $1, a$b$c, $d", false),
            ("SELECT 'é' AS ü", "SELECT 'é' AS ü", false),
        ] {
            assert_eq!(
                scan_sql(sql).expect(sql),
                SqlScan { body, several },
                "{sql}"
            );
        }
    }

    #[test]
    fn sql_with_an_open_quote_or_comment_is_refused() {
        for (sql, message) in [
            ("SELECT 'abc", "quoted text that starts on line 1"),
            ("SELECT 1,\n \"abc", "quoted name that starts on line 2"),
            (r"SELECT E'abc\'", "quoted text that starts on line 1"),
            (r"SELECT E'abc\", "quoted text that starts on line 1"),
            ("SELECT 1 /* abc", "comment that starts on line 1"),
            ("SELECT 1 /*/", "comment that starts on line 1"),
            ("SELECT $$abc$", "dollar-quoted text that starts on line 1"),
            (
                "SELECT $a$abc$$",
                "dollar-quoted text that starts on line 1",
            ),
            ("-- only a comment", "empty SQL"),
            (" ; ", "empty SQL"),
        ] {
            let err = scan_sql(sql).expect_err(sql).to_string();
            assert!(err.contains(message), "{sql}: {err}");
        }
    }

    #[test]
    fn only_duckdb_errors_count_as_error_lines() {
        assert!(has_error_line("Invalid Input Error: boom"));
        assert!(has_error_line("note\nBinder Error: no column"));
        assert!(!has_error_line("WARNING: 1 row has \"Error: x\""));
        assert!(!has_error_line(""));
    }

    /// Fails the test when the DuckDB CLI cannot be started.
    ///
    /// Tests that need DuckDB used to return early here, so `cargo test`
    /// reported them as passed when they had checked nothing.
    fn have_duckdb() -> bool {
        require_duckdb()
    }

    #[test]
    fn a_closing_comment_does_not_hide_the_end_of_the_sql() {
        if !have_duckdb() {
            return;
        }
        for sql in [
            "SELECT 7 AS n -- note",
            "SELECT 7 AS n; -- note;",
            "SELECT 7 AS n /* ; */",
        ] {
            let r = query_json(sql).expect(sql);
            assert_eq!(r.get(&r.rows[0], "n"), Some("7"), "{sql}");
        }
    }

    #[test]
    fn an_open_quote_is_an_error_and_the_session_goes_on() {
        if !have_duckdb() {
            return;
        }
        assert!(query_json("SELECT 'abc").is_err());
        let r = query_json("SELECT 8 AS n").expect("next query");
        assert_eq!(r.get(&r.rows[0], "n"), Some("8"));
    }

    #[test]
    fn a_value_that_fails_to_convert_is_an_error_and_the_session_goes_on() {
        if !have_duckdb() {
            return;
        }
        let err = query_json(
            "SELECT CAST(CASE WHEN i = 150000 THEN 'q' ELSE '1' END AS INT) AS n FROM range(200000) t(i)",
        )
        .expect_err("'q' is not a number");
        assert!(format!("{err:#}").contains("Conversion Error"), "{err:#}");
        let r = query_json("SELECT 9 AS n").expect("next query");
        assert_eq!(r.get(&r.rows[0], "n"), Some("9"));
    }

    #[test]
    fn an_error_in_any_statement_is_reported() {
        if !have_duckdb() {
            return;
        }
        for sql in ["SELECT 1 AS n; SELECT nope", "SELECT nope; SELECT 1 AS n"] {
            let err = query_json(sql).expect_err(sql);
            assert!(format!("{err:#}").contains("nope"), "{sql}: {err:#}");
        }
        let r = query_json("SELECT 1 AS n; SELECT 2 AS n").expect("both run");
        assert_eq!(r.get(&r.rows[0], "n"), Some("2"));
    }

    #[test]
    fn an_unclosed_empty_result_reads_as_no_rows() {
        let mut stream = JsonStream::default();
        let value = stream.push(bracket_payload("\u{1b}[00m[{]\n").unwrap());
        assert_eq!(value.as_deref(), Some("[]"));
        assert!(stream.is_empty());
    }

    #[test]
    fn overflowing_exponents_from_duckdb_1_4_are_infinities() {
        let line = r#"[{"pos":1e999,"neg":-1e999,"text":"1e999","big":1e99}]"#;
        let val = parse_duckdb_json(line).expect("1.4 infinities");
        let (_, rows) = columns_and_rows(val.as_array().unwrap()).unwrap();
        assert_eq!(rows[0][0], Cell::Number("Infinity".into()));
        assert_eq!(rows[0][1], Cell::Number("-Infinity".into()));
        assert_eq!(rows[0][2], Cell::Text("1e999".into()));
        assert_eq!(rows[0][3], Cell::Number("1e+99".into()));
    }

    #[test]
    fn wide_numbers_keep_every_digit() {
        // DuckDB 1.4 writes DECIMAL and HUGEINT as bare JSON numbers.
        let line = r#"[{"d":12345678901234567890.123456789,"h":170141183460469231731687303715884105727,"p":6.40}]"#;
        let val = parse_duckdb_json(line).expect("wide numbers");
        let (_, rows) = columns_and_rows(val.as_array().unwrap()).unwrap();
        assert_eq!(rows[0][0].as_str(), Some("12345678901234567890.123456789"));
        assert_eq!(
            rows[0][1].as_str(),
            Some("170141183460469231731687303715884105727")
        );
        assert_eq!(rows[0][2].as_str(), Some("6.40"));
    }

    #[test]
    fn a_dead_session_repeats_what_duckdb_said() {
        let silent = anyhow::Error::new(SessionDied(String::new()));
        assert_eq!(silent.to_string(), "duckdb session exited");
        let spoke = anyhow::Error::new(SessionDied("unknown option: -json".into()));
        assert_eq!(
            spoke.to_string(),
            "duckdb session exited: unknown option: -json"
        );
        assert!(is_session_died(&spoke.context("preview")));
    }

    #[test]
    fn session_args_skip_the_init_file_on_every_version() {
        assert!(session_args(false).contains(&"-no-init"));
        let older = session_args(true);
        assert!(!older.contains(&"-no-init"), "{older:?}");
        assert!(older.contains(&"-init"), "{older:?}");
    }

    #[test]
    fn session_keeps_a_view_across_queries() {
        require_duckdb();
        let name = format!("pv_probe_{}", std::process::id());
        query_json(&format!("CREATE OR REPLACE VIEW {name} AS SELECT 42 AS n"))
            .expect("create view");
        let r = query_json(&format!("SELECT n FROM {name}")).expect("select view");
        assert_eq!(r.get(&r.rows[0], "n"), Some("42"));
        let err = query_json("not sql").expect_err("bad sql");
        assert!(!is_superseded(&err), "{err:#}");
        let r = query_json("SELECT 5 AS n").expect("session survived the error");
        assert_eq!(r.get(&r.rows[0], "n"), Some("5"));
        let r = query_json("SELECT 1 AS a; SELECT 2 AS b").expect("last statement");
        assert_eq!(r.columns, ["b"]);
        assert_eq!(r.get(&r.rows[0], "b"), Some("2"));
    }

    #[test]
    fn data_view_is_restored_after_restart() {
        require_duckdb();
        register_data("(SELECT 9 AS n)").expect("register");
        drop_session();
        let r = query_json("SELECT n FROM data").expect("restored view");
        assert_eq!(r.get(&r.rows[0], "n"), Some("9"));
    }

    #[test]
    fn session_restarts_after_the_process_dies() {
        require_duckdb();
        let name = format!("pv_dead_{}", std::process::id());
        query_json(&format!("CREATE OR REPLACE VIEW {name} AS SELECT 1 AS n")).expect("create");
        drop_session();
        let missing = query_json(&format!("SELECT * FROM {name}"));
        assert!(missing.is_err(), "a new process must not keep the view");
        let r = query_json("SELECT 6 AS n").expect("restarted session");
        assert_eq!(r.get(&r.rows[0], "n"), Some("6"));
    }

    #[test]
    fn session_query_can_be_cancelled() {
        require_duckdb();
        query_json("SELECT 1").expect("warm session");
        let ctl = JobControl::new();
        ctl.set_latest(1);
        set_active_job(Some((ctl.clone(), 1)));
        let ctl2 = ctl.clone();
        let killer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(200));
            ctl2.set_latest(2);
            ctl2.cancel_running();
        });
        let start = std::time::Instant::now();
        let err = query_json("SELECT sum(random()) FROM range(30000000)")
            .expect_err("long query should be cancelled");
        assert!(is_superseded(&err), "{err:#}");
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "cancel took {:?}",
            start.elapsed()
        );
        killer.join().unwrap();
        set_active_job(None);
        let r = query_json("SELECT 7 AS n").expect("session restarts after cancel");
        assert_eq!(r.get(&r.rows[0], "n"), Some("7"));
    }

    #[test]
    fn duckdb_nan_and_infinity_stay_numbers_and_quoted_nan_stays_text() {
        let line = r#"[{"timestamp_ns":"2004-01-23 14:35:00","open":0.794643,"high":0.8025,"sma20":NaN,"wma20":NaN,"note":"NaN","label":"NaN is text","pos":Infinity,"neg":-Infinity,"pool":"InfinityPool"}]"#;
        let val = parse_duckdb_json(line).expect("non-finite JSON");
        let Value::Array(arr) = val else {
            panic!("expected array");
        };
        let (columns, rows) = columns_and_rows(&arr).unwrap();
        let types = infer_types(&columns, &rows);
        let result = QueryResult {
            columns,
            types,
            rows,
            ..Default::default()
        };
        let row = &result.rows[0];
        assert_eq!(result.get(row, "open"), Some("0.794643"));
        assert_eq!(result.get(row, "sma20"), Some("NaN"));
        assert_eq!(result.get(row, "wma20"), Some("NaN"));
        assert_eq!(result.get(row, "note"), Some("NaN"));
        assert_eq!(result.get(row, "label"), Some("NaN is text"));
        assert_eq!(result.get(row, "pos"), Some("Infinity"));
        assert_eq!(result.get(row, "neg"), Some("-Infinity"));
        assert_eq!(result.get(row, "pool"), Some("InfinityPool"));
        assert_eq!(
            result.cell(row, "sma20").cloned(),
            Some(Cell::Number("NaN".into()))
        );
        assert_eq!(
            result.cell(row, "note").cloned(),
            Some(Cell::Text("NaN".into()))
        );
        assert_eq!(
            result.cell(row, "pos").cloned(),
            Some(Cell::Number("Infinity".into()))
        );
        assert_eq!(
            result.cell(row, "neg").cloned(),
            Some(Cell::Number("-Infinity".into()))
        );
        let sma = result.columns.iter().position(|c| c == "sma20").unwrap();
        let note = result.columns.iter().position(|c| c == "note").unwrap();
        assert!(result.column_is_numeric(sma));
        assert!(!result.column_is_numeric(note));
        assert_eq!(result.types[sma], "DOUBLE");
        assert_eq!(result.types[note], "VARCHAR");
    }

    #[test]
    fn json_object_keeps_key_order_and_nulls() {
        let val: Value =
            serde_json::from_str(r#"[{"b":2,"a":1,"z":null,"empty":"","flag":true}]"#).unwrap();
        let Value::Array(arr) = val else {
            panic!("expected array");
        };
        let (columns, rows) = columns_and_rows(&arr).unwrap();
        let types = infer_types(&columns, &rows);
        assert_eq!(columns, ["b", "a", "z", "empty", "flag"]);
        assert_eq!(rows[0][0], Cell::Number("2".into()));
        assert_eq!(rows[0][1], Cell::Number("1".into()));
        assert_eq!(rows[0][2], Cell::Null);
        assert_eq!(rows[0][3], Cell::Text(String::new()));
        assert_eq!(rows[0][4], Cell::Bool(true));
        assert_eq!(types[0], "DOUBLE");
        assert_eq!(types[1], "DOUBLE");
        assert_eq!(types[2], "");
        assert_eq!(types[3], "VARCHAR");
        assert_eq!(types[4], "BOOLEAN");
    }

    #[test]
    fn tsv_writes_null_as_an_empty_field() {
        let r = QueryResult {
            columns: vec!["a".into(), "b".into()],
            types: vec!["VARCHAR".into(), "VARCHAR".into()],
            rows: vec![vec![Cell::Null, Cell::Text(String::new())]],
            ..Default::default()
        };
        assert_eq!(r.to_tsv(), "a\tb\n\t\n");
        assert_eq!(r.get(&r.rows[0], "a"), None);
        assert_eq!(r.get(&r.rows[0], "b"), Some(""));
    }

    #[test]
    fn column_is_numeric_prefers_declared_type() {
        let r = QueryResult {
            columns: vec![
                "n".into(),
                "s".into(),
                "inferred".into(),
                "text".into(),
                "empty".into(),
            ],
            types: vec![
                "INTEGER".into(),
                "VARCHAR".into(),
                String::new(),
                String::new(),
                "DOUBLE".into(),
            ],
            rows: vec![
                vec![
                    Cell::Number("1".into()),
                    Cell::Text("a".into()),
                    Cell::Number("2".into()),
                    Cell::Text("x".into()),
                    Cell::Null,
                ],
                vec![
                    Cell::Null,
                    Cell::Number("9".into()),
                    Cell::Null,
                    Cell::Number("3".into()),
                    Cell::Null,
                ],
            ],
            ..Default::default()
        };
        assert!(r.column_is_numeric(0));
        assert!(!r.column_is_numeric(1));
        assert!(r.column_is_numeric(2));
        assert!(!r.column_is_numeric(3));
        assert!(r.column_is_numeric(4));
        assert!(!r.column_is_numeric(99));
    }

    #[test]
    fn empty_result_keeps_describe_order_and_types() {
        require_duckdb();
        let r = query_json("SELECT 1 AS b, 'x' AS a LIMIT 0").expect("query");
        assert_eq!(r.columns, ["b", "a"]);
        assert!(r.rows.is_empty());
        let ended = query_json("SELECT 1 AS b, 'x' AS a LIMIT 0; -- none").expect("query");
        assert_eq!(ended.columns, r.columns);
        assert!(
            r.types[0].to_ascii_lowercase().contains("int"),
            "b type {}",
            r.types[0]
        );
        assert!(
            r.types[1].to_ascii_uppercase().contains("VARCHAR"),
            "a type {}",
            r.types[1]
        );
    }

    #[test]
    fn columns_that_share_a_name_keep_their_own_values() {
        let line = r#"[{"id":1,"name":"a","id":null},{"id":2,"name":"b","id":7}]"#;
        let val = parse_duckdb_json(line).expect("repeated keys");
        let (columns, rows) = columns_and_rows(val.as_array().unwrap()).unwrap();
        assert_eq!(columns, ["id", "name", "id_1"]);
        assert_eq!(rows[0][0], Cell::Number("1".into()));
        assert_eq!(rows[0][2], Cell::Null);
        assert_eq!(rows[1][0], Cell::Number("2".into()));
        assert_eq!(rows[1][2], Cell::Number("7".into()));

        // An empty result takes its names from DESCRIBE instead.
        let line = r#"[{"column_name":"id","column_type":"INTEGER"},{"column_name":"id","column_type":"BIGINT"}]"#;
        let (columns, types) = columns_from_describe_json(line);
        assert_eq!(columns, ["id", "id_1"]);
        assert_eq!(types, ["INTEGER", "BIGINT"]);
    }

    #[test]
    fn a_row_with_other_columns_is_an_error_not_a_shifted_row() {
        assert!(parse_duckdb_json(r#"[{"a":1,"b":2},{"a":1}]"#).is_err());
        assert!(parse_duckdb_json(r#"[{"a":1},{"a":1,"b":2}]"#).is_err());
        assert!(parse_duckdb_json(r#"[{"a":1}] x"#).is_err());
        assert_eq!(parse_duckdb_json("[]").unwrap(), Value::Array(vec![]));
    }

    #[test]
    fn repeated_columns_are_named_as_duckdb_names_them() {
        // Pairs observed from `SELECT * FROM (SELECT 1 AS id, 2 AS id, …)` on
        // DuckDB 1.4.3, 1.5.6 and 2.0.1.
        let cases: [(&[&str], &[&str]); 5] = [
            (&["id", "id", "id", "ID"], &["id", "id_1", "id_2", "ID_3"]),
            (&["id_1", "id", "id", "id"], &["id_1", "id", "id_2", "id_3"]),
            (
                &["id", "id", "id_1", "id_1"],
                &["id", "id_1", "id_1_1", "id_1_2"],
            ),
            (
                &["id", "id_1", "id", "id_1", "id_1_1"],
                &["id", "id_1", "id_2", "id_1_1", "id_1_1_1"],
            ),
            (&["É", "é"], &["É", "é"]),
        ];
        for (given, expected) in cases {
            let given = given.iter().map(|s| s.to_string()).collect();
            assert_eq!(unique_columns(given), expected);
        }
    }

    #[test]
    fn a_left_join_shows_both_keys_under_names_a_sort_can_use() {
        require_duckdb();
        let join = "SELECT a.id, b.id FROM (VALUES (1), (2)) a(id) \
                    LEFT JOIN (VALUES (2)) b(id) ON a.id = b.id";
        let r = query_json(&format!("{join} ORDER BY a.id")).expect("join");
        assert_eq!(r.columns, ["id", "id_1"]);
        assert_eq!(r.rows[0], [Cell::Number("1".into()), Cell::Null]);
        assert_eq!(
            r.rows[1],
            [Cell::Number("2".into()), Cell::Number("2".into())]
        );

        // What clicking the second header runs.
        let sorted = query_json(&format!(
            "SELECT * FROM ({join}) ORDER BY \"id_1\" DESC NULLS LAST"
        ))
        .expect("sort by the second key");
        assert_eq!(sorted.columns, r.columns);
        assert_eq!(sorted.rows[0], r.rows[1]);
    }

    #[test]
    fn nested_nonfinite_numbers_are_shown_as_duckdb_writes_them() {
        let line = r#"[{"list":[NaN,Infinity,-Infinity,1e999,-1e999,1.25,null],"obj":{"inner":[[NaN],{"x":-Infinity}],"text":["NaN","Infinity","-Infinity","\\u0001NaN"],"\u0001NaN":NaN},"empty":[],"key":{"\u0001Infinity":"plain"}}]"#;
        let val = parse_duckdb_json(line).unwrap();
        let (columns, rows) = columns_and_rows(val.as_array().unwrap()).unwrap();
        let result = QueryResult {
            columns,
            rows,
            ..Default::default()
        };
        let row = &result.rows[0];
        assert_eq!(
            result.get(row, "list"),
            Some("[NaN,Infinity,-Infinity,Infinity,-Infinity,1.25,null]")
        );
        assert_eq!(
            result.get(row, "obj"),
            Some(
                r#"{"inner":[[NaN],{"x":-Infinity}],"text":["NaN","Infinity","-Infinity","\\u0001NaN"],"\u0001NaN":NaN}"#
            )
        );
        assert_eq!(result.get(row, "empty"), Some("[]"));
        assert_eq!(
            result.get(row, "key"),
            Some(r#"{"\u0001Infinity":"plain"}"#)
        );

        let pretty = pretty_json_text(result.get(row, "obj").unwrap());
        assert!(pretty.contains('\n'), "{pretty}");
        assert!(pretty.contains("\"x\": -Infinity"), "{pretty}");
        assert!(pretty.contains(r#""NaN""#), "{pretty}");
        assert_eq!(pretty_json_text("[NaN, broken]"), "[NaN, broken]");
    }

    #[test]
    fn duckdb_nested_nonfinite_values_are_readable() {
        require_duckdb();
        let r = query_json(
            "SELECT ['NaN'::DOUBLE, 'Infinity'::DOUBLE, '-Infinity'::DOUBLE] AS items, \
             {'inner': ['NaN'::FLOAT]} AS details, \
             MAP {'reading': 'Infinity'::DOUBLE} AS lookup, \
             ['NaN'::DOUBLE, 2.0]::DOUBLE[2] AS fixed, \
             to_json(['-Infinity'::DOUBLE]) AS js, \
             ['NaN', 'Infinity'] AS text_items, \
             'NaN'::DOUBLE AS scalar",
        )
        .expect("nested non-finite doubles");
        let row = &r.rows[0];
        assert_eq!(r.get(row, "items"), Some("[NaN,Infinity,-Infinity]"));
        assert_eq!(r.get(row, "details"), Some(r#"{"inner":[NaN]}"#));
        assert_eq!(r.get(row, "lookup"), Some(r#"{"reading":Infinity}"#));
        assert_eq!(r.get(row, "fixed"), Some("[NaN,2.0]"));
        assert_eq!(r.get(row, "js"), Some("[-Infinity]"));
        assert_eq!(r.get(row, "text_items"), Some(r#"["NaN","Infinity"]"#));
        assert_eq!(r.get(row, "scalar"), Some("NaN"));
    }

    #[test]
    fn text_that_matches_nonfinite_markers_stays_text() {
        require_duckdb();
        let r = query_json(
            "SELECT chr(1) || 'NaN' AS text, \
             [chr(1) || 'NaN', chr(1) || chr(1) || 'Infinity', chr(1) || 'other'] AS items, \
             MAP { chr(1) || 'NaN': chr(1) || '-Infinity' } AS lookup, \
             'NaN'::DOUBLE AS number \
             UNION ALL \
             SELECT chr(1) || 'Infinity', [chr(1) || 'NaN'], MAP { chr(1) || 'NaN': 'x' }, 2.0",
        )
        .expect("control characters and non-finite numbers");
        assert_eq!(r.rows[0][0], Cell::Text("\u{1}NaN".into()));
        assert_eq!(
            r.rows[0][1],
            Cell::Text(r#"["\u0001NaN","\u0001\u0001Infinity","\u0001other"]"#.into())
        );
        assert_eq!(
            r.rows[0][2],
            Cell::Text(r#"{"\u0001NaN":"\u0001-Infinity"}"#.into())
        );
        assert_eq!(r.rows[0][3], Cell::Number("NaN".into()));
        assert_eq!(r.rows[1][0], Cell::Text("\u{1}Infinity".into()));

        let plain = query_json("SELECT chr(1) || 'NaN' AS text, [chr(1) || 'Infinity'] AS items")
            .expect("control characters without non-finite numbers");
        assert_eq!(plain.rows[0][0], Cell::Text("\u{1}NaN".into()));
        assert_eq!(plain.rows[0][1], Cell::Text(r#"["\u0001Infinity"]"#.into()));

        let pretty = pretty_json_text(r#"{"x":NaN,"text":"\u0001NaN","key":1e999}"#);
        assert!(pretty.contains("\"x\": NaN"), "{pretty}");
        assert!(pretty.contains(r#""text": "\u0001NaN""#), "{pretty}");
        assert!(pretty.contains(r#""key": 1e+999"#), "{pretty}");
    }

    #[test]
    fn duckdb_json_mode_nan_round_trips() {
        require_duckdb();
        let r = query_json(
            "SELECT 'NaN'::DOUBLE AS nan, 'Infinity'::DOUBLE AS pos, '-Infinity'::DOUBLE AS neg, 1.25::DOUBLE AS ok, 'NaN' AS text",
        )
        .expect("non-finite doubles");
        let row = &r.rows[0];
        assert_eq!(
            r.cell(row, "nan").cloned(),
            Some(Cell::Number("NaN".into()))
        );
        assert_eq!(
            r.cell(row, "pos").cloned(),
            Some(Cell::Number("Infinity".into()))
        );
        assert_eq!(
            r.cell(row, "neg").cloned(),
            Some(Cell::Number("-Infinity".into()))
        );
        assert_eq!(r.get(row, "ok"), Some("1.25"));
        assert_eq!(r.cell(row, "text").cloned(), Some(Cell::Text("NaN".into())));
        let nan = r.columns.iter().position(|c| c == "nan").unwrap();
        assert!(r.column_is_numeric(nan));
    }

    #[test]
    fn aapl_5m_preview_parses_nan_indicators() {
        let path = std::path::Path::new(
            r"F:\quantsys_lake\gold\bars\symbol=AAPL\timeframe=5m\obt.parquet",
        );
        if !path.is_file() {
            return;
        }
        require_duckdb();
        let sql = format!("SELECT * FROM {} LIMIT 100", path_sql(path));
        let r = query_json(&sql).expect("AAPL 5m preview");
        assert_eq!(r.rows.len(), 100, "rows {}", r.rows.len());
        let row = &r.rows[0];
        let open = r.get(row, "open").expect("open");
        assert!(open.parse::<f64>().is_ok(), "{open}");
        assert_eq!(
            r.cell(row, "sma20").cloned(),
            Some(Cell::Number("NaN".into()))
        );
        let sma = r.columns.iter().position(|c| c == "sma20").unwrap();
        assert!(
            r.column_is_numeric(sma),
            "sma20 type {:?}",
            r.types.get(sma)
        );
    }

    fn slow_command() -> Command {
        let mut cmd = if cfg!(windows) {
            let mut c = Command::new("ping");
            c.args(["-n", "6", "127.0.0.1"]);
            c
        } else {
            let mut c = Command::new("sleep");
            c.arg("5");
            c
        };
        cmd.stdout(Stdio::null()).stderr(Stdio::null());
        cmd
    }
}
