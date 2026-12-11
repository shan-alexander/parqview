//! Thin DuckDB CLI backend — uses system `duckdb` (no native lib link / no SSL UI).

use std::cell::RefCell;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde_json::Value;

use crate::describe::relation_sql;

#[derive(Debug, Clone, Default)]
pub struct QueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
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

fn lock_child(ctl: &JobControl) -> std::sync::MutexGuard<'_, Option<std::process::Child>> {
    ctl.child.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn duckdb_bin() -> PathBuf {
    std::env::var_os("DUCKDB_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("duckdb"))
}

pub fn check_duckdb_version() -> Result<String> {
    let mut cmd = Command::new(duckdb_bin());
    cmd.arg("--version");
    let out = run_duckdb(
        cmd,
        format!("failed to spawn duckdb ({})", duckdb_bin().display()),
    )?;
    if !out.status.success() {
        bail!("duckdb --version failed with status {}", out.status);
    }
    let ver = String::from_utf8_lossy(&out.stdout).trim().to_string();
    Ok(ver)
}

/// Run SQL; expect JSON array of objects (duckdb -json).
pub fn query_json(sql: &str) -> Result<QueryResult> {
    let start = std::time::Instant::now();
    let mut cmd = Command::new(duckdb_bin());
    cmd.args(["-json", "-c", sql]);
    let out = run_duckdb(
        cmd,
        format!(
            "failed to spawn duckdb ({}). Is duckdb on PATH?",
            duckdb_bin().display()
        ),
    )?;

    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();

    if !out.status.success() {
        let msg = if !stderr.is_empty() {
            stderr
        } else if !stdout.is_empty() {
            stdout
        } else {
            format!("duckdb exited {}", out.status)
        };
        bail!("{msg}");
    }

    if stdout.is_empty() {
        let cols = describe_sql_columns(sql);
        return Ok(QueryResult {
            columns: cols,
            rows: vec![],
            row_count_hint: Some(0),
            elapsed_ms: start.elapsed().as_millis(),
            sql: sql.to_string(),
        });
    }

    let val: Value =
        serde_json::from_str(&stdout).with_context(|| format!("parse duckdb JSON:\n{stdout}"))?;

    let arr = match val {
        Value::Array(a) => a,
        other => bail!("expected JSON array from duckdb, got {other}"),
    };

    if arr.is_empty() {
        let cols = describe_sql_columns(sql);
        return Ok(QueryResult {
            columns: cols,
            rows: vec![],
            row_count_hint: Some(0),
            elapsed_ms: start.elapsed().as_millis(),
            sql: sql.to_string(),
        });
    }

    let mut columns: Vec<String> = Vec::new();
    if let Value::Object(map) = &arr[0] {
        columns = map.keys().cloned().collect();
    }

    let mut rows = Vec::with_capacity(arr.len());
    for item in &arr {
        let Value::Object(map) = item else {
            bail!("expected object rows in JSON array");
        };
        let mut row = Vec::with_capacity(columns.len());
        for c in &columns {
            let cell = map.get(c).map(json_cell).unwrap_or_default();
            row.push(pretty_cell(&cell));
        }
        rows.push(row);
    }

    let n = rows.len() as u64;
    Ok(QueryResult {
        columns,
        rows,
        row_count_hint: Some(n),
        elapsed_ms: start.elapsed().as_millis(),
        sql: sql.to_string(),
    })
}

fn json_cell(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

/// Pretty-print JSON object/array strings; leave other cells unchanged.
fn pretty_cell(s: &str) -> String {
    let t = s.trim();
    if (t.starts_with('{') && t.ends_with('}')) || (t.starts_with('[') && t.ends_with(']')) {
        if let Ok(v) = serde_json::from_str::<Value>(t) {
            if let Ok(pretty) = serde_json::to_string_pretty(&v) {
                return pretty;
            }
        }
    }
    s.to_string()
}

pub fn preview_file(path: &Path, limit: u64) -> Result<QueryResult> {
    let rel = relation_sql(path);
    let sql = format!("SELECT * FROM {rel} LIMIT {limit}");
    query_json(&sql)
}

pub fn describe_file(path: &Path) -> Result<QueryResult> {
    let rel = relation_sql(path);
    let sql = format!("SELECT column_name, column_type FROM (DESCRIBE SELECT * FROM {rel})");
    query_json(&sql)
}

pub fn count_file(path: &Path) -> Result<u64> {
    let rel = relation_sql(path);
    let sql = format!("SELECT count(*)::BIGINT AS n FROM {rel}");
    let r = query_json(&sql)?;
    let n = r
        .rows
        .first()
        .and_then(|row| row.first())
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    Ok(n)
}

/// Quote a filesystem path for DuckDB string literal.
pub fn path_sql(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\'', "''");
    format!("'{s}'")
}

pub fn default_sql_for(path: &Path) -> String {
    format!("SELECT * FROM {} LIMIT 100", relation_sql(path))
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
                .map(|c| c.replace(['\t', '\n', '\r'], " "))
                .collect();
            out.push_str(&line.join("\t"));
            out.push('\n');
        }
        out
    }

    /// Look up a cell by column name (stable across DuckDB JSON key ordering).
    pub fn get<'a>(&self, row: &'a [String], col: &str) -> Option<&'a str> {
        let i = self.columns.iter().position(|c| c == col)?;
        row.get(i).map(|s| s.as_str())
    }

    pub fn get_u64(&self, row: &[String], col: &str) -> Option<u64> {
        self.get(row, col)?.parse().ok()
    }
}

