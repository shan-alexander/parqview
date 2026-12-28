//! Open / query / describe work, and the thread that runs it.
//!
//! The UI submits a job and keeps painting. The worker thread calls the
//! same functions the UI used to call inline. That thread keeps one DuckDB
//! process; a newer job kills it, and the next call starts it again.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread;

use crate::book;
use crate::derive::{self, DerivedCol};
use crate::describe;
use crate::duck::{self, JobControl, QueryResult};
use crate::tree::FolderTree;

#[derive(Debug)]
pub enum JobKind {
    Open {
        path: PathBuf,
        preview_limit: u64,
        derive_columns: bool,
        sheet: Option<String>,
    },
    Sql {
        sql: String,
    },
    Describe {
        path: PathBuf,
        derive_columns: bool,
        sheet: Option<String>,
    },
}

struct Job {
    id: u64,
    kind: JobKind,
}

#[derive(Debug)]
pub enum JobOutput {
    Open(OpenOutcome),
    Sql(Result<QueryResult, String>),
    Describe(Result<(QueryResult, String), String>),
}

pub enum JobEvent {
    /// The DuckDB version, or why DuckDB cannot be used. Sent at startup, and
    /// again before a job for as long as DuckDB has not worked.
    Version(Result<String, String>),
    Done {
        id: u64,
        output: JobOutput,
    },
}

/// Owns the DuckDB worker. Drop cancels the process it is running.
pub struct Runtime {
    tx: Sender<Job>,
    rx: Receiver<JobEvent>,
    control: JobControl,
    next_id: u64,
}

