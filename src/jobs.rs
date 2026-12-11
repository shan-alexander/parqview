//! Synchronous open / query / describe work.
//!
//! The UI thread calls these today. The background worker calls the same
//! functions so a frame never waits on DuckDB.

use std::path::{Path, PathBuf};

use crate::derive::{self, DerivedCol};
use crate::describe;
use crate::duck::{self, QueryResult};
use crate::tree::FolderTree;

pub enum OpenOutcome {
    Rejected {
        message: String,
    },
    Loaded {
        path: PathBuf,
        total_rows: Option<u64>,
        schema: Option<QueryResult>,
        derived: Vec<DerivedCol>,
        sql: String,
        result: Option<QueryResult>,
        status: String,
        error: Option<String>,
    },
}

pub fn open_file(path: PathBuf, preview_limit: u64) -> OpenOutcome {
    if !path.exists() {
        return OpenOutcome::Rejected {
            message: format!("not found: {}", path.display()),
        };
    }
    if !FolderTree::is_tabular(&path) {
        return OpenOutcome::Rejected {
            message: format!(
                "unsupported type (want parquet/csv/json/jsonl): {}",
                path.display()
            ),
        };
    }

    let derived = describe::detect_derived_for(&path).unwrap_or_default();
    let sql = derive::select_star_with_derived(&path, &derived, preview_limit);

    let mut error = None;
    let total_rows = match duck::count_file(&path) {
        Ok(n) => Some(n),
        Err(e) => {
            error = Some(format!("count: {e:#}"));
            None
        }
    };

    let schema_res = if derived.is_empty() {
        duck::describe_file(&path)
    } else {
        let schema_sql = format!(
            "SELECT column_name, column_type FROM (DESCRIBE SELECT * FROM {})",
            derive::enhanced_relation(&path, &derived)
        );
        duck::query_json(&schema_sql)
    };
    let schema = match schema_res {
        Ok(s) => Some(s),
        Err(e) => {
            error = Some(format!("schema: {e:#}"));
            None
        }
    };

    let query_res = if derived.is_empty() {
        duck::preview_file(&path, preview_limit)
    } else {
        duck::query_json(&sql)
    };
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

    OpenOutcome::Loaded {
        path,
        total_rows,
        schema,
        derived,
        sql,
        result,
        status,
        error,
    }
}

pub fn run_sql(sql: &str) -> Result<QueryResult, String> {
    duck::query_json(sql).map_err(|e| format!("{e:#}"))
}

pub fn run_describe(path: &Path) -> Result<(QueryResult, String), String> {
    describe::describe_table(path).map_err(|e| format!("describe: {e:#}"))
}