fn describe_sql_columns(sql: &str) -> Vec<String> {
    let desc_sql = format!("SELECT column_name FROM (DESCRIBE ({sql}))");
    let mut cmd = Command::new(duckdb_bin());
    cmd.args(["-json", "-c", &desc_sql]);
    let Ok(out) = run_duckdb(cmd, "describe columns".into()) else {
        return vec![];
    };
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if stdout.is_empty() {
        return vec![];
    }
    let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(&stdout) else {
        return vec![];
    };
    let mut cols = Vec::new();
    for item in arr {
        if let Value::Object(map) = item {
            if let Some(Value::String(c)) = map.get("column_name") {
                cols.push(c.clone());
            }
        }
    }
    cols
}

fn run_duckdb(mut cmd: Command, context: String) -> Result<Output> {
    match spawn_output(&mut cmd) {
        Err(e) if is_superseded(&e) => Err(e),
        other => other.with_context(|| context),
    }
}

/// Run `cmd` to completion.
///
/// With no active job this is `Command::output`. With an active job, stdout and
/// stderr are drained on side threads (so a large result cannot fill the pipe
/// and stall) and the child is killed once [`JobControl::latest`] moves on.
fn spawn_output(cmd: &mut Command) -> Result<Output> {
    let active = ACTIVE_JOB.with(|slot| slot.borrow().clone());
    let Some((ctl, job_id)) = active else {
        return Ok(cmd.output()?);
    };
    if ctl.latest() != job_id {
        return Err(superseded());
    }

    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn()?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let stdout_thread = thread::spawn(move || read_pipe(stdout));
    let stderr_thread = thread::spawn(move || read_pipe(stderr));

    {
        let mut guard = lock_child(&ctl);
        if ctl.latest() != job_id {
            drop(guard);
            reap_cancelled(Some(child), stdout_thread, stderr_thread);
            return Err(superseded());
        }
        *guard = Some(child);
    }

    let status = loop {
        if ctl.latest() != job_id {
            let child = lock_child(&ctl).take();
            reap_cancelled(child, stdout_thread, stderr_thread);
            return Err(superseded());
        }
        let mut guard = lock_child(&ctl);
        let Some(child) = guard.as_mut() else {
            drop(guard);
            reap_cancelled(None, stdout_thread, stderr_thread);
            return Err(superseded());
        };
        match child.try_wait() {
            Ok(Some(_)) => {
                let mut child = guard.take().unwrap();
                drop(guard);
                break child.wait()?;
            }
            Ok(None) => {
                drop(guard);
                thread::sleep(Duration::from_millis(5));
            }
            Err(e) => {
                drop(guard);
                let child = lock_child(&ctl).take();
                reap_cancelled(child, stdout_thread, stderr_thread);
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

fn reap_cancelled(
    child: Option<std::process::Child>,
    stdout_thread: thread::JoinHandle<Vec<u8>>,
    stderr_thread: thread::JoinHandle<Vec<u8>>,
) {
    if let Some(mut child) = child {
        let _ = child.kill();
        let _ = child.wait();
    }
    let _ = stdout_thread.join();
    let _ = stderr_thread.join();
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let err = spawn_output(&mut cmd).expect_err("slow command should be cancelled");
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
    fn interruptible_path_reads_large_stdout() {
        let probe = Command::new(duckdb_bin()).arg("--version").output();
        if probe.is_err() {
            return;
        }
        let ctl = JobControl::new();
        ctl.set_latest(7);
        set_active_job(Some((ctl, 7)));
        let mut cmd = Command::new(duckdb_bin());
        cmd.args(["-c", "SELECT repeat('x', 200000) AS s"]);
        let out = spawn_output(&mut cmd).expect("duckdb large read");
        set_active_job(None);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.stdout.len() > 100_000, "len {}", out.stdout.len());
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