impl Runtime {
    pub fn spawn() -> Self {
        let (job_tx, job_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        let control = JobControl::new();
        let worker_control = control.clone();
        thread::Builder::new()
            .name("parqview-duck".into())
            .spawn(move || {
                worker_loop(job_rx, event_tx, worker_control, duck::check_duckdb_version)
            })
            .expect("spawn duckdb worker");
        Self {
            tx: job_tx,
            rx: event_rx,
            control,
            next_id: 1,
        }
    }

    /// Cancel the running job and discard its result. No replacement is queued.
    pub fn cancel(&mut self) {
        let id = self.next_id;
        self.next_id += 1;
        self.control.set_latest(id);
        self.control.cancel_running();
    }

    /// Queue `kind`, cancelling whatever is running. Returns `(job id, status label)`.
    pub fn submit(&mut self, kind: JobKind) -> (u64, String) {
        let id = self.next_id;
        self.next_id += 1;
        let label = job_label(&kind);
        self.control.set_latest(id);
        self.control.cancel_running();
        let _ = self.tx.send(Job { id, kind });
        (id, label)
    }

    pub fn try_recv(&self) -> Result<JobEvent, TryRecvError> {
        self.rx.try_recv()
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        self.control.set_latest(u64::MAX);
        self.control.cancel_running();
    }
}

fn job_label(kind: &JobKind) -> String {
    match kind {
        JobKind::Open { path, .. } => format!(
            "Opening {}",
            path.file_name().and_then(|s| s.to_str()).unwrap_or("file")
        ),
        JobKind::Sql { .. } => "Running query…".into(),
        JobKind::Describe { .. } => "Running describe…".into(),
    }
}

/// `check` is [`duck::check_duckdb_version`], or a stand-in from a test.
///
/// Until it succeeds, it runs again before each job, so installing DuckDB is
/// enough to go on without a restart.
fn worker_loop(
    rx: Receiver<Job>,
    tx: Sender<JobEvent>,
    ctl: JobControl,
    check: impl Fn() -> anyhow::Result<String>,
) {
    // The startup check is job 0: the first real job, or quitting, cancels it.
    duck::set_active_job(Some((ctl.clone(), 0)));
    let first_check = check();
    duck::set_active_job(None);
    let mut duckdb_works = first_check.is_ok();
    if !matches!(&first_check, Err(e) if duck::is_superseded(e))
        && tx.send(version_event(&first_check)).is_err()
    {
        return;
    }

    while let Ok(first) = rx.recv() {
        let job = coalesce(first, &rx);
        if job.id != ctl.latest() {
            continue;
        }
        let relation = duck::data_relation();
        let id = job.id;
        duck::set_active_job(Some((ctl.clone(), id)));
        let mut problem = None;
        if !duckdb_works {
            let checked = check();
            if id != ctl.latest() {
                duck::set_active_job(None);
                continue;
            }
            if tx.send(version_event(&checked)).is_err() {
                break;
            }
            duckdb_works = checked.is_ok();
            problem = checked.err();
        }
        let output = match problem {
            None => execute(job.kind),
            Some(e) => refuse(job.kind, format!("{e:#}")),
        };
        duck::set_active_job(None);
        if id != ctl.latest() || output_is_superseded(&output) {
            // The window still shows the previous file, so `data` must too.
            duck::restore_data(relation);
            continue;
        }
        if tx.send(JobEvent::Done { id, output }).is_err() {
            break;
        }
    }
}

fn version_event(checked: &anyhow::Result<String>) -> JobEvent {
    JobEvent::Version(match checked {
        Ok(version) => Ok(version.clone()),
        Err(e) => Err(format!("{e:#}")),
    })
}

/// The failure of a job that never ran.
fn refuse(kind: JobKind, message: String) -> JobOutput {
    match kind {
        JobKind::Open { .. } => JobOutput::Open(OpenOutcome::Rejected { message }),
        JobKind::Sql { .. } => JobOutput::Sql(Err(message)),
        JobKind::Describe { .. } => JobOutput::Describe(Err(message)),
    }
}

fn coalesce(mut job: Job, rx: &Receiver<Job>) -> Job {
    loop {
        match rx.try_recv() {
            Ok(newer) => job = newer,
            Err(_) => return job,
        }
    }
}

fn execute(kind: JobKind) -> JobOutput {
    match kind {
        JobKind::Open {
            path,
            preview_limit,
            derive_columns,
            sheet,
        } => JobOutput::Open(open_file(path, preview_limit, derive_columns, sheet)),
        JobKind::Sql { sql } => JobOutput::Sql(run_sql(&sql)),
        JobKind::Describe {
            path,
            derive_columns,
            sheet,
        } => JobOutput::Describe(run_describe(&path, derive_columns, sheet.as_deref())),
    }
}

fn output_is_superseded(output: &JobOutput) -> bool {
    let text = match output {
        JobOutput::Open(OpenOutcome::Rejected { message }) => message.as_str(),
        JobOutput::Open(OpenOutcome::Loaded(loaded)) => loaded.error.as_deref().unwrap_or(""),
        JobOutput::Sql(Err(message)) | JobOutput::Describe(Err(message)) => message.as_str(),
        JobOutput::Sql(Ok(_)) | JobOutput::Describe(Ok(_)) => return false,
    };
    text.contains("superseded")
}

#[derive(Debug)]
pub struct LoadedFile {
    pub path: PathBuf,
    pub total_rows: Option<u64>,
    pub schema: Option<QueryResult>,
    pub derived: Vec<DerivedCol>,
    pub sql: String,
    /// Scan that was registered as `data` (hive fallback, sheet grid, or arrow).
    pub relation: String,
    pub sheets: Vec<String>,
    pub sheet: Option<String>,
    pub result: Option<QueryResult>,
    pub status: String,
    pub error: Option<String>,
}

#[derive(Debug)]
pub enum OpenOutcome {
    Rejected { message: String },
    Loaded(Box<LoadedFile>),
}

pub fn open_file(
    path: PathBuf,
    preview_limit: u64,
    derive_columns: bool,
    sheet: Option<String>,
) -> OpenOutcome {
    if !path.exists() {
        return OpenOutcome::Rejected {
            message: format!("not found: {}", path.display()),
        };
    }
    if !FolderTree::is_tabular(&path) {
        return OpenOutcome::Rejected {
            message: format!(
                "unsupported type (want {}): {}",
                crate::tree::DATA_KINDS,
                path.display()
            ),
        };
    }

    let mut error = None;
    let (relation, sheets, active_sheet) = if book::is_workbook(&path) {
        match book::load(&path, sheet.as_deref()) {
            Ok(loaded) => (loaded.relation, loaded.sheets, Some(loaded.sheet)),
            Err(e) => {
                return OpenOutcome::Rejected {
                    message: open_failed_message(&path, &format!("{e:#}")),
                };
            }
        }
    } else {
        let relation = match describe::relation_sql(&path) {
            Ok(sql) => sql,
            Err(e) => {
                return OpenOutcome::Rejected {
                    message: open_failed_message(&path, &format!("{e:#}")),
                };
            }
        };
        let relation = match describe::register_relation(&relation) {
            Ok(sql) => sql,
            Err(e) if duck::is_superseded(&e) => {
                error = Some(format!("open: {e:#}"));
                relation
            }
            Err(e) => {
                // The view still points at the previous file, so stop here
                // instead of showing that file's rows under this name.
                return OpenOutcome::Rejected {
                    message: open_failed_message(&path, &format!("{e:#}")),
                };
            }
        };
        (relation, Vec::new(), None)
    };
    let derived = if derive_columns {
        let columns = derive::list_columns("data").unwrap_or_default();
        derive::detect_derived_from("data", &columns).unwrap_or_default()
    } else {
        Vec::new()
    };
    let sql = derive::select_star_from("data", &derived, preview_limit);

    let total_rows = match duck::count_relation("data") {
        Ok(n) => Some(n),
        Err(e) => {
            error = Some(format!("count: {e:#}"));
            None
        }
    };

    let schema_sql = format!(
        "SELECT column_name, column_type FROM (DESCRIBE SELECT * FROM {})",
        derive::enhanced_from("data", &derived)
    );
    let schema_res = duck::query_json(&schema_sql);
    let schema = match schema_res {
        Ok(s) => Some(s),
        Err(e) => {
            error = Some(format!("schema: {e:#}"));
            None
        }
    };

    let query_res = duck::query_json(&sql);
    let (result, status) = match query_res {
        Ok(r) => {
            let kind = if FolderTree::is_jsonl(&path) {
                "jsonl"
            } else {
                path.extension().and_then(|e| e.to_str()).unwrap_or("data")
            };
            let deriv = if derived.is_empty() {
                String::new()
            } else {
                format!("  ·  +{} derived", derived.len())
            };
            let status = format!(
                "● {} ({kind})  ·  {} cols  ·  {} shown{}{deriv}  ·  {} ms",
                path.file_name().and_then(|s| s.to_str()).unwrap_or("file"),
                r.columns.len(),
                r.rows.len(),
                total_rows.map(|n| format!(" / {n}")).unwrap_or_default(),
                r.elapsed_ms
            );
            (Some(r), status)
        }
        Err(e) => {
            error = Some(format!("preview: {e:#}"));
            (None, String::new())
        }
    };

    OpenOutcome::Loaded(Box::new(LoadedFile {
        path,
        total_rows,
        schema,
        derived,
        sql,
        relation,
        sheets,
        sheet: active_sheet,
        result,
        status,
        error,
    }))
}

/// Why `path` could not be opened: the file name, then DuckDB's reason.
///
/// A failed extension download also says which extension is missing and how
/// to install it, because DuckDB's own text only names the download URL.
pub(crate) fn open_failed_message(path: &Path, detail: &str) -> String {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("this file");
    let detail = detail.trim();
    if let Some(ext) = missing_download(detail) {
        let install = if ext == "nanoarrow" {
            "INSTALL nanoarrow FROM community;"
        } else {
            "INSTALL excel;"
        };
        return format!(
            "Could not open {name}: the DuckDB extension \"{ext}\" is not installed and could not be downloaded.\n\
             Check the internet connection, or run `{install}` once in the DuckDB CLI while online.\n\n{detail}"
        );
    }
    format!("Could not open {name}: {detail}")
}

/// The extension named by a DuckDB "Failed to download extension" error.
fn missing_download(detail: &str) -> Option<&str> {
    const MARK: &str = "Failed to download extension \"";
    let start = detail.find(MARK)? + MARK.len();
    let rest = &detail[start..];
    let end = rest.find('"')?;
    (end > 0).then(|| &rest[..end])
}

pub fn run_sql(sql: &str) -> Result<QueryResult, String> {
    duck::query_json(sql).map_err(|e| format!("{e:#}"))
}

pub fn run_describe(
    path: &Path,
    derive_columns: bool,
    sheet: Option<&str>,
) -> Result<(QueryResult, String), String> {
    describe::describe_table(path, derive_columns, sheet).map_err(|e| format!("describe: {e:#}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalesce_keeps_the_latest_queued_job() {
        let (tx, rx) = mpsc::channel();
        tx.send(sample_job(2)).unwrap();
        tx.send(sample_job(3)).unwrap();
        drop(tx);
        let got = coalesce(sample_job(1), &rx);
        assert_eq!(got.id, 3);
    }

    #[test]
    fn duckdb_is_checked_again_until_it_works() {
        let (job_tx, job_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        let ctl = JobControl::new();
        let worker_ctl = ctl.clone();
        let checks = std::cell::Cell::new(0);
        let worker = thread::spawn(move || {
            worker_loop(job_rx, event_tx, worker_ctl, || {
                checks.set(checks.get() + 1);
                match checks.get() {
                    1 | 2 => Err(anyhow::anyhow!("no duckdb")),
                    3 => Ok("v9".into()),
                    _ => panic!("checked again after it worked"),
                }
            })
        });
        let next = || {
            event_rx
                .recv_timeout(std::time::Duration::from_secs(30))
                .expect("worker event")
        };
        // Opening a file that is not there fails before DuckDB is needed.
        let submit = |id| {
            ctl.set_latest(id);
            let kind = JobKind::Open {
                path: "parqview-no-such-file.parquet".into(),
                preview_limit: 1,
                derive_columns: false,
                sheet: None,
            };
            job_tx.send(Job { id, kind }).unwrap();
        };
        let expect_rejected = |event, want: &str| match event {
            JobEvent::Done {
                output: JobOutput::Open(OpenOutcome::Rejected { message }),
                ..
            } => assert!(message.contains(want), "{message}"),
            _ => panic!("expected a rejected open"),
        };

        assert!(matches!(next(), JobEvent::Version(Err(e)) if e == "no duckdb"));
        submit(1);
        assert!(matches!(next(), JobEvent::Version(Err(_))));
        expect_rejected(next(), "no duckdb");
        submit(2);
        assert!(matches!(next(), JobEvent::Version(Ok(v)) if v == "v9"));
        expect_rejected(next(), "not found: parqview-no-such-file.parquet");
        submit(3);
        expect_rejected(next(), "not found: parqview-no-such-file.parquet");

        drop(job_tx);
        worker.join().unwrap();
    }

    #[test]
    fn worker_runs_sql_and_keeps_the_later_submit() {
        let probe = std::process::Command::new(duck::duckdb_bin())
            .arg("--version")
            .output();
        if probe.is_err() {
            return;
        }
        let mut rt = Runtime::spawn();
        let (first, _) = rt.submit(JobKind::Sql {
            sql: "SELECT 1 AS n".into(),
        });
        let (second, label) = rt.submit(JobKind::Sql {
            sql: "SELECT 2 AS n".into(),
        });
        assert_eq!(label, "Running query…");
        assert_ne!(first, second);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let mut saw_second = false;
        while std::time::Instant::now() < deadline {
            match rt.try_recv() {
                Ok(JobEvent::Version(_)) => {}
                Ok(JobEvent::Done { id, output }) => {
                    assert_ne!(id, first, "superseded job must not be applied");
                    assert_eq!(id, second);
                    match output {
                        JobOutput::Sql(Ok(result)) => {
                            assert_eq!(
                                result
                                    .rows
                                    .first()
                                    .and_then(|r| r.first())
                                    .and_then(duck::Cell::as_str),
                                Some("2")
                            );
                        }
                        other => panic!("unexpected output: {other:?}"),
                    }
                    saw_second = true;
                    break;
                }
                Err(TryRecvError::Empty) => thread::sleep(std::time::Duration::from_millis(10)),
                Err(TryRecvError::Disconnected) => panic!("worker disconnected"),
            }
        }
        assert!(saw_second, "timed out waiting for job {second}");
    }

    #[test]
    fn opening_without_derive_skips_the_currency_scan() {
        if std::process::Command::new(duck::duckdb_bin())
            .arg("--version")
            .output()
            .is_err()
        {
            return;
        }
        let path = std::env::temp_dir().join(format!(
            "parqview-open-derive-{}-{}.csv",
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
        let off = open_file(path.clone(), 10, false, None);
        let on = open_file(path.clone(), 10, true, None);
        let _ = std::fs::remove_file(&path);
        match off {
            OpenOutcome::Loaded(loaded) => {
                assert!(loaded.derived.is_empty());
                assert!(!loaded.sql.contains("pv_deriv"), "{}", loaded.sql);
            }
            OpenOutcome::Rejected { message } => panic!("{message}"),
        }
        match on {
            OpenOutcome::Loaded(loaded) => {
                assert!(
                    loaded.sql.contains("pv_deriv"),
                    "currency strings should be derived: {}",
                    loaded.sql
                );
            }
            OpenOutcome::Rejected { message } => panic!("{message}"),
        }
    }

    fn duckdb_ready() -> bool {
        std::process::Command::new(duck::duckdb_bin())
            .arg("--version")
            .output()
            .is_ok()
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

    fn temp_dir() -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "parqview-hive-open-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn open_file_reads_hive_keys_and_falls_back_when_hive_fails() {
        if !duckdb_ready() {
            return;
        }
        let hive = temp_dir();
        write_parquet(
            &hive
                .join("symbol=AAPL")
                .join("timeframe=5m")
                .join("obt.parquet"),
            "SELECT 10 AS px",
        );
        write_parquet(
            &hive
                .join("symbol=AAOI")
                .join("timeframe=15m")
                .join("obt.parquet"),
            "SELECT 20 AS px",
        );
        let opened = open_file(hive.clone(), 10, false, None);
        let _ = std::fs::remove_dir_all(&hive);
        match opened {
            OpenOutcome::Loaded(loaded) => {
                assert!(loaded.error.is_none(), "{:?}", loaded.error);
                let schema = loaded.schema.expect("schema");
                let names: Vec<_> = schema
                    .rows
                    .iter()
                    .filter_map(|row| schema.get(row, "column_name"))
                    .collect();
                assert!(names.contains(&"symbol"), "{names:?}");
                assert!(names.contains(&"timeframe"), "{names:?}");
                assert!(names.contains(&"px"), "{names:?}");
                assert_eq!(loaded.total_rows, Some(2));
            }
            OpenOutcome::Rejected { message } => panic!("{message}"),
        }

        let mixed = temp_dir();
        write_parquet(
            &mixed.join("symbol=AAPL").join("a.parquet"),
            "SELECT 1 AS px",
        );
        write_parquet(&mixed.join("region=US").join("b.parquet"), "SELECT 2 AS px");
        let relation = describe::relation_sql(&mixed).expect("relation");
        let forced = if relation.contains("hive_partitioning := false") {
            relation.replace("hive_partitioning := false", "hive_partitioning := true")
        } else {
            relation
        };
        assert!(forced.contains("hive_partitioning := true"), "{forced}");
        let registered = describe::register_relation(&forced).expect("plain fallback");
        assert!(
            registered.contains("hive_partitioning := false"),
            "{registered}"
        );
        assert_eq!(duck::count_relation("data").expect("count"), 2);

        let opened = open_file(mixed.clone(), 10, false, None);
        let _ = std::fs::remove_dir_all(&mixed);
        match opened {
            OpenOutcome::Loaded(loaded) => {
                assert!(loaded.error.is_none(), "{:?}", loaded.error);
                assert_eq!(loaded.total_rows, Some(2));
                let schema = loaded.schema.expect("schema");
                let names: Vec<_> = schema
                    .rows
                    .iter()
                    .filter_map(|row| schema.get(row, "column_name"))
                    .collect();
                assert!(names.contains(&"px"), "{names:?}");
                assert!(!names.contains(&"symbol"), "{names:?}");
                assert!(!names.contains(&"region"), "{names:?}");
            }
            OpenOutcome::Rejected { message } => panic!("{message}"),
        }
    }

    fn sample_job(id: u64) -> Job {
        Job {
            id,
            kind: JobKind::Sql {
                sql: format!("SELECT {id}"),
            },
        }
    }

    #[test]
    fn open_failure_messages_name_the_file_and_the_reason() {
        let path = Path::new("/data/broken.parquet");
        assert_eq!(
            open_failed_message(path, "Invalid Input Error: No magic bytes found at end of file 'broken.parquet'\n"),
            "Could not open broken.parquet: Invalid Input Error: No magic bytes found at end of file 'broken.parquet'"
        );
        let download = "IO Error: Failed to download extension \"nanoarrow\" at URL \"http://community-extensions.duckdb.org/v2.0.1/linux_amd64/nanoarrow.duckdb_extension.gz\"\n\nCandidate extensions: \"avro\"";
        let message = open_failed_message(Path::new("/data/events.arrow"), download);
        assert!(
            message.starts_with(
                "Could not open events.arrow: the DuckDB extension \"nanoarrow\" is not installed"
            ),
            "{message}"
        );
        assert!(
            message.contains("INSTALL nanoarrow FROM community;"),
            "{message}"
        );
        assert!(message.ends_with(download), "{message}");
        let excel = open_failed_message(
            Path::new("/data/book.xlsx"),
            "reading sheet Sheet1: IO Error: Failed to download extension \"excel\" at URL \"x\"",
        );
        assert!(
            excel.contains("extension \"excel\"") && excel.contains("`INSTALL excel;`"),
            "{excel}"
        );
        assert_eq!(missing_download("Failed to download extension \"\""), None);
        assert_eq!(missing_download("no download here"), None);
    }

    #[test]
    fn folder_rejections_name_the_folder() {
        // Folder layout errors come from relation_sql before DuckDB runs, so
        // this test needs no DuckDB.
        let dir = temp_dir();
        let mixed = dir.join("mixed folder");
        std::fs::create_dir(&mixed).unwrap();
        std::fs::write(mixed.join("a.parquet"), b"").unwrap();
        std::fs::write(mixed.join("b.csv"), "id\n").unwrap();
        match open_file(mixed, 10, false, None) {
            OpenOutcome::Rejected { message } => assert_eq!(
                message,
                "Could not open mixed folder: folder mixes parquet and csv files"
            ),
            OpenOutcome::Loaded(loaded) => panic!("mixed folder loaded: {loaded:?}"),
        }
    }

    #[test]
    fn a_corrupt_file_is_rejected_and_leaves_the_previous_file_in_data() {
        if !duckdb_ready() {
            return;
        }
        let dir = temp_dir();
        let good = dir.join("good.parquet");
        write_parquet(&good, "SELECT i AS id FROM range(100) t(i)");
        let corrupt = dir.join("corrupt.parquet");
        std::fs::write(&corrupt, b"this is not a parquet file").unwrap();
        let empty = dir.join("empty.parquet");
        std::fs::write(&empty, b"").unwrap();

        // Nothing open before: the reason is the file, not a missing view.
        duck::restore_data(None);
        for bad in [&corrupt, &empty] {
            match open_file(bad.clone(), 10, false, None) {
                OpenOutcome::Rejected { message } => {
                    let name = bad.file_name().unwrap().to_str().unwrap();
                    assert!(
                        message.starts_with(&format!("Could not open {name}: ")),
                        "{message}"
                    );
                    assert!(!message.contains("does not exist"), "{message}");
                }
                OpenOutcome::Loaded(loaded) => panic!("corrupt file loaded: {loaded:?}"),
            }
        }

        match open_file(good.clone(), 10, false, None) {
            OpenOutcome::Loaded(loaded) => assert!(loaded.error.is_none(), "{:?}", loaded.error),
            OpenOutcome::Rejected { message } => panic!("{message}"),
        }
        match open_file(corrupt.clone(), 10, false, None) {
            OpenOutcome::Rejected { message } => {
                assert!(message.contains("corrupt.parquet"), "{message}");
                assert!(message.contains("magic bytes"), "{message}");
            }
            OpenOutcome::Loaded(loaded) => panic!("corrupt file loaded: {loaded:?}"),
        }
        assert_eq!(
            duck::count_relation("data").expect("previous view stays"),
            100
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
