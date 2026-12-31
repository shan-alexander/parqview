//! Main egui application — folder tree + schema + results + SQL, independent scrolls.

use std::borrow::Cow;
use std::path::PathBuf;
use std::time::Duration;

use eframe::egui;
use egui_extras::{Column, TableBuilder};

use crate::derive::{self, DerivedCol};
use crate::duck::{self, Cell, QueryResult};
use crate::highlight;
use crate::jobs::{self, JobKind, JobOutput, LoadedFile, OpenOutcome, Runtime};
use crate::motion;
use crate::theme;
use crate::tree::{FolderTree, TreeAction};

pub(crate) const IDLE_HINT_FOR_TEST: &str =
    "Open a folder · parquet · csv · json · jsonl · xlsx · arrow · sql";
const PREF_ROOT: &str = "parqview.tree_root";
const PREF_LIMIT: &str = "parqview.preview_limit";
const PREF_SCHEMA: &str = "parqview.show_schema";
const PREF_HISTORY: &str = "parqview.sql_history";
const PREF_EDITOR: &str = "parqview.editor_open";
const PREF_DERIVE: &str = "parqview.derive_columns";
const PREF_MOTION: &str = "parqview.motion";
const PREF_THEME: &str = "parqview.theme";
const HISTORY_CAP: usize = 30;
/// Height of the SQL bar while the editor is collapsed.
const SQL_BAR_H: f32 = 40.0;
const HISTORY_MAX_CHARS: usize = 64 * 1024;

/// What the status bar is showing. Data (`result`, `schema`) stays put while loading.
#[derive(Debug)]
enum Screen {
    Idle,
    Loading { label: String },
    Ready { status: String },
    Failed,
}

/// Which results grid is in front. Describe fills Profile and leaves Data alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GridTab {
    Data,
    Profile,
}

/// Quoted name that just landed in the editor. `started` is stamped on the
/// next frame, because the schema click happens after the editor is drawn.
struct NameFlash {
    started: Option<f64>,
    start_char: usize,
    end_char: usize,
}

pub struct ParqApp {
    tree: FolderTree,
    open_path: Option<PathBuf>,
    /// Workbook sheet names. Empty unless the open file is `.xlsx`.
    sheets: Vec<String>,
    sheet: Option<String>,
    /// Relation registered as `data` for the open file.
    relation: String,
    total_rows: Option<u64>,
    schema: Option<QueryResult>,
    result: Option<QueryResult>,
    /// Describe output. A profile does not replace `result`.
    profile: Option<QueryResult>,
    profile_summary: String,
    grid_tab: GridTab,
    /// Ethereal derived columns for the open data file.
    derived: Vec<DerivedCol>,
    /// Currency and numeric-string detection. Off until the user asks.
    derive_columns: bool,
    /// After a derive toggle on the Profile tab, describe once the reopen finishes.
    describe_after_open: bool,
    sql: String,
    /// Caret in `sql`, in characters. `None` inserts a column at the end.
    sql_cursor: Option<egui::text::CCursorRange>,
    /// A schema click opens the editor and moves the caret on the next frame.
    focus_sql: bool,
    /// Cached coloring for the SQL editor.
    sql_paint: highlight::SqlPaint,
    /// Statements the user ran, oldest first.
    history: Vec<String>,
    editor_open: bool,
    screen: Screen,
    /// Job id the status bar is waiting on. Older results are ignored.
    inflight: Option<u64>,
    /// File the in-flight job is opening, if that job is an open.
    opening: Option<PathBuf>,
    runtime: Runtime,
    preview_limit: u64,
    /// `total_rows` counts the open file. Show it beside the grid only for that preview.
    show_file_total: bool,
    /// Applied when the in-flight query finishes. Header sort keeps the preview total.
    keep_file_total: bool,
    /// Header sort currently applied to `sql`. At most a primary and a secondary key.
    /// Cleared when the user runs their own SQL.
    sort: Vec<SortKey>,
    /// Long or JSON cell opened from the grid.
    inspector: Option<Inspector>,
    /// Kept while the inspector slides shut.
    inspector_linger: Option<Inspector>,
    /// Full failure text. The status bar stays one short line.
    error_banner: Option<String>,
    /// Last successful status line, restored when the banner is dismissed.
    last_ok: String,
    show_schema: bool,
    /// Short transitions. Off snaps every gesture. Remembered with the other prefs.
    motion: bool,
    /// Theme picked in the View menu. Remembered with the other prefs.
    look: theme::Look,
    /// Set when the theme changes, so the style is rebuilt on the next frame.
    theme_dirty: bool,
    /// Theme to write to storage. Differs from `look` only while `PARQVIEW_THEME` overrides this launch.
    saved_look: theme::Look,
    /// Set when the user picks a theme, so it is written to disk at once.
    theme_save_now: bool,
    /// When Copy was clicked, for the brief check mark.
    copy_flash_at: Option<f64>,
    /// Time of the last Run click. The bolt and the status flash share it.
    run_at: Option<f64>,
    name_flash: Option<NameFlash>,
    /// When Data/Profile last changed. `None` means the grid is fully shown.
    tab_at: Option<f64>,
    /// A tab change outside the results bar, stamped on the next frame.
    tab_fade_pending: bool,
    theme_applied: bool,
    /// `None` until the worker reports. Avoids a false "missing" flash at startup.
    duckdb_version: Option<String>,
    duckdb_checked: bool,
    /// Why DuckDB cannot be used. `None` while it works or is being checked.
    duckdb_problem: Option<String>,
}

impl Default for ParqApp {
    fn default() -> Self {
        Self {
            tree: FolderTree::default(),
            open_path: None,
            sheets: Vec::new(),
            sheet: None,
            relation: String::new(),
            total_rows: None,
            schema: None,
            result: None,
            profile: None,
            profile_summary: String::new(),
            grid_tab: GridTab::Data,
            derived: Vec::new(),
            derive_columns: false,
            describe_after_open: false,
            sql: String::new(),
            sql_cursor: None,
            focus_sql: false,
            sql_paint: highlight::SqlPaint::default(),
            history: Vec::new(),
            editor_open: false,
            screen: Screen::Idle,
            inflight: None,
            opening: None,
            runtime: Runtime::spawn(),
            preview_limit: 100,
            show_file_total: false,
            keep_file_total: false,
            sort: Vec::new(),
            inspector: None,
            inspector_linger: None,
            error_banner: None,
            last_ok: String::new(),
            show_schema: true,
            motion: true,
            look: theme::DEFAULT_LOOK,
            theme_dirty: false,
            saved_look: theme::DEFAULT_LOOK,
            theme_save_now: false,
            copy_flash_at: None,
            run_at: None,
            name_flash: None,
            tab_at: None,
            tab_fade_pending: false,
            theme_applied: false,
            duckdb_version: None,
            duckdb_checked: false,
            duckdb_problem: None,
        }
    }
}

impl ParqApp {
    pub fn new(cc: &eframe::CreationContext<'_>, initial: Option<PathBuf>) -> Self {
        egui_extras::install_image_loaders(&cc.egui_ctx);
        let mut app = Self::default();
        theme::apply_theme(&cc.egui_ctx);
        app.theme_applied = true;

        if let Some(storage) = cc.storage {
            app.load_prefs(storage);
        }
        app.saved_look = app.look;
        app.look =
            theme::startup_look(cc.storage.and_then(|s| s.get_string(PREF_THEME)).as_deref());
        theme::set_look(app.look);
        theme::apply_theme(&cc.egui_ctx);
        app.apply_startup(initial);
        app
    }

    /// CLI path wins over the remembered folder. With no argument, a restored
    /// folder stays and the current directory is only the fallback.
    fn apply_startup(&mut self, initial: Option<PathBuf>) {
        let keep_restored_root = initial.is_none() && self.tree.root.is_some();
        let plan = startup_from(initial);
        if !keep_restored_root {
            if let Some(root) = plan.root {
                self.tree.set_root(root);
            }
        }
        if let Some(selected) = plan.selected {
            self.tree.selected = Some(selected);
        }
        if let Some(path) = plan.load_sql {
            self.load_sql_file(path);
        } else if let Some(path) = plan.open_data {
            self.open_data_file(path);
        }
    }

    fn load_prefs(&mut self, storage: &dyn eframe::Storage) {
        if let Some(raw) = storage.get_string(PREF_LIMIT) {
            if let Ok(n) = raw.parse::<u64>() {
                self.preview_limit = n.clamp(1, 50_000);
            }
        }
        if let Some(raw) = storage.get_string(PREF_SCHEMA) {
            self.show_schema = raw != "0";
        }
        if let Some(raw) = storage.get_string(PREF_ROOT) {
            let path = PathBuf::from(raw);
            if path.is_dir() {
                self.tree.set_root(path);
            }
        }
        if let Some(raw) = storage.get_string(PREF_EDITOR) {
            self.editor_open = raw != "0";
        }
        if let Some(raw) = storage.get_string(PREF_DERIVE) {
            self.derive_columns = raw == "1";
        }
        if let Some(raw) = storage.get_string(PREF_MOTION) {
            self.motion = raw != "0";
        }
        self.look = theme::Look::from_saved(storage.get_string(PREF_THEME).as_deref());
        if let Some(raw) = storage.get_string(PREF_HISTORY) {
            self.history = history_from_storage(&raw);
        }
    }

    fn save_prefs(&self, storage: &mut dyn eframe::Storage) {
        storage.set_string(PREF_LIMIT, self.preview_limit.to_string());
        storage.set_string(
            PREF_SCHEMA,
            if self.show_schema { "1" } else { "0" }.to_string(),
        );
        if let Some(root) = &self.tree.root {
            storage.set_string(PREF_ROOT, root.to_string_lossy().into_owned());
        }
        storage.set_string(
            PREF_EDITOR,
            if self.editor_open { "1" } else { "0" }.to_string(),
        );
        if let Ok(raw) = serde_json::to_string(&self.history) {
            storage.set_string(PREF_HISTORY, raw);
        }
        storage.set_string(
            PREF_DERIVE,
            if self.derive_columns { "1" } else { "0" }.to_string(),
        );
        storage.set_string(PREF_MOTION, if self.motion { "1" } else { "0" }.to_string());
        storage.set_string(PREF_THEME, self.saved_look.id().to_string());
    }

    /// Fill the editor with `SELECT * FROM` this file or folder. Does not run it.
    fn use_select_star(&mut self, path: &std::path::Path) {
        let relation = if self.open_path.as_deref() == Some(path) && !self.relation.is_empty() {
            self.relation.clone()
        } else {
            match crate::describe::relation_for(path, None) {
                Ok(sql) => sql,
                Err(e) => {
                    self.fail_now(crate::jobs::open_failed_message(path, &format!("{e:#}")));
                    return;
                }
            }
        };
        self.sql = derive::select_star_from(&relation, &[], self.preview_limit);
        let end = self.sql.chars().count();
        self.sql_cursor = Some(egui::text::CCursorRange::one(egui::text::CCursor::new(end)));
        self.editor_open = true;
        self.focus_sql = true;
        self.sort.clear();
        self.error_banner = None;
        self.tree.selected = Some(path.to_path_buf());
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
        self.note_ready(format!("SELECT * FROM {name}"));
    }

    fn load_sql_file(&mut self, path: PathBuf) {
        match std::fs::read_to_string(&path) {
            Ok(s) => {
                self.tree.selected = Some(path.clone());
                self.sql = s;
                self.sql_cursor = None;
                self.focus_sql = false;
                self.note_ready(format!(
                    "loaded SQL · {}",
                    path.file_name().and_then(|n| n.to_str()).unwrap_or("file")
                ));
            }
            Err(e) => self.note_failed(format!("read sql: {e}")),
        }
    }

    fn open_data_file(&mut self, path: PathBuf) {
        if !path.exists() {
            self.fail_now(format!("not found: {}", path.display()));
            return;
        }
        if !FolderTree::is_tabular(&path) {
            self.fail_now(format!(
                "unsupported type (want {}): {}",
                crate::tree::DATA_KINDS,
                path.display()
            ));
            return;
        }
        let sheet = self.sheet_for(&path);
        self.tree.selected = Some(path.clone());
        self.start_job(JobKind::Open {
            path,
            preview_limit: self.preview_limit,
            derive_columns: self.derive_columns,
            sheet,
        });
    }

    /// Keep the current sheet when reopening the same workbook.
    fn sheet_for(&self, path: &std::path::Path) -> Option<String> {
        if self.open_path.as_deref() == Some(path) {
            self.sheet.clone()
        } else {
            None
        }
    }

    fn take_drops(&mut self, ctx: &egui::Context) {
        let paths: Vec<PathBuf> = ctx.input(|input| {
            input
                .raw
                .dropped_files
                .iter()
                .filter_map(|file| file.path.clone())
                .collect()
        });
        if paths.is_empty() {
            let nameless = ctx.input(|input| {
                input
                    .raw
                    .dropped_files
                    .iter()
                    .any(|file| file.path.is_none())
            });
            if nameless {
                self.fail_now("that drop has no filesystem path".into());
            }
            return;
        }
        if let Some(path) = paths.into_iter().next() {
            self.accept_drop(path);
        }
    }

    fn accept_drop(&mut self, path: PathBuf) {
        match classify_drop(&path) {
            DropChoice::Root => self.tree.set_root(path),
            DropChoice::LoadSql => {
                self.reveal_in_tree(&path);
                self.load_sql_file(path);
            }
            DropChoice::OpenData => {
                self.reveal_in_tree(&path);
                self.open_data_file(path);
            }
            DropChoice::Reject => self.fail_now(format!(
                "unsupported file (want {}/sql): {}",
                crate::tree::DATA_KINDS,
                path.display()
            )),
        }
    }

    /// Point the tree at a dropped file's folder when it is outside the current root.
    fn reveal_in_tree(&mut self, path: &std::path::Path) {
        let Some(parent) = path.parent() else {
            return;
        };
        if !parent.is_dir() {
            return;
        }
        let inside = self
            .tree
            .root
            .as_ref()
            .is_some_and(|root| path.starts_with(root));
        if !inside {
            self.tree.set_root(parent.to_path_buf());
        }
    }

    /// Turn derivation on or off and refresh the open file so the grid matches.
    fn set_derive_columns(&mut self, on: bool) {
        if self.derive_columns == on {
            return;
        }
        self.derive_columns = on;
        self.derived.clear();
        self.profile = None;
        self.profile_summary.clear();
        let Some(path) = self.open_path.clone() else {
            return;
        };
        if !FolderTree::is_tabular(&path) {
            return;
        }
        self.describe_after_open = self.grid_tab == GridTab::Profile;
        self.open_data_file(path);
    }

    fn apply_open(&mut self, outcome: OpenOutcome) {
        match outcome {
            OpenOutcome::Rejected { message } => {
                self.describe_after_open = false;
                // The click highlighted this file, but the grid still shows
                // the file that is open, if any.
                self.tree.selected = self.open_path.clone();
                self.raise_error(message);
            }
            OpenOutcome::Loaded(loaded) => {
                let LoadedFile {
                    path,
                    total_rows,
                    schema,
                    derived,
                    sql,
                    relation,
                    sheets,
                    sheet,
                    result,
                    status,
                    error,
                } = *loaded;
                self.open_path = Some(path.clone());
                self.relation = relation;
                self.sheets = sheets;
                self.sheet = sheet;
                self.tree.selected = Some(path);
                self.total_rows = total_rows;
                self.schema = schema;
                self.derived = derived;
                self.sql = sql;
                self.sql_cursor = None;
                self.focus_sql = false;
                self.result = result;
                self.profile = None;
                self.profile_summary.clear();
                self.grid_tab = GridTab::Data;
                self.show_file_total = true;
                self.keep_file_total = true;
                self.sort.clear();
                self.inspector = None;
                if let Some(message) = error {
                    self.describe_after_open = false;
                    self.raise_error(message);
                } else {
                    self.mark_ready(status);
                    if self.describe_after_open {
                        self.describe_after_open = false;
                        self.run_describe();
                    }
                }
            }
        }
    }

    fn run_sql(&mut self) {
        let sql = self.sql.clone();
        self.remember_sql(&sql);
        self.sort.clear();
        self.execute_sql(false);
    }

    /// Keep a statement the user ran. Sorting and file preview do not count.
    fn remember_sql(&mut self, sql: &str) {
        let sql = sql.trim();
        if sql.is_empty() || sql.len() > HISTORY_MAX_CHARS {
            return;
        }
        if self.history.last().is_some_and(|prev| prev == sql) {
            return;
        }
        self.history.retain(|prev| prev != sql);
        self.history.push(sql.to_string());
        if self.history.len() > HISTORY_CAP {
            let extra = self.history.len() - HISTORY_CAP;
            self.history.drain(0..extra);
        }
    }

    /// Re-run `sql` against the whole relation. `keep_file_total` is for a sorted file preview.
    fn execute_sql(&mut self, keep_file_total: bool) {
        let sql = self.sql.trim().to_string();
        if sql.is_empty() {
            self.fail_now("SQL is empty".into());
            return;
        }
        self.keep_file_total = keep_file_total;
        self.start_job(JobKind::Sql { sql });
    }

    fn sort_by_header(&mut self, column: String, shift: bool) {
        self.sort = next_sort(&self.sort, &column, shift);
        self.sql = sql_ordered(&self.sql, &self.sort, self.preview_limit);
        self.sql_cursor = None;
        self.focus_sql = false;
        self.execute_sql(self.show_file_total);
    }

    /// Drop the header sort, put the statement underneath back, and rerun it.
    fn clear_header_sort(&mut self) {
        if self.sort.is_empty() {
            return;
        }
        self.sql = sql_without_sort(&self.sql, self.preview_limit);
        self.sort.clear();
        self.sql_cursor = None;
        self.focus_sql = false;
        self.switch_tab(GridTab::Data);
        self.execute_sql(self.show_file_total);
    }

    fn switch_tab(&mut self, tab: GridTab) {
        if self.grid_tab == tab {
            return;
        }
        self.grid_tab = tab;
        self.inspector = None;
        self.tab_fade_pending = true;
    }

    fn stamp_tab_fade(&mut self, now: f64) {
        if self.tab_fade_pending {
            self.tab_at = Some(now);
            self.tab_fade_pending = false;
        }
    }

    fn stamp_motion(&mut self, ctx: &egui::Context) {
        let now = ctx.input(|i| i.time);
        if let Some(flash) = &mut self.name_flash {
            if flash.started.is_none() {
                flash.started = Some(now);
            }
        }
        self.stamp_tab_fade(now);
    }

    /// 1 when the grid is settled. A tab change eases up from 0.35.
    fn tab_opacity(&mut self, ctx: &egui::Context) -> f32 {
        if !self.motion {
            self.tab_at = None;
            self.tab_fade_pending = false;
            return 1.0;
        }
        let Some(at) = self.tab_at else {
            return 1.0;
        };
        let age = ctx.input(|i| i.time) - at;
        let secs = f64::from(motion::SECS);
        if age >= secs {
            self.tab_at = None;
            return 1.0;
        }
        ctx.request_repaint();
        let t = (age / secs).clamp(0.0, 1.0) as f32;
        0.35 + 0.65 * egui::emath::easing::cubic_out(t)
    }

    fn editor_glow(&mut self, ctx: &egui::Context) -> Option<highlight::NameGlow> {
        let (started, start_char, end_char) = {
            let flash = self.name_flash.as_ref()?;
            (flash.started, flash.start_char, flash.end_char)
        };
        if !self.motion {
            self.name_flash = None;
            return None;
        }
        let at = started?;
        let age = ctx.input(|i| i.time) - at;
        if age >= motion::ZAP_SECS {
            self.name_flash = None;
            return None;
        }
        ctx.request_repaint();
        let alpha = 1.0 - (age / motion::ZAP_SECS) as f32;
        let start_byte = char_to_byte(&self.sql, start_char);
        let end_byte = char_to_byte(&self.sql, end_char);
        if start_byte >= end_byte {
            return None;
        }
        Some(highlight::NameGlow {
            start_byte,
            end_byte,
            alpha,
        })
    }

    fn sync_inspector_linger(&mut self, open: bool, t: f32) {
        if open {
            let replace = match (&self.inspector, &self.inspector_linger) {
                (Some(live), Some(held)) => live.title != held.title || live.body != held.body,
                (Some(_), None) => true,
                _ => false,
            };
            if replace {
                self.inspector_linger = self.inspector.clone();
            }
        } else if t <= 0.02 {
            self.inspector_linger = None;
        }
    }

    /// Quote `name` and insert it at the saved caret. Opens the editor.
    fn insert_column(&mut self, name: &str) {
        let bounds = self.sql_cursor.map(|range| {
            let [start, end] = range.sorted();
            (start.index, end.index)
        });
        let (sql, index, span) = insert_ident(&self.sql, bounds, name);
        self.sql = sql;
        self.sql_cursor = Some(egui::text::CCursorRange::one(egui::text::CCursor::new(
            index,
        )));
        self.editor_open = true;
        self.focus_sql = true;
        if self.motion {
            self.name_flash = Some(NameFlash {
                started: None,
                start_char: span.start,
                end_char: span.end,
            });
        } else {
            self.name_flash = None;
        }
    }

    fn apply_query(&mut self, r: QueryResult) {
        let status = format!(
            "✓ query  ·  {} cols  ·  {} rows  ·  {} ms",
            r.columns.len(),
            r.rows.len(),
            r.elapsed_ms
        );
        self.result = Some(r);
        if !self.keep_file_total {
            self.show_file_total = false;
        }
        self.inspector = None;
        self.mark_ready(status);
    }

    fn run_describe(&mut self) {
        let Some(path) = self.open_path.clone() else {
            self.fail_now(format!(
                "open a data file first ({})",
                crate::tree::DATA_KINDS
            ));
            return;
        };
        if !FolderTree::is_tabular(&path) {
            self.fail_now("Describe table needs a tabular file open".into());
            return;
        }
        self.inspector = None;
        self.switch_tab(GridTab::Profile);
        let sheet = self.sheet_for(&path);
        self.start_job(JobKind::Describe {
            path,
            derive_columns: self.derive_columns,
            sheet,
        });
    }

    fn apply_describe(&mut self, r: QueryResult, summary: String) {
        let status = format!("✓ {summary}  ·  {} ms", r.elapsed_ms);
        self.profile = Some(r);
        self.profile_summary = summary;
        self.inspector = None;
        self.switch_tab(GridTab::Profile);
        self.mark_ready(status);
    }

    fn shown_result(&self) -> Option<&QueryResult> {
        match self.grid_tab {
            GridTab::Data => self.result.as_ref(),
            GridTab::Profile => self.profile.as_ref(),
        }
    }

    fn copy_results(&mut self, ctx: &egui::Context) {
        let Some(r) = self.shown_result() else {
            self.note_failed("no results to copy".into());
            return;
        };
        let status = format!(
            "copied {}×{} TSV to clipboard",
            r.columns.len(),
            r.rows.len()
        );
        ctx.copy_text(r.to_tsv());
        self.note_ready(status);
    }

    fn start_job(&mut self, kind: JobKind) {
        self.opening = match &kind {
            JobKind::Open { path, .. } => Some(path.clone()),
            JobKind::Sql { .. } | JobKind::Describe { .. } => None,
        };
        let (id, label) = self.runtime.submit(kind);
        self.inflight = Some(id);
        self.error_banner = None;
        self.screen = Screen::Loading { label };
    }

    /// Show `message` and drop any in-flight DuckDB work so it cannot overwrite it.
    fn fail_now(&mut self, message: String) {
        self.runtime.cancel();
        self.inflight = None;
        self.describe_after_open = false;
        self.raise_error(message);
    }

    /// Stop the running job. The grid keeps what it had.
    fn stop_job(&mut self) {
        // A result that has already arrived is worth more than stopping.
        self.poll_jobs();
        if self.inflight.is_none() {
            return;
        }
        self.runtime.cancel();
        self.inflight = None;
        self.describe_after_open = false;
        // The click highlighted the file being opened, but the grid still
        // shows the file that is open, if any.
        if let Some(path) = self.opening.take() {
            if self.tree.selected.as_ref() == Some(&path) {
                self.tree.selected = self.open_path.clone();
            }
        }
        self.screen = Screen::Ready {
            status: "stopped".into(),
        };
    }

    fn mark_ready(&mut self, status: String) {
        self.last_ok = status.clone();
        self.error_banner = None;
        self.screen = Screen::Ready { status };
    }

    fn raise_error(&mut self, message: String) {
        self.error_banner = Some(message);
        self.screen = Screen::Failed;
    }

    fn dismiss_error(&mut self) {
        self.error_banner = None;
        if !matches!(self.screen, Screen::Failed) {
            return;
        }
        if self.last_ok.is_empty() {
            self.screen = Screen::Idle;
        } else {
            self.screen = Screen::Ready {
                status: self.last_ok.clone(),
            };
        }
    }

    fn note_ready(&mut self, status: String) {
        if self.inflight.is_none() {
            self.last_ok = status.clone();
            self.screen = Screen::Ready { status };
        }
    }

    fn note_failed(&mut self, message: String) {
        if self.inflight.is_none() {
            self.raise_error(message);
        }
    }

    fn poll_jobs(&mut self) {
        loop {
            match self.runtime.try_recv() {
                Ok(jobs::JobEvent::Version(result)) => {
                    self.duckdb_checked = true;
                    self.duckdb_problem = result.as_ref().err().cloned();
                    self.duckdb_version = result.ok();
                    if let Some(problem) = self.duckdb_problem.clone() {
                        self.note_failed(problem);
                    }
                }
                Ok(jobs::JobEvent::Done { id, output }) => {
                    if self.inflight != Some(id) {
                        continue;
                    }
                    self.inflight = None;
                    self.apply_output(output);
                }
                Err(_) => break,
            }
        }
    }

    fn apply_output(&mut self, output: JobOutput) {
        match output {
            JobOutput::Open(outcome) => self.apply_open(outcome),
            JobOutput::Sql(Ok(result)) => self.apply_query(result),
            JobOutput::Sql(Err(message)) => self.raise_error(message),
            JobOutput::Describe(Ok((result, summary))) => self.apply_describe(result, summary),
            JobOutput::Describe(Err(message)) => self.raise_error(message),
        }
    }

    #[cfg(test)]
    fn wait_until_settled(&mut self) {
        let deadline = std::time::Instant::now() + Duration::from_secs(120);
        while self.inflight.is_some() && std::time::Instant::now() < deadline {
            self.poll_jobs();
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl eframe::App for ParqApp {
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        self.save_prefs(storage);
    }

    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        if !self.theme_applied || self.theme_dirty {
            theme::set_look(self.look);
            theme::apply_theme(ctx);
            self.theme_applied = true;
            self.theme_dirty = false;
        }
        if self.theme_save_now {
            // Write now, not on the 30 s autosave or a clean exit, so a kill cannot lose the choice.
            self.theme_save_now = false;
            if let Some(storage) = frame.storage_mut() {
                self.save_prefs(storage);
                storage.flush();
            }
        }
        self.poll_jobs();
        self.stamp_motion(ctx);
        self.take_drops(ctx);
        if ctx.input_mut(|input| input.consume_key(egui::Modifiers::COMMAND, egui::Key::F)) {
            self.tree.focus_filter();
        }
        if matches!(self.screen, Screen::Loading { .. }) || !self.duckdb_checked {
            ctx.request_repaint_after(Duration::from_millis(50));
        }

        // ── Top bar ──────────────────────────────────────────────────────
        egui::TopBottomPanel::top("top")
            .frame(
                egui::Frame::new()
                    .fill(theme::bg_panel())
                    .inner_margin(egui::Margin::symmetric(12, 8)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.heading(
                        egui::RichText::new("parqview")
                            .color(theme::accent())
                            .strong(),
                    );
                    ui.label(
                        egui::RichText::new("parquet · csv · json · jsonl · xlsx · arrow · sql")
                            .small()
                            .color(theme::text_muted()),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.menu_button("View", |ui| {
                            ui.set_min_width(180.0);
                            ui.checkbox(&mut self.show_schema, "Schema panel");
                            ui.checkbox(&mut self.motion, "Motion")
                                .on_hover_text("Short transitions. Turn off for a still window.");
                            let mut derive_on = self.derive_columns;
                            if ui
                                .checkbox(&mut derive_on, "Derive columns")
                                .on_hover_text(
                                    "Detect currency and numeric strings. Refreshes the open file.",
                                )
                                .changed()
                            {
                                self.set_derive_columns(derive_on);
                            }
                            ui.separator();
                            ui.label(
                                egui::RichText::new("Theme")
                                    .small()
                                    .color(theme::text_muted()),
                            );
                            for look in theme::THEMES {
                                if ui.radio(self.look == look, look.name()).clicked()
                                    && self.look != look
                                {
                                    self.look = look;
                                    self.saved_look = look;
                                    self.theme_dirty = true;
                                    self.theme_save_now = true;
                                }
                            }
                        })
                        .response
                        .on_hover_text("Schema panel, motion, and derived columns");
                        ui.add(
                            egui::DragValue::new(&mut self.preview_limit)
                                .range(1..=50_000)
                                .prefix("limit ")
                                .speed(5.0),
                        );
                        if let Some(ver) = &self.duckdb_version {
                            ui.label(
                                egui::RichText::new(format!("DuckDB {ver}"))
                                    .small()
                                    .color(theme::ok()),
                            )
                            .on_hover_text("DuckDB CLI is available on PATH");
                        } else if let Some(problem) = &self.duckdb_problem {
                            ui.label(
                                egui::RichText::new("⚠️ DuckDB not ready")
                                    .small()
                                    .color(theme::err()),
                            )
                            .on_hover_text(problem);
                        } else {
                            ui.label(
                                egui::RichText::new("checking duckdb…")
                                    .small()
                                    .color(theme::text_muted()),
                            );
                        }
                    });
                });
            });

        // ── Status ───────────────────────────────────────────────────────
        egui::TopBottomPanel::bottom("status")
            .exact_height(28.0)
            .frame(
                egui::Frame::new()
                    .fill(theme::bg_panel())
                    .inner_margin(egui::Margin::symmetric(12, 4)),
            )
            .show(ctx, |ui| {
                let motion_on = self.motion;
                let bolt = motion::zap(ui.ctx(), motion_on, &mut self.run_at);
                let mut stop = false;
                ui.horizontal(|ui| match &self.screen {
                    Screen::Idle => {
                        ui.colored_label(theme::text_muted(), IDLE_HINT_FOR_TEST);
                    }
                    Screen::Loading { label } => {
                        let color = motion::tint(theme::accent(), bolt);
                        ui.add(egui::Spinner::new().size(12.0).color(color));
                        ui.colored_label(color, label);
                        stop = ui
                            .small_button("Stop")
                            .on_hover_text(
                                "Stop this job (Esc). DuckDB restarts, so temporary tables are lost.",
                            )
                            .clicked();
                    }
                    Screen::Ready { status } => {
                        let color = motion::tint(theme::ok(), bolt);
                        let (marked, rest) = crate::icons::split_status_mark(status);
                        if marked {
                            let (rect, _) = ui
                                .allocate_exact_size(egui::vec2(12.0, 14.0), egui::Sense::hover());
                            crate::icons::paint_check(ui.painter(), rect.center(), 9.0, color);
                            ui.add_space(-2.0);
                        }
                        ui.colored_label(color, rest);
                    }
                    Screen::Failed => {
                        ui.colored_label(motion::tint(theme::err(), bolt), "failed");
                    }
                });
                if stop {
                    self.stop_job();
                }
            });

        // ── SQL editor ───────────────────────────────────────────────────
        let fold = motion::fade(
            ctx,
            self.motion,
            egui::Id::new("editor_fold"),
            self.editor_open,
        );
        let sql_id = egui::Id::new("sql_panel");
        let open_h = egui::containers::panel::PanelState::load(ctx, sql_id)
            .map(|state| state.rect.height())
            .filter(|h| *h > 70.0)
            .unwrap_or(180.0);
        let panel_h = SQL_BAR_H + (open_h - SQL_BAR_H) * fold;
        let sql_frame = egui::Frame::new()
            .fill(theme::bg())
            .inner_margin(egui::Margin::same(10));
        let sql_panel = if fold > 0.02 && fold < 0.98 {
            egui::TopBottomPanel::bottom(sql_id.with("slide"))
                .exact_height(panel_h)
                .frame(sql_frame)
        } else if fold >= 0.98 {
            egui::TopBottomPanel::bottom(sql_id)
                .resizable(true)
                .default_height(180.0)
                .min_height(100.0)
                .frame(sql_frame)
        } else {
            egui::TopBottomPanel::bottom(sql_id.with("collapsed"))
                .exact_height(SQL_BAR_H)
                .frame(sql_frame)
        };
        let mut restore_sql = None;
        sql_panel.show(ctx, |ui| {
            let mut run_rect = egui::Rect::NOTHING;
            let _toolbar = ui.horizontal(|ui| {
                if motion::sql_toggle(ui, self.motion, self.editor_open)
                    .on_hover_text(if self.editor_open {
                        "Hide the editor"
                    } else {
                        "Show the editor"
                    })
                    .clicked()
                {
                    self.editor_open = !self.editor_open;
                }
                let run = motion::button(ui, self.motion, motion::ButtonKind::Primary, "▶  Run")
                    .on_hover_text("Ctrl+Enter");
                run_rect = run.rect;
                if run.clicked()
                    || ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Enter))
                {
                    self.run_at = Some(ui.input(|i| i.time));
                    self.run_sql();
                }
                if motion::button(
                    ui,
                    self.motion,
                    motion::ButtonKind::Normal,
                    "Describe table",
                )
                .on_hover_text(
                    "Grain detection + column profiles (coverage, uniqueness, quantiles)",
                )
                .clicked()
                {
                    self.run_describe();
                }
                if motion::button(
                    ui,
                    self.motion,
                    motion::ButtonKind::Normal,
                    "SELECT * LIMIT …",
                )
                .on_hover_text("Reset SQL for current data file (includes derived cols)")
                .clicked()
                {
                    if let Some(p) = &self.open_path {
                        if FolderTree::is_tabular(p) {
                            self.sql =
                                derive::select_star_from("data", &self.derived, self.preview_limit);
                            self.sql_cursor = None;
                            self.focus_sql = false;
                        }
                    }
                }
                if motion::button(ui, self.motion, motion::ButtonKind::Normal, "Clear").clicked() {
                    self.sql.clear();
                    self.sql_cursor = None;
                    self.focus_sql = false;
                }
                if !self.history.is_empty() {
                    let combo = egui::ComboBox::from_id_salt("sql_history")
                        .selected_text("History")
                        .width(110.0)
                        .show_ui(ui, |ui| {
                            for (i, sql) in self.history.iter().enumerate().rev() {
                                if ui
                                    .selectable_label(self.sql.trim() == sql, preview_line(sql))
                                    .clicked()
                                {
                                    restore_sql = Some(i);
                                }
                            }
                        });
                    combo
                        .response
                        .on_hover_text("Restore a previous statement into the editor");
                }
            });
            if let Some(t) = motion::zap(ui.ctx(), self.motion, &mut self.run_at) {
                // Soft glow around Run. The bolt (`paint_bolt`) is kept for later.
                motion::paint_glow(ui.painter(), run_rect, t);
            }
            if fold > 0.12 {
                ui.scope(|ui| {
                    ui.set_opacity(((fold - 0.12) / 0.88).clamp(0.0, 1.0));
                    ui.add_space(4.0);
                    let mut paint = std::mem::take(&mut self.sql_paint);
                    let focus_sql = self.focus_sql;
                    let placed = self.sql_cursor;
                    let glow = self.editor_glow(ui.ctx());
                    let mut saved_cursor = None;
                    egui::ScrollArea::vertical()
                        .id_salt("sql_editor_scroll")
                        .auto_shrink([false, false])
                        .max_height(ui.available_height())
                        .show(ui, |ui| {
                            let mut layouter = |ui: &egui::Ui, text: &str, wrap: f32| {
                                highlight::galley(&mut paint, ui, text, wrap, glow)
                            };
                            let mut output = egui::TextEdit::multiline(&mut self.sql)
                                .id(egui::Id::new("parqview_sql_editor"))
                                .desired_width(f32::INFINITY)
                                .desired_rows(6)
                                .font(egui::TextStyle::Monospace)
                                .frame(true)
                                .hint_text("SELECT * FROM 'file.parquet' LIMIT 100")
                                .layouter(&mut layouter)
                                .show(ui);
                            if focus_sql {
                                output.response.request_focus();
                                if let Some(range) = placed {
                                    output.state.cursor.set_char_range(Some(range));
                                }
                                output.state.store(ui.ctx(), output.response.id);
                            } else if let Some(range) = output.cursor_range {
                                saved_cursor = Some(range.as_ccursor_range());
                            }
                        });
                    self.sql_paint = paint;
                    if focus_sql {
                        self.focus_sql = false;
                    } else if let Some(range) = saved_cursor {
                        self.sql_cursor = Some(range);
                    }
                });
            }
        });
        if let Some(i) = restore_sql {
            if let Some(sql) = self.history.get(i) {
                self.sql = sql.clone();
                self.sql_cursor = None;
                self.focus_sql = false;
            }
        }

        // ── Left: folder tree ────────────────────────────────────────────
        egui::SidePanel::left("tree_panel")
            .resizable(true)
            .default_width(250.0)
            .min_width(180.0)
            .frame(theme::panel_frame())
            .show(ctx, |ui| {
                theme::section_label(ui, "Files");
                ui.label(
                    egui::RichText::new(".parquet  .csv  .json  .jsonl  .sql")
                        .small()
                        .color(theme::text_muted()),
                );
                ui.label(
                    egui::RichText::new("Σ .sql → click to load")
                        .small()
                        .color(theme::text_muted()),
                );
                ui.add_space(4.0);
                let avail = ui.available_height();
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), avail),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        if let Some(act) = self.tree.ui(ui, self.motion) {
                            match act {
                                TreeAction::OpenData(p) => self.open_data_file(p),
                                TreeAction::LoadSql(p) => self.load_sql_file(p),
                                TreeAction::SelectStar(p) => self.use_select_star(&p),
                            }
                        }
                    },
                );
            });

        // ── Right: schema ────────────────────────────────────────────────
        let mut insert_name = None;
        let schema_t = motion::fade(
            ctx,
            self.motion,
            egui::Id::new("schema_slide"),
            self.show_schema,
        );
        if schema_t > 0.02 {
            let schema_id = egui::Id::new("schema_panel");
            let full = egui::containers::panel::PanelState::load(ctx, schema_id)
                .map(|state| state.rect.width())
                .filter(|w| *w >= 160.0)
                .unwrap_or(240.0);
            let panel = if schema_t < 0.98 {
                egui::SidePanel::right(schema_id.with("slide"))
                    .resizable(false)
                    .exact_width((full * schema_t).max(1.0))
                    .frame(theme::panel_frame())
            } else {
                egui::SidePanel::right(schema_id)
                    .resizable(true)
                    .default_width(240.0)
                    .min_width(180.0)
                    .max_width(420.0)
                    .frame(theme::panel_frame())
            };
            panel.show(ctx, |ui| {
                if schema_t < 0.98 {
                    ui.set_opacity(schema_t);
                }
                    theme::section_label(ui, "Schema");
                    if let Some(path) = &self.open_path {
                        ui.label(
                            egui::RichText::new(
                                path.file_name().and_then(|s| s.to_str()).unwrap_or("file"),
                            )
                            .monospace()
                            .color(theme::text()),
                        );
                        if let Some(n) = self.total_rows {
                            ui.label(
                                egui::RichText::new(format!("{n} rows"))
                                    .small()
                                    .color(theme::text_muted()),
                            );
                        }
                    } else {
                        ui.weak("Select a data file");
                    }
                    ui.separator();

                    egui::ScrollArea::vertical()
                        .id_salt("schema_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            if let Some(schema) = &self.schema {
                                for row in &schema.rows {
                                    if row.len() >= 2 {
                                        let Some(col_name) = row[0].as_str() else {
                                            continue;
                                        };
                                        let col_type = row[1].as_str().unwrap_or("");
                                        let derived_col =
                                            self.derived.iter().find(|d| d.name == col_name);

                                        let type_str: &str = if let Some(d) = derived_col {
                                            d.data_type_label()
                                        } else {
                                            col_type
                                        };
                                        let tip = if let Some(d) = derived_col {
                                            let num_badge =
                                                if d.is_numeric() { " [num]" } else { "" };
                                            format!(
                                                "Click to insert into the SQL editor\n{}{}\nType: {}\nNote: {}",
                                                d.name,
                                                num_badge,
                                                d.data_type_label(),
                                                d.note
                                            )
                                        } else {
                                            format!(
                                                "{col_name}\n{type_str}\n\nClick to insert into the SQL editor"
                                            )
                                        };
                                        let row_w = ui.available_width();
                                        let response = ui
                                            .horizontal(|ui| {
                                                ui.set_max_width(row_w);
                                                ui.spacing_mut().item_spacing.x = 8.0;
                                                let name = ui.add(
                                                    egui::Label::new(
                                                        egui::RichText::new(col_name)
                                                            .color(theme::text()),
                                                    )
                                                    .truncate()
                                                    .sense(egui::Sense::click()),
                                                );
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(
                                                        egui::Align::Center,
                                                    ),
                                                    |ui| {
                                                        ui.add(
                                                            egui::Label::new(
                                                                egui::RichText::new(type_str)
                                                                    .monospace()
                                                                    .size(theme::SIZE_SMALL)
                                                                    .color(if derived_col.is_some() {
                                                                        theme::accent()
                                                                    } else {
                                                                        theme::text_muted()
                                                                    }),
                                                            )
                                                            .truncate(),
                                                        )
                                                    },
                                                );
                                                name
                                            })
                                            .inner
                                            .on_hover_text(tip);
                                        if response.clicked() {
                                            insert_name = Some(col_name.to_string());
                                        }
                                        ui.add_space(2.0);
                                    }
                                }
                            } else {
                                ui.weak("No schema");
                            }
                        });
                });
        }
        if let Some(name) = insert_name {
            self.insert_column(&name);
        }

        // ── Center: results (horizontal + vertical scroll) ───────────────
        let mut sort_col = None;
        let mut copied = None;
        let mut inspect = None;
        let mut close_inspector = false;
        let mut dismiss_banner = false;
        let mut clear_sort = false;
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(theme::bg())
                    .inner_margin(egui::Margin::same(12)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let previous = self.grid_tab;
                    tab_button(ui, &mut self.grid_tab, GridTab::Data, "Data", self.motion);
                    tab_button(ui, &mut self.grid_tab, GridTab::Profile, "Profile", self.motion);
                    paint_tab_slide(ui, self.grid_tab, self.motion);
                    if self.grid_tab != previous {
                        self.inspector = None;
                        self.tab_at = Some(ui.input(|i| i.time));
                        self.tab_fade_pending = false;
                    }
                    match self.grid_tab {
                        GridTab::Data => {
                            if let Some(r) = &self.result {
                                let hint_str = results_summary(
                                    r.columns.len(),
                                    r.rows.len(),
                                    self.show_file_total.then_some(self.total_rows).flatten(),
                                );
                                ui.label(
                                    egui::RichText::new(hint_str)
                                        .small()
                                        .color(theme::text_muted()),
                                )
                                .on_hover_text(format!("Executed SQL:\n{}", r.sql));
                            }
                        }
                        GridTab::Profile => {
                            if let Some(r) = &self.profile {
                                let hint_str =
                                    results_summary(r.columns.len(), r.rows.len(), None);
                                ui.label(
                                    egui::RichText::new(hint_str)
                                        .small()
                                        .color(theme::text_muted()),
                                )
                                .on_hover_text(self.profile_summary.clone());
                            }
                        }
                    }
                    let refresh_tip = match self.grid_tab {
                        GridTab::Data => "Re-preview open file",
                        GridTab::Profile => "Describe the open file again",
                    };
                    if motion::button(ui, self.motion, motion::ButtonKind::Small, "Refresh")
                        .on_hover_text(refresh_tip)
                        .clicked()
                    {
                        match self.grid_tab {
                            GridTab::Data => {
                                if let Some(p) = self.open_path.clone() {
                                    if FolderTree::is_tabular(&p) {
                                        self.open_data_file(p);
                                    }
                                }
                            }
                            GridTab::Profile => self.run_describe(),
                        }
                    }
                    if !self.sort.is_empty()
                        && motion::button(ui, self.motion, motion::ButtonKind::Small, "Clear sort")
                            .on_hover_text("Remove the header sort and rerun the statement")
                            .clicked()
                    {
                        clear_sort = true;
                    }
                    let copy = motion::button(ui, self.motion, motion::ButtonKind::Small, "Copy")
                        .on_hover_text("Copy this grid as TSV");
                    if let Some(alpha) =
                        motion::check_flash(ui.ctx(), self.motion, &mut self.copy_flash_at)
                    {
                        let c = egui::pos2(copy.rect.right() + 9.0, copy.rect.center().y);
                        crate::icons::paint_check(
                            ui.painter(),
                            c,
                            10.0,
                            theme::ok().gamma_multiply(alpha),
                        );
                        ui.add_space(14.0);
                    }
                    if copy.clicked() {
                        self.copy_results(ctx);
                        self.copy_flash_at = Some(ui.input(|i| i.time));
                    }
                });
                ui.add_space(6.0);

                let mut sheet_pick = None;
                if self.grid_tab == GridTab::Data && !self.sheets.is_empty() {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        for name in &self.sheets {
                            let on = self.sheet.as_deref() == Some(name.as_str());
                            if ui.selectable_label(on, name).clicked() && !on {
                                sheet_pick = Some(name.clone());
                            }
                        }
                    });
                    ui.add_space(4.0);
                }
                if let Some(name) = sheet_pick {
                    self.sheet = Some(name);
                    if let Some(path) = self.open_path.clone() {
                        self.open_data_file(path);
                    }
                }

                let banner_open = self.error_banner.is_some();
                let banner_t = motion::fade(
                    ui.ctx(),
                    self.motion,
                    egui::Id::new("error_banner_slide"),
                    banner_open,
                );
                if let Some(message) = &self.error_banner {
                    if error_banner_ui(ui, message, banner_t) {
                        dismiss_banner = true;
                    }
                }

                self.stamp_tab_fade(ui.input(|i| i.time));
                let tab_opacity = self.tab_opacity(ui.ctx());
                let inspector_open = self.inspector.is_some();
                let inspector_t = motion::fade(
                    ui.ctx(),
                    self.motion,
                    egui::Id::new("inspector_slide"),
                    inspector_open,
                );
                self.sync_inspector_linger(inspector_open, inspector_t);
                ui.set_opacity(tab_opacity);

                let tab = self.grid_tab;
                let shown = if tab == GridTab::Data {
                    self.result.as_ref()
                } else {
                    self.profile.as_ref()
                };
                let Some(result) = shown else {
                    ui.vertical_centered(|ui| {
                        ui.add_space(40.0);
                        if let Screen::Loading { label } = &self.screen {
                            ui.add(egui::Spinner::new().size(28.0).color(theme::accent()));
                            ui.add_space(8.0);
                            ui.label(
                                egui::RichText::new(label)
                                    .size(16.0)
                                    .color(theme::accent()),
                            );
                        } else if tab == GridTab::Profile {
                            ui.label(
                                egui::RichText::new("No profile yet")
                                    .size(16.0)
                                    .color(theme::text_muted()),
                            );
                            ui.label(
                                egui::RichText::new(
                                    "Describe table profiles the open file. The data grid stays on the Data tab.",
                                )
                                .small()
                                .color(theme::text_muted()),
                            );
                        } else {
                            ui.label(
                                egui::RichText::new("No results yet")
                                    .size(16.0)
                                    .color(theme::text_muted()),
                            );
                            ui.label(
                                egui::RichText::new(
                                    "Pick a data file, or write SQL and Run · Describe table fills the Profile tab",
                                )
                                .small()
                                .color(theme::text_muted()),
                            );
                        }
                    });
                    return;
                };

                if result.columns.is_empty() {
                    ui.weak("(empty result set)");
                    return;
                }

                let text_height = egui::TextStyle::Body.resolve(ui.style()).size + 6.0;
                let schema_types = schema_type_map(self.schema.as_ref());
                let numeric: Vec<bool> = (0..result.columns.len())
                    .map(|i| {
                        column_right_aligned(
                            result,
                            i,
                            schema_types.get(result.columns[i].as_str()).copied(),
                        )
                    })
                    .collect();
                let cols = &result.columns;
                let rows = &result.rows;
                let drawer_h = if inspector_open || inspector_t > 0.02 {
                    176.0 * inspector_t
                } else {
                    0.0
                };
                let avail_h = (ui.available_height() - drawer_h).max(80.0);
                let index_w = 52.0_f32;
                let col_widths = column_widths(ui, result, tab == GridTab::Data);
                let table_w = index_w
                    + col_widths.iter().sum::<f32>()
                    + 14.0 * cols.len() as f32;
                let sortable = tab == GridTab::Data;
                let scroll_id = if sortable {
                    "results_hscroll"
                } else {
                    "profile_hscroll"
                };

                // Independent horizontal scroll for wide results.
                egui::ScrollArea::horizontal()
                    .id_salt(scroll_id)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.set_min_width(table_w.max(ui.available_width()));
                        ui.spacing_mut().item_spacing.x = 14.0;
                        let table = TableBuilder::new(ui)
                            .striped(true)
                            .resizable(true)
                            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                            .column(Column::exact(index_w).resizable(false))
                            .columns(
                                Column::initial(COL_MIN)
                                    .at_least(48.0)
                                    .clip(true)
                                    .resizable(true),
                                0,
                            );
                        let mut table = table;
                        for w in col_widths.iter() {
                            table = table.column(
                                Column::initial(*w).at_least(48.0).clip(true).resizable(true),
                            );
                        }
                        table
                            .vscroll(true)
                            .min_scrolled_height(avail_h - 8.0)
                            .max_scroll_height(avail_h - 8.0)
                            .header(28.0, |mut header| {
                                header.col(|ui| {
                                    let r = ui.max_rect();
                                    let full = egui::Rect::from_x_y_ranges(
                                        ui.clip_rect().x_range(),
                                        r.y_range(),
                                    );
                                    ui.painter().rect_filled(full, 0.0, theme::header_bg());

                                                                        ui.label(
                                        egui::RichText::new("#")
                                            .family(theme::semibold())
                                            .color(theme::text_muted()),
                                    )
                                    .on_hover_text("Row in this result");
                                });
                                for (ci, c) in cols.iter().enumerate() {
                                    header.col(|ui| {
                                                                                let right = numeric[ci];
                                        if !sortable {
                                            if right {
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(egui::Align::Center),
                                                    |ui| {
                                                        ui.label(
                                                            egui::RichText::new(c.as_str())
                                                                .family(theme::semibold())
                                                                .color(theme::header()),
                                                        );
                                                    },
                                                );
                                                return;
                                            }
                                            ui.label(
                                                egui::RichText::new(c.as_str())
                                                    .family(theme::semibold())
                                                    .color(theme::header()),
                                            );
                                            return;
                                        }
                                        let label = format!("{c}{}", sort_mark(&self.sort, c));
                                        let button = egui::Button::new(
                                            egui::RichText::new(label)
                                                .family(theme::semibold())
                                                .color(theme::header()),
                                        )
                                        .frame(false);
                                        let response = if right {
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| ui.add(button),
                                            )
                                            .inner
                                        } else {
                                            ui.add(button)
                                        };
                                        if response
                                            .on_hover_text(sort_hover(&self.sort, c))
                                            .clicked()
                                        {
                                            let shift = ui.input(|i| i.modifiers.shift);
                                            sort_col = Some((c.clone(), shift));
                                        }
                                    });
                                }
                            })
                            .body(|body| {
                                body.rows(text_height, rows.len(), |mut row| {
                                    let r = row.index();
                                    row.col(|ui| {
                                                                                ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                ui.label(
                                                    egui::RichText::new((r + 1).to_string())
                                                        .small()
                                                        .monospace()
                                                        .color(theme::text_muted()),
                                                );
                                            },
                                        );
                                    });
                                    for (col_i, cell) in rows[r].iter().enumerate() {
                                        row.col(|ui| {
                                                                                        let (display, color) = cell_face(cell);
                                            let label = egui::Label::new(
                                                egui::RichText::new(display)
                                                    .color(color)
                                                    .monospace(),
                                            )
                                            .truncate()
                                            .sense(egui::Sense::click());
                                            let response = if numeric[col_i] {
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(
                                                        egui::Align::Center,
                                                    ),
                                                    |ui| ui.add(label),
                                                )
                                                .inner
                                            } else {
                                                ui.add(label)
                                            };
                                            let open_drawer = cell_needs_drawer(cell);
                                            if response.clicked() {
                                                copied = Some(cell_copy_text(cell));
                                                if open_drawer {
                                                    inspect = Some(Inspector {
                                                        title: format!(
                                                            "row {} · {}",
                                                            r + 1,
                                                            cols[col_i]
                                                        ),
                                                        body: cell_hover(cell).into_owned(),
                                                    });
                                                }
                                            }
                                            show_cell_tooltip(
                                                &response,
                                                cell_hover(cell).as_ref(),
                                                if open_drawer {
                                                    "Click to copy and inspect"
                                                } else {
                                                    "Click to copy"
                                                },
                                            );
                                        });
                                    }
                                });
                            });
                    });
                let shown = inspect.clone().or_else(|| self.inspector.clone()).or_else(|| {
                    if inspector_t > 0.02 {
                        self.inspector_linger.clone()
                    } else {
                        None
                    }
                });
                if let Some(ins) = shown {
                    ui.add_space(6.0 * inspector_t);
                    ui.scope(|ui| {
                        ui.multiply_opacity(inspector_t);
                        egui::Frame::new()
                            .fill(theme::bg_raised())
                            .stroke(egui::Stroke::new(1.0_f32, theme::border()))
                            .inner_margin(egui::Margin::same(8))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new(&ins.title)
                                            .strong()
                                            .color(theme::accent()),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if ui.small_button("Close").clicked() {
                                                close_inspector = true;
                                            }
                                        },
                                    );
                                });
                                egui::ScrollArea::vertical()
                                    .id_salt("cell_inspector")
                                    .max_height(120.0 * inspector_t.clamp(0.2, 1.0))
                                    .auto_shrink([false, false])
                                    .show(ui, |ui| {
                                        ui.label(egui::RichText::new(&ins.body).monospace());
                                    });
                            });
                    });
                }
            });
        if close_inspector {
            self.inspector = None;
        }
        if let Some(ins) = inspect {
            self.inspector = Some(ins);
        }
        if let Some(text) = copied {
            let note = format!("copied {}", preview_line(&text));
            ctx.copy_text(text);
            self.note_ready(note);
        }
        if let Some((column, shift)) = sort_col {
            self.sort_by_header(column, shift);
        }
        if clear_sort {
            self.clear_header_sort();
        }
        if dismiss_banner {
            self.dismiss_error();
        }
        paint_drop_target(ctx);

        // Last, so a menu or the file filter that is open gets Escape first.
        if self.inflight.is_some()
            && !ctx.memory(|mem| mem.any_popup_open())
            && ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.stop_job();
        }
    }
}

enum DropChoice {
    Root,
    OpenData,
    LoadSql,
    Reject,
}

fn classify_drop(path: &std::path::Path) -> DropChoice {
    if path.is_dir() {
        DropChoice::Root
    } else if FolderTree::is_sql(path) {
        DropChoice::LoadSql
    } else if FolderTree::is_tabular(path) {
        DropChoice::OpenData
    } else {
        DropChoice::Reject
    }
}

fn paint_drop_target(ctx: &egui::Context) {
    let hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());
    if !hovering {
        return;
    }
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Foreground,
        egui::Id::new("drop_target"),
    ));
    let rect = ctx.screen_rect();
    painter.rect_filled(rect, 0.0, theme::accent().gamma_multiply(0.14));
    painter.rect_stroke(
        rect.shrink(10.0),
        8.0,
        egui::Stroke::new(2.0_f32, theme::accent()),
        egui::StrokeKind::Inside,
    );
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        "Drop a file or folder",
        egui::FontId::proportional(22.0),
        theme::text(),
    );
}

/// Full error above the grid. `t` slides it open. Returns true when dismissed.
fn error_banner_ui(ui: &mut egui::Ui, message: &str, t: f32) -> bool {
    if t <= 0.02 {
        return false;
    }
    let mut dismiss = false;
    ui.scope(|ui| {
        ui.set_opacity(t);
        egui::Frame::new()
            .fill(theme::bg_raised())
            .stroke(egui::Stroke::new(1.0_f32, theme::err()))
            .inner_margin(egui::Margin::same(8))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Error").strong().color(theme::err()));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("Dismiss").clicked() {
                            dismiss = true;
                        }
                    });
                });
                egui::ScrollArea::vertical()
                    .id_salt("error_banner")
                    .max_height(96.0 * t)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.label(
                            egui::RichText::new(message)
                                .monospace()
                                .color(theme::text()),
                        );
                    });
            });
    });
    ui.add_space(6.0 * t);
    dismiss
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SortKey {
    column: String,
    descending: bool,
}

/// Header click. `shift` adds or edits a secondary key.
///
/// Shift before any sort is just the first sort. A plain click sorts by that
/// column alone. Shift-click on the secondary key goes ascending, descending,
/// then off, and leaves the primary key as it was.
fn next_sort(keys: &[SortKey], column: &str, shift: bool) -> Vec<SortKey> {
    let key = |descending| SortKey {
        column: column.to_string(),
        descending,
    };
    if !shift || keys.is_empty() {
        let descending = match keys {
            [only] if only.column == column => !only.descending,
            [primary, _] if primary.column == column => !primary.descending,
            _ => false,
        };
        return vec![key(descending)];
    }
    if let Some(index) = keys.iter().position(|k| k.column == column) {
        let mut next = keys.to_vec();
        if index == 0 {
            next[0].descending = !next[0].descending;
            return next;
        }
        if next[index].descending {
            next.remove(index);
        } else {
            next[index].descending = true;
        }
        return next;
    }
    let mut next = keys.to_vec();
    if next.len() == 1 {
        next.push(key(false));
    } else {
        next[1] = key(false);
    }
    next
}

fn sort_mark(keys: &[SortKey], column: &str) -> String {
    let Some(index) = keys.iter().position(|k| k.column == column) else {
        return String::new();
    };
    let arrow = if keys[index].descending { "▼" } else { "▲" };
    if keys.len() == 1 {
        format!(" {arrow}")
    } else {
        format!(" {arrow}{}", index + 1)
    }
}

fn sort_hover(keys: &[SortKey], column: &str) -> &'static str {
    match (keys.len(), keys.iter().position(|k| k.column == column)) {
        (0, _) => "Click to sort",
        (1, Some(_)) => "Click reverses the sort",
        (1, None) => "Click sorts by this column only · Shift-click adds it as a secondary sort",
        (_, Some(0)) => {
            "Click sorts by this column only · Shift-click reverses it and keeps the secondary sort"
        }
        (_, Some(_)) => {
            "Click sorts by this column only · Shift-click reverses this secondary sort, then removes it"
        }
        _ => "Click sorts by this column only · Shift-click replaces the secondary sort",
    }
}

#[derive(Clone)]
struct Inspector {
    title: String,
    body: String,
}

/// Long text and JSON objects or arrays open the inspector. Short scalars do not.
fn cell_needs_drawer(cell: &Cell) -> bool {
    let Some(text) = cell.as_str() else {
        return false;
    };
    if text.contains('\n') || text.chars().count() > 120 {
        return true;
    }
    let trimmed = text.trim();
    (trimmed.starts_with('{') && trimmed.ends_with('}') && trimmed.len() >= 2)
        || (trimmed.starts_with('[') && trimmed.ends_with(']') && trimmed.len() >= 2)
}

/// ORDER BY the statement, then LIMIT. A trailing LIMIT is removed first so
/// the sort is not applied to an already truncated page.
///
/// The ORDER BY stays on that statement. Wrapping it as
/// `SELECT * FROM (SELECT open FROM data) ORDER BY "high"` hides every column
/// the select list left out, and DuckDB then reports that column missing.
fn sql_ordered(sql: &str, keys: &[SortKey], limit: u64) -> String {
    let body = order_body(sql);
    if body.is_empty() || keys.is_empty() {
        return body.to_string();
    }
    let order = keys
        .iter()
        .map(|key| {
            let dir = if key.descending { "DESC" } else { "ASC" };
            format!("{} {dir}", quote_ident(&key.column))
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!("{body} ORDER BY {order} LIMIT {limit}")
}

/// Statement with a trailing page limit removed, and with one of our own
/// sort wrappers peeled off so a second click replaces the sort.
fn sort_body(sql: &str) -> &str {
    let trimmed = sql.trim().trim_end_matches(';').trim();
    let core = match limit_cut(trimmed) {
        Some(cut) => trimmed[..cut].trim(),
        None => trimmed,
    };
    peel_our_sort(core).unwrap_or(core)
}

/// [`sort_body`] with one trailing top-level `ORDER BY` removed, so a header
/// click replaces the previous sort instead of stacking a second clause.
fn order_body(sql: &str) -> &str {
    strip_trailing_order(sort_body(sql))
}

fn strip_trailing_order(sql: &str) -> &str {
    match trailing_order_cut(sql) {
        Some(cut) => sql[..cut].trim(),
        None => sql,
    }
}

fn trailing_order_cut(sql: &str) -> Option<usize> {
    let bytes = sql.as_bytes();
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut i = 0;
    let mut cut = None;
    while i < bytes.len() {
        if let Some(q) = quote {
            if bytes[i] == q {
                if i + 1 < bytes.len() && bytes[i + 1] == q {
                    i += 2;
                    continue;
                }
                quote = None;
            }
            i += 1;
            continue;
        }
        match bytes[i] {
            b'\'' | b'"' => {
                quote = Some(bytes[i]);
                i += 1;
            }
            b'(' => {
                depth += 1;
                i += 1;
            }
            b')' => {
                depth -= 1;
                i += 1;
            }
            _ if depth == 0
                && keyword_at(sql, i, "order")
                && order_tail_is_only_order(&sql[i..]) =>
            {
                cut = Some(i);
                i += 5;
            }
            _ => i += 1,
        }
    }
    cut
}

/// True when `tail` is `ORDER BY ...` through the end of the statement.
/// `SELECT order FROM data` is not, because `FROM` follows the word.
fn order_tail_is_only_order(tail: &str) -> bool {
    let bytes = tail.as_bytes();
    let mut i = "order".len();
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if !keyword_at(tail, i, "by") {
        return false;
    }
    i += "by".len();
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        if let Some(q) = quote {
            if bytes[i] == q {
                if i + 1 < bytes.len() && bytes[i + 1] == q {
                    i += 2;
                    continue;
                }
                quote = None;
            }
            i += 1;
            continue;
        }
        match bytes[i] {
            b'\'' | b'"' => {
                quote = Some(bytes[i]);
                i += 1;
            }
            b'(' => {
                depth += 1;
                i += 1;
            }
            b')' => {
                depth -= 1;
                i += 1;
            }
            _ if depth == 0 && is_clause_keyword(tail, i) => return false,
            _ => i += 1,
        }
    }
    true
}

fn is_clause_keyword(sql: &str, index: usize) -> bool {
    const WORDS: &[&str] = &[
        "except",
        "from",
        "group",
        "having",
        "intersect",
        "limit",
        "offset",
        "qualify",
        "select",
        "union",
        "where",
        "window",
    ];
    WORDS.iter().any(|word| keyword_at(sql, index, word))
}

fn peel_our_sort(sql: &str) -> Option<&str> {
    let prefix = "SELECT * FROM (";
    if !sql.starts_with(prefix) {
        return None;
    }
    let bytes = sql.as_bytes();
    let mut depth = 1i32;
    let mut in_str = false;
    let mut i = prefix.len();
    while i < bytes.len() {
        if in_str {
            if bytes[i] == b'\'' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                    i += 2;
                    continue;
                }
                in_str = false;
            }
            i += 1;
            continue;
        }
        match bytes[i] {
            b'\'' => {
                in_str = true;
                i += 1;
            }
            b'(' => {
                depth += 1;
                i += 1;
            }
            b')' => {
                depth -= 1;
                if depth == 0 {
                    let after = sql[i + 1..].trim_start();
                    if after.starts_with("AS pv_sort ORDER BY ") {
                        return Some(sql[prefix.len()..i].trim());
                    }
                    return None;
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn ident_needs_space(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch.is_alphabetic() || matches!(ch, '_' | '"' | '\'')
}

/// Insert a quoted identifier at a character range. `cursor` is the selection
/// in characters. `None` means the end of `sql`.
///
/// The index is the caret, in characters, after the inserted name.
/// The range is the quoted identifier itself, also in characters.
fn insert_ident(
    sql: &str,
    cursor: Option<(usize, usize)>,
    name: &str,
) -> (String, usize, std::ops::Range<usize>) {
    let ident = quote_ident(name);
    let mut chars: Vec<char> = sql.chars().collect();
    let len = chars.len();
    let (start, end) = match cursor {
        Some((anchor, head)) => (anchor.min(head).min(len), anchor.max(head).min(len)),
        None => (len, len),
    };
    let pad_before = start > 0 && ident_needs_space(chars[start - 1]);
    let pad_after = end < chars.len() && ident_needs_space(chars[end]);
    let mut inserted = String::new();
    if pad_before {
        inserted.push(' ');
    }
    let ident_start = start + usize::from(pad_before);
    inserted.push_str(&ident);
    let ident_end = ident_start + ident.chars().count();
    if pad_after {
        inserted.push(' ');
    }
    let inserted_chars: Vec<char> = inserted.chars().collect();
    let caret = start + inserted_chars.len();
    chars.splice(start..end, inserted_chars);
    (chars.into_iter().collect(), caret, ident_start..ident_end)
}

fn char_to_byte(text: &str, index: usize) -> usize {
    text.char_indices()
        .nth(index)
        .map(|(byte, _)| byte)
        .unwrap_or(text.len())
}

/// Peel one header-sort wrapper and keep a page limit. A body that already
/// ends in a top-level limit keeps it. Otherwise the preview limit is restored
/// so clearing the sort does not read the whole file.
fn sql_without_sort(sql: &str, limit: u64) -> String {
    let body = order_body(sql).trim();
    if body.is_empty() {
        return String::new();
    }
    if limit_cut(body).is_some() {
        body.to_string()
    } else {
        format!("{body} LIMIT {limit}")
    }
}

/// Byte index of a trailing top-level `LIMIT`/`OFFSET` clause, if the rest of
/// the statement is only that clause.
fn limit_cut(sql: &str) -> Option<usize> {
    let bytes = sql.as_bytes();
    let mut depth = 0i32;
    let mut in_str = false;
    let mut i = 0;
    let mut cut = None;
    while i < bytes.len() {
        if in_str {
            if bytes[i] == b'\'' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                    i += 2;
                    continue;
                }
                in_str = false;
            }
            i += 1;
            continue;
        }
        match bytes[i] {
            b'\'' => {
                in_str = true;
                i += 1;
            }
            b'(' => {
                depth += 1;
                i += 1;
            }
            b')' => {
                depth -= 1;
                i += 1;
            }
            _ if depth == 0 && (keyword_at(sql, i, "limit") || keyword_at(sql, i, "offset")) => {
                if tail_is_limit_clause(&sql[i..]) {
                    cut = Some(i);
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    cut
}

fn keyword_at(sql: &str, index: usize, word: &str) -> bool {
    let bytes = sql.as_bytes();
    let word = word.as_bytes();
    if index + word.len() > bytes.len() {
        return false;
    }
    if index > 0 && is_ident_byte(bytes[index - 1]) {
        return false;
    }
    let end = index + word.len();
    if end < bytes.len() && is_ident_byte(bytes[end]) {
        return false;
    }
    bytes[index..end].eq_ignore_ascii_case(word)
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn tail_is_limit_clause(tail: &str) -> bool {
    let words: Vec<&str> = tail.split_whitespace().collect();
    let is_uint = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let is_limit = |s: &str| s.eq_ignore_ascii_case("limit");
    let is_offset = |s: &str| s.eq_ignore_ascii_case("offset");
    match words.as_slice() {
        [a, n] if is_limit(a) && is_uint(n) => true,
        [a, n] if is_offset(a) && is_uint(n) => true,
        [a, n, b, m] if is_limit(a) && is_uint(n) && is_offset(b) && is_uint(m) => true,
        [a, n, b, m] if is_offset(a) && is_uint(n) && is_limit(b) && is_uint(m) => true,
        _ => false,
    }
}

/// Rows returned, plus the open file's row count when this grid is that file's preview.
fn results_summary(columns: usize, shown: usize, file_rows: Option<u64>) -> String {
    match file_rows {
        Some(total) => format!("{columns} × {shown} shown / {total} in file"),
        None => format!("{columns} × {shown}"),
    }
}

/// One tab in the Data/Profile switch. The fill is painted by [`paint_tab_slide`].
fn tab_button(
    ui: &mut egui::Ui,
    current: &mut GridTab,
    tab: GridTab,
    label: &str,
    motion_on: bool,
) {
    let selected = *current == tab;
    let font = egui::TextStyle::Button.resolve(ui.style());
    let color = if selected {
        theme::text()
    } else {
        theme::text_muted()
    };
    let galley = ui.painter().layout_no_wrap(label.to_owned(), font, color);
    let pad = egui::vec2(10.0, 3.0);
    let mut size = galley.size() + 2.0 * pad;
    size.y = size.y.max(ui.spacing().interact_size.y);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    ui.ctx().data_mut(|d| d.insert_temp(tab_rect_id(tab), rect));
    if resp.hovered() && !selected {
        let h = motion::hover(ui.ctx(), motion_on, resp.id.with("hover"), true);
        ui.painter()
            .rect_filled(rect, 5.0, theme::hover().gamma_multiply(0.6 * h));
    } else {
        motion::hover(ui.ctx(), motion_on, resp.id.with("hover"), false);
    }
    if resp.has_focus() {
        ui.painter().rect_stroke(
            rect,
            5.0,
            egui::Stroke::new(1.5_f32, theme::accent()),
            egui::StrokeKind::Inside,
        );
    }
    let pos = rect.center() - galley.size() * 0.5;
    ui.painter().galley(pos, galley, color);
    if resp.clicked() {
        *current = tab;
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand);
}

fn tab_rect_id(tab: GridTab) -> egui::Id {
    egui::Id::new("grid_tab_rect").with(tab == GridTab::Profile)
}

/// Highlight behind the active tab, sliding from the previous one.
fn paint_tab_slide(ui: &egui::Ui, current: GridTab, motion_on: bool) {
    let target = ui
        .ctx()
        .data(|d| d.get_temp::<egui::Rect>(tab_rect_id(current)));
    let Some(rect) =
        motion::slide_rect(ui.ctx(), motion_on, egui::Id::new("grid_tab_slide"), target)
    else {
        return;
    };
    // Painted over the tab fills but the labels were drawn before; redraw label on top.
    ui.painter().rect_filled(rect, 5.0, theme::bg_selected());
    ui.painter().rect_filled(
        egui::Rect::from_min_max(
            egui::pos2(rect.left() + 8.0, rect.bottom() - 2.0),
            egui::pos2(rect.right() - 8.0, rect.bottom()),
        ),
        1.0,
        theme::accent(),
    );
    let label = if current == GridTab::Data {
        "Data"
    } else {
        "Profile"
    };
    let font = egui::TextStyle::Button.resolve(ui.style());
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font, theme::text());
    ui.painter()
        .galley(rect.center() - galley.size() * 0.5, galley, theme::text());
}

/// Narrowest auto-sized column.
const COL_MIN: f32 = 56.0;
/// Widest auto-sized column. Longer values are truncated with a tooltip.
const COL_MAX: f32 = 420.0;
/// Rows sampled when sizing columns.
const COL_SAMPLE_ROWS: usize = 200;

/// Column widths from the header and a sample of the loaded rows.
/// Computed once per result and cached in egui memory, not per frame.
fn column_widths(ui: &egui::Ui, result: &QueryResult, sortable: bool) -> std::sync::Arc<Vec<f32>> {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    result.columns.hash(&mut hasher);
    result.rows.len().hash(&mut hasher);
    result.sql.hash(&mut hasher);
    sortable.hash(&mut hasher);
    let key = egui::Id::new("parqview.column_widths").with(hasher.finish());
    if let Some(hit) = ui
        .ctx()
        .data(|d| d.get_temp::<std::sync::Arc<Vec<f32>>>(key))
    {
        return hit;
    }
    let body_font = egui::TextStyle::Monospace.resolve(ui.style());
    let head_font = egui::FontId::new(
        egui::TextStyle::Button.resolve(ui.style()).size,
        theme::semibold(),
    );
    let widths: Vec<f32> = result
        .columns
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let header = ui.fonts(|f| {
                f.layout_no_wrap(name.clone(), head_font.clone(), theme::header())
                    .size()
                    .x
            }) + if sortable { 18.0 } else { 0.0 };
            let mut widest = header;
            for row in result.rows.iter().take(COL_SAMPLE_ROWS) {
                let Some(cell) = row.get(i) else { continue };
                let (text, _) = cell_face(cell);
                let w = ui.fonts(|f| {
                    f.layout_no_wrap(text, body_font.clone(), theme::text())
                        .size()
                        .x
                });
                widest = widest.max(w);
            }
            (widest + 4.0).clamp(COL_MIN, COL_MAX)
        })
        .collect();
    let widths = std::sync::Arc::new(widths);
    ui.ctx()
        .data_mut(|d| d.insert_temp(key, std::sync::Arc::clone(&widths)));
    widths
}

/// Column name to DuckDB type, from the DESCRIBE of the open file.
fn schema_type_map(schema: Option<&QueryResult>) -> std::collections::HashMap<&str, &str> {
    let mut map = std::collections::HashMap::new();
    if let Some(schema) = schema {
        for row in &schema.rows {
            if let (Some(name), Some(ty)) = (
                row.first().and_then(Cell::as_str),
                row.get(1).and_then(Cell::as_str),
            ) {
                map.insert(name, ty);
            }
        }
    }
    map
}

/// True for a DuckDB type whose values are numbers.
fn is_numeric_type_name(ty: &str) -> bool {
    let t = ty.trim().to_ascii_uppercase();
    if t.ends_with(']') || t.starts_with("STRUCT") || t.starts_with("MAP") || t.starts_with("UNION")
    {
        return false;
    }
    const NAMES: [&str; 15] = [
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
        "DECIMAL",
        "NUMERIC",
    ];
    NAMES
        .iter()
        .any(|n| t == *n || t.starts_with(&format!("{n}(")))
}

/// Right-align a grid column.
///
/// DuckDB's JSON output quotes DECIMAL values, so they arrive as text and the
/// inferred type says VARCHAR. When the result column carries the file's column
/// name, the DESCRIBE type decides instead. Otherwise fall back to the values.
fn column_right_aligned(result: &QueryResult, index: usize, schema_type: Option<&str>) -> bool {
    if let Some(ty) = schema_type {
        return is_numeric_type_name(ty);
    }
    if result.column_is_numeric(index) {
        return true;
    }
    // Quoted decimals from a query: every non-null text value is a plain number.
    let mut saw = false;
    for row in &result.rows {
        match row.get(index) {
            Some(Cell::Text(s)) if is_plain_number(s) => saw = true,
            Some(Cell::Number(_)) | Some(Cell::Null) | None => {}
            Some(_) => return false,
        }
    }
    saw
}

/// Optional sign, digits, one dot, optional exponent. No thousands separators.
fn is_plain_number(s: &str) -> bool {
    let s = s.trim();
    if s.is_empty() {
        return false;
    }
    s.parse::<f64>().is_ok()
        && s.chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E'))
}

/// Shown text and color for one grid cell. Hover text is built separately.
fn cell_face(cell: &Cell) -> (String, egui::Color32) {
    match cell {
        Cell::Null => ("null".to_string(), theme::text_muted()),
        Cell::Bool(b) => {
            let s = if *b { "true" } else { "false" }.to_string();
            (s, theme::text())
        }
        Cell::Text(s) if s.is_empty() => ("∅".to_string(), theme::text_muted()),
        Cell::Text(s) | Cell::Number(s) => (preview_line(s), theme::text()),
    }
}

fn cell_copy_text(cell: &Cell) -> String {
    match cell {
        Cell::Null => "null".to_string(),
        Cell::Bool(true) => "true".to_string(),
        Cell::Bool(false) => "false".to_string(),
        Cell::Text(s) | Cell::Number(s) => s.clone(),
    }
}

/// Slack around the open panel that still counts as hovering it.
const CELL_TIP_PAD: f32 = 12.0;

#[derive(Clone, Copy)]
struct CellTipPin {
    widget: egui::Id,
    /// Pointer position when the tip opened. The panel does not follow the cursor.
    corner: egui::Pos2,
    rect: egui::Rect,
    frame: u64,
}

fn cell_tip_pin_id() -> egui::Id {
    egui::Id::new("parqview.cell_tip")
}

/// Cell hover. Opens up and to the right, with the cursor tip on the bottom-left
/// corner, then stays put. It remains while the pointer is on that cell, on the
/// panel, or within a few pixels of the panel.
fn show_cell_tooltip(response: &egui::Response, body: &str, hint: &str) {
    let ctx = &response.ctx;
    let frame = ctx.cumulative_pass_nr();
    let mut pin = ctx.data(|data| data.get_temp::<CellTipPin>(cell_tip_pin_id()));
    if pin.is_some_and(|pin| pin.frame + 1 < frame) {
        pin = None;
    }
    let owns = pin.is_some_and(|pin| pin.widget == response.id);
    if !owns && !response.hovered() {
        return;
    }

    let (pointer, since_move, since_click) = ctx.input(|i| {
        (
            i.pointer.hover_pos(),
            i.pointer.time_since_last_movement(),
            i.pointer.time_since_last_click(),
        )
    });
    let clicked = cell_tip_blocked_by_click(since_click, since_move);
    let near = pointer.is_some_and(|p| pin.is_some_and(|pin| cell_tip_near(pin.rect, p)));
    let on_source = cell_tip_on_source(response.hovered(), response.rect, pointer);

    if let Some(pin) = pin.filter(|pin| pin.widget == response.id) {
        if !cell_tip_keep(on_source, near, clicked) {
            ctx.data_mut(|data| data.remove::<CellTipPin>(cell_tip_pin_id()));
            return;
        }
        place_cell_tip(response, body, hint, pin.corner, frame);
        return;
    }

    if near || clicked || !cell_tip_ready(response) {
        return;
    }
    let Some(pointer) = pointer else {
        return;
    };
    place_cell_tip(response, body, hint, pointer, frame);
}

fn place_cell_tip(
    response: &egui::Response,
    body: &str,
    hint: &str,
    corner: egui::Pos2,
    frame: u64,
) {
    let ctx = &response.ctx;
    let id = response.id.with("cell_tip");
    let size = egui::AreaState::load(ctx, id)
        .and_then(|area| area.size)
        .unwrap_or(egui::vec2(180.0, 44.0));
    let anchor = cell_tip_anchor(ctx.screen_rect(), corner, size);
    let now = ctx.input(|i| i.time);
    ctx.data_mut(|data| data.insert_temp(egui::Id::new("parqview.cell_tip_at"), now));

    let shown = egui::Area::new(id)
        .order(egui::Order::Tooltip)
        .pivot(egui::Align2::LEFT_BOTTOM)
        .fixed_pos(anchor)
        .interactable(false)
        .show(ctx, |ui| {
            // Hover-only, so the tip does not take the cell's click or cursor.
            ui.style_mut().interaction.selectable_labels = false;
            ui.set_max_width(420.0);
            let shadow = ui.style().visuals.popup_shadow;
            egui::Frame::new()
                .fill(theme::tip_bg())
                .stroke(egui::Stroke::new(1.0_f32, theme::accent()))
                .corner_radius(egui::CornerRadius::same(6))
                .inner_margin(egui::Margin::same(8))
                .shadow(shadow)
                .show(ui, |ui| {
                    ui.label(
                        egui::RichText::new(body)
                            .monospace()
                            .color(theme::tip_text()),
                    );
                    ui.label(egui::RichText::new(hint).small().color(theme::tip_hint()));
                });
        });

    ctx.data_mut(|data| {
        data.insert_temp(
            cell_tip_pin_id(),
            CellTipPin {
                widget: response.id,
                corner,
                rect: shown.response.rect,
                frame,
            },
        );
    });
}

fn cell_tip_ready(response: &egui::Response) -> bool {
    if !response.hovered() {
        return false;
    }
    let ctx = &response.ctx;
    let style = ctx.style();
    let delay = style.interaction.tooltip_delay;
    let grace = style.interaction.tooltip_grace_time;
    let only_when_still = style.interaction.show_tooltips_only_when_still;
    let (now, still, since_move, since_click) = ctx.input(|i| {
        (
            i.time,
            i.pointer.is_still(),
            i.pointer.time_since_last_movement(),
            i.pointer.time_since_last_click(),
        )
    });
    if cell_tip_blocked_by_click(since_click, since_move) {
        return false;
    }
    let recent = ctx
        .data(|data| data.get_temp::<f64>(egui::Id::new("parqview.cell_tip_at")))
        .is_some_and(|shown| ((now - shown) as f32) < grace);
    // A moving pointer must not open a new card. Once open, the card stays put.
    if only_when_still && !still {
        ctx.request_repaint();
        return false;
    }
    if !recent && since_move < delay {
        ctx.request_repaint_after_secs(delay - since_move);
        return false;
    }
    true
}

fn cell_tip_on_source(hovered: bool, source: egui::Rect, pointer: Option<egui::Pos2>) -> bool {
    hovered || pointer.is_some_and(|p| source.contains(p))
}

fn cell_tip_near(rect: egui::Rect, pointer: egui::Pos2) -> bool {
    rect.is_positive() && rect.expand(CELL_TIP_PAD).contains(pointer)
}

fn cell_tip_keep(on_source: bool, near: bool, clicked: bool) -> bool {
    !clicked && (on_source || near)
}

fn cell_tip_blocked_by_click(since_click: f32, since_move: f32) -> bool {
    since_click < since_move + 0.1
}

/// Bottom-left of the tooltip. Equals `pointer` when the panel fits.
fn cell_tip_anchor(screen: egui::Rect, pointer: egui::Pos2, size: egui::Vec2) -> egui::Pos2 {
    let mut left = pointer.x;
    let mut bottom = pointer.y;
    if left + size.x > screen.right() {
        left = screen.right() - size.x;
    }
    if left < screen.left() {
        left = screen.left();
    }
    if bottom - size.y < screen.top() {
        bottom = screen.top() + size.y;
    }
    if bottom > screen.bottom() {
        bottom = screen.bottom();
    }
    egui::pos2(left, bottom)
}

fn cell_hover(cell: &Cell) -> Cow<'_, str> {
    match cell {
        Cell::Null => Cow::Borrowed("null"),
        Cell::Bool(true) => Cow::Borrowed("true"),
        Cell::Bool(false) => Cow::Borrowed("false"),
        Cell::Number(s) | Cell::Text(s) => duck::pretty_json_text(s),
    }
}

fn preview_line(cell: &str) -> String {
    if cell.contains('\n') {
        let first = cell.lines().next().unwrap_or("");
        if cell.lines().count() > 1 {
            format!("{first} …")
        } else {
            first.to_string()
        }
    } else if cell.chars().count() > 120 {
        let t: String = cell.chars().take(120).collect();
        format!("{t}…")
    } else {
        cell.to_string()
    }
}

fn history_from_storage(raw: &str) -> Vec<String> {
    let Ok(items) = serde_json::from_str::<Vec<String>>(raw) else {
        return Vec::new();
    };
    let items: Vec<String> = items
        .into_iter()
        .map(|sql| sql.trim().to_string())
        .filter(|sql| !sql.is_empty() && sql.len() <= HISTORY_MAX_CHARS)
        .collect();
    let start = items.len().saturating_sub(HISTORY_CAP);
    items[start..].to_vec()
}

/// What to show before the first click. A folder argument only sets the tree root.
struct Startup {
    root: Option<PathBuf>,
    selected: Option<PathBuf>,
    open_data: Option<PathBuf>,
    load_sql: Option<PathBuf>,
}

fn startup_from(initial: Option<PathBuf>) -> Startup {
    let mut plan = Startup {
        root: None,
        selected: None,
        open_data: None,
        load_sql: None,
    };
    let Some(p) = initial else {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        if cwd.is_dir() {
            plan.root = Some(cwd);
        }
        return plan;
    };
    let p = p.canonicalize().unwrap_or(p);
    if p.is_dir() {
        plan.root = Some(p);
        return plan;
    }
    if p.is_file() {
        if let Some(parent) = p.parent() {
            if !parent.as_os_str().is_empty() {
                plan.root = Some(parent.to_path_buf());
            }
        }
        plan.selected = Some(p.clone());
        if FolderTree::is_sql(&p) {
            plan.load_sql = Some(p);
        } else if FolderTree::is_tabular(&p) {
            plan.open_data = Some(p);
        }
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::Storage;

    #[test]
    fn test_open_datalake_parquet_files() {
        let files = [
            "/mnt/datalake/kinnalake/nonprod/lake_us/lake/lz/kinnaruns/domain=timberland.com/report_date=2026-07-29/run_id=182459Z-3872/raw_snoop/crawlplan_siteinfo.parquet",
            "/mnt/datalake/kinnalake/nonprod/lake_us/lake/lz/kinnaruns/domain=timberland.com/report_date=2026-07-29/run_id=182459Z-3872/raw_snoop/crawlplan_products_raw.parquet",
            "/mnt/datalake/kinnalake/nonprod/lake_us/lake/lz/kinnaruns/domain=timberland.com/report_date=2026-07-29/run_id=182459Z-3872/raw_scrape/enriched_scrape.parquet",
            "/mnt/datalake/kinnalake/nonprod/lake_us/lake/lz/kinnaruns/domain=timberland.com/report_date=2026-07-29/run_id=182459Z-3872/raw_capture/raw_capture.parquet",
        ];
        let mut app = ParqApp::default();
        for f in files {
            let p = PathBuf::from(f);
            if !p.exists() {
                continue;
            }
            app.open_data_file(p.clone());
            app.wait_until_settled();
            assert!(app.inflight.is_none(), "timed out opening {f}");
            if let Screen::Failed = &app.screen {
                panic!("error opening {f}: {:?}", app.error_banner);
            }
            assert!(app.result.is_some(), "no result for {f}");
            let r = app.result.as_ref().unwrap();
            assert!(!r.columns.is_empty(), "empty columns for {f}");
        }
    }

    #[test]
    fn a_rejected_open_highlights_the_file_still_shown() {
        let mut app = ParqApp::default();
        app.apply_open(OpenOutcome::Loaded(Box::new(LoadedFile {
            path: PathBuf::from("good.parquet"),
            total_rows: Some(1),
            schema: None,
            derived: Vec::new(),
            sql: "SELECT * FROM data LIMIT 100".into(),
            relation: "'good.parquet'".into(),
            sheets: Vec::new(),
            sheet: None,
            result: Some(tiny_result("n", "1")),
            status: "opened".into(),
            error: None,
        })));
        app.tree.selected = Some(PathBuf::from("corrupt.parquet"));
        app.apply_open(OpenOutcome::Rejected {
            message: "Could not open corrupt.parquet".into(),
        });
        assert_eq!(app.tree.selected, Some(PathBuf::from("good.parquet")));
        assert_eq!(app.open_path, Some(PathBuf::from("good.parquet")));

        app.open_path = None;
        app.tree.selected = Some(PathBuf::from("corrupt.parquet"));
        app.apply_open(OpenOutcome::Rejected {
            message: "Could not open corrupt.parquet".into(),
        });
        assert_eq!(app.tree.selected, None);
    }

    #[test]
    fn missing_file_fails_on_the_ui_thread() {
        let mut app = ParqApp::default();
        app.open_data_file(PathBuf::from("this-file-does-not-exist.parquet"));
        assert!(app.inflight.is_none());
        match &app.screen {
            Screen::Failed => {
                let message = app.error_banner.as_deref().unwrap_or_default();
                assert!(message.contains("not found"), "{message}");
            }
            other => panic!("expected a failure, got {other:?}"),
        }
    }

    #[test]
    fn query_runs_without_blocking_the_caller() {
        crate::duck::require_duckdb();
        let mut app = ParqApp {
            sql: "SELECT 7 AS n".into(),
            ..Default::default()
        };
        app.run_sql();
        assert!(
            matches!(app.screen, Screen::Loading { .. }),
            "Run should return before DuckDB finishes"
        );
        app.wait_until_settled();
        match &app.screen {
            Screen::Ready { status } => assert!(status.contains("query"), "{status}"),
            other => panic!("expected a finished query, got {other:?}"),
        }
        let cell = app
            .result
            .as_ref()
            .and_then(|r| r.rows.first())
            .and_then(|row| row.first())
            .and_then(Cell::as_str);
        assert_eq!(cell, Some("7"));
    }

    #[test]
    fn stopping_an_open_keeps_the_previous_file_and_its_data() {
        crate::duck::require_duckdb();
        let dir =
            TempDir(std::env::temp_dir().join(format!("parqview-stop-{}", std::process::id())));
        std::fs::create_dir_all(&dir.0).unwrap();
        let small = dir.0.join("small.csv");
        std::fs::write(&small, "word\nsmall\n").unwrap();
        // Opening this registers `data` at once, then counts rows for a while.
        let big = dir.0.join("big.json");
        let line = format!("{{\"word\":\"big\",\"pad\":\"{}\"}}\n", "x".repeat(400));
        std::fs::write(&big, line.repeat(200_000)).unwrap();

        let word = |app: &ParqApp| {
            let row = app.result.as_ref()?.rows.first()?;
            row.first()?.as_str().map(str::to_string)
        };
        let mut app = ParqApp::default();
        app.open_data_file(small.clone());
        app.wait_until_settled();
        assert_eq!(word(&app).as_deref(), Some("small"));

        for wait in [0, 40, 80, 120, 160, 200, 240, 280] {
            app.open_data_file(big.clone());
            std::thread::sleep(Duration::from_millis(wait));
            app.stop_job();
            assert!(app.inflight.is_none());
            if app.open_path.as_ref() == Some(&big) {
                break; // This machine finished the open before the stop.
            }
            assert!(matches!(&app.screen, Screen::Ready { status } if status == "stopped"));
            assert_eq!(word(&app).as_deref(), Some("small"));

            app.sql = "SELECT word FROM data LIMIT 1".into();
            app.run_sql();
            app.wait_until_settled();
            assert_eq!(word(&app).as_deref(), Some("small"), "after {wait} ms");
        }
    }

    #[test]
    fn stopping_an_open_highlights_the_file_still_shown() {
        if std::process::Command::new(crate::duck::duckdb_bin())
            .arg("--version")
            .output()
            .is_err()
        {
            return;
        }
        let dir =
            TempDir(std::env::temp_dir().join(format!("parqview-stop-sel-{}", std::process::id())));
        std::fs::create_dir_all(&dir.0).unwrap();
        let small = dir.0.join("small.csv");
        std::fs::write(&small, "word\nsmall\n").unwrap();
        let big = dir.0.join("big.json");
        let line = format!("{{\"word\":\"big\",\"pad\":\"{}\"}}\n", "x".repeat(400));
        std::fs::write(&big, line.repeat(200_000)).unwrap();

        let mut app = ParqApp::default();
        app.open_data_file(small.clone());
        app.wait_until_settled();
        assert_eq!(app.tree.selected, Some(small.clone()));
        let mut stopped = 0;

        for wait in [0, 40, 80, 120, 160, 200, 240, 280] {
            app.open_data_file(big.clone());
            std::thread::sleep(Duration::from_millis(wait));
            app.stop_job();
            if app.open_path.as_ref() == Some(&big) {
                break; // This machine finished the open before the stop.
            }
            assert_eq!(app.open_path, Some(small.clone()));
            assert_eq!(app.tree.selected, Some(small.clone()), "after {wait} ms");
            stopped += 1;
        }
        assert!(stopped > 0, "no open was stopped before it finished");
    }

    #[test]
    fn stopping_with_nothing_running_changes_nothing() {
        let mut app = ParqApp::default();
        app.mark_ready("done".into());
        app.stop_job();
        assert!(matches!(&app.screen, Screen::Ready { status } if status == "done"));
    }

    /// Run one frame of the window without a display. Returns what it painted.
    fn frame(app: &mut ParqApp, ctx: &egui::Context, events: Vec<egui::Event>) -> egui::FullOutput {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1200.0, 800.0),
            )),
            events,
            ..Default::default()
        };
        let mut window = eframe::Frame::_new_kittest();
        ctx.run(input, |ctx| eframe::App::update(app, ctx, &mut window))
    }

    fn stop_button(output: &egui::FullOutput) -> Option<egui::Pos2> {
        output.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.text() == "Stop" => {
                Some(text.visual_bounding_rect().center())
            }
            _ => None,
        })
    }

    #[test]
    fn escape_and_the_stop_button_end_a_running_job() {
        let ctx = egui::Context::default();
        crate::theme::apply_theme(&ctx);
        let mut app = ParqApp::default();
        assert_eq!(stop_button(&frame(&mut app, &ctx, vec![])), None);

        let start = |app: &mut ParqApp| {
            app.sql = "SELECT sum(random()) FROM range(100000000000)".into();
            app.run_sql();
        };
        let escape = egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        start(&mut app);
        frame(&mut app, &ctx, vec![escape]);
        assert!(app.inflight.is_none());

        start(&mut app);
        frame(&mut app, &ctx, vec![]);
        let at = stop_button(&frame(&mut app, &ctx, vec![])).expect("a Stop button");
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(&mut app, &ctx, vec![egui::Event::PointerMoved(at)]);
        frame(&mut app, &ctx, vec![button(true)]);
        frame(&mut app, &ctx, vec![button(false)]);
        assert!(app.inflight.is_none());
        assert!(matches!(&app.screen, Screen::Ready { status } if status == "stopped"));
        assert_eq!(stop_button(&frame(&mut app, &ctx, vec![])), None);
    }

    struct TempDir(PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn temp_workspace() -> TempDir {
        let path = std::env::temp_dir().join(format!(
            "parqview-startup-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&path).unwrap();
        TempDir(path)
    }

    struct MemStore(std::collections::HashMap<String, String>);

    impl eframe::Storage for MemStore {
        fn get_string(&self, key: &str) -> Option<String> {
            self.0.get(key).cloned()
        }

        fn set_string(&mut self, key: &str, value: String) {
            self.0.insert(key.to_string(), value);
        }

        fn flush(&mut self) {}
    }

    #[test]
    fn drop_opens_a_file_loads_sql_or_sets_the_root() {
        let dir = temp_workspace();
        assert!(matches!(classify_drop(&dir.0), DropChoice::Root));

        let csv = dir.0.join("sales.csv");
        let sql = dir.0.join("q.sql");
        let txt = dir.0.join("notes.txt");
        std::fs::write(&csv, "a\n1\n").unwrap();
        std::fs::write(&sql, "SELECT 1\n").unwrap();
        std::fs::write(&txt, "nope").unwrap();
        assert!(matches!(classify_drop(&csv), DropChoice::OpenData));
        assert!(matches!(classify_drop(&sql), DropChoice::LoadSql));
        assert!(matches!(classify_drop(&txt), DropChoice::Reject));

        let mut app = ParqApp::default();
        app.tree.set_root(dir.0.clone());
        app.accept_drop(csv.clone());
        assert_eq!(app.tree.root.as_deref(), Some(dir.0.as_path()));
        assert!(app.inflight.is_some(), "a dropped table opens");

        app.accept_drop(sql.clone());
        assert_eq!(app.sql, "SELECT 1\n");

        let elsewhere = temp_workspace();
        let outside = elsewhere.0.join("outside.csv");
        std::fs::write(&outside, "a\n1\n").unwrap();
        app.accept_drop(outside);
        assert_eq!(app.tree.root.as_deref(), Some(elsewhere.0.as_path()));

        app.accept_drop(txt);
        match &app.screen {
            Screen::Failed => {
                let message = app.error_banner.as_deref().unwrap_or_default();
                assert!(message.contains("unsupported"), "{message}");
            }
            other => panic!("expected a rejection, got {other:?}"),
        }
    }

    #[test]
    fn derive_columns_stay_off_until_asked() {
        let mut app = ParqApp::default();
        assert!(!app.derive_columns);
        app.set_derive_columns(true);
        assert!(app.derive_columns);
        assert!(app.inflight.is_none(), "nothing is open to refresh");

        let mut store = MemStore(std::collections::HashMap::new());
        app.save_prefs(&mut store);
        let mut restored = ParqApp::default();
        restored.load_prefs(&store);
        assert!(restored.derive_columns);

        let mut off = ParqApp {
            derive_columns: true,
            ..Default::default()
        };
        off.load_prefs(&MemStore(std::collections::HashMap::new()));
        assert!(
            off.derive_columns,
            "a missing pref leaves the default alone"
        );
    }

    #[test]
    fn cell_tooltip_keeps_the_cursor_on_its_bottom_left_corner() {
        let screen = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(800.0, 600.0));
        let size = egui::vec2(120.0, 40.0);
        let pointer = egui::pos2(200.0, 300.0);
        assert_eq!(cell_tip_anchor(screen, pointer, size), pointer);

        let near_right = egui::pos2(760.0, 300.0);
        let shifted = cell_tip_anchor(screen, near_right, size);
        assert_eq!(shifted.x, screen.right() - size.x);
        assert_eq!(shifted.y, near_right.y);

        let near_top = egui::pos2(200.0, 10.0);
        let dropped = cell_tip_anchor(screen, near_top, size);
        assert_eq!(dropped.x, near_top.x);
        assert_eq!(dropped.y, screen.top() + size.y);
    }

    #[test]
    fn cell_tooltip_stays_open_on_the_panel_and_a_few_pixels_around_it() {
        let panel = egui::Rect::from_min_max(egui::pos2(200.0, 260.0), egui::pos2(320.0, 300.0));
        assert!(cell_tip_near(panel, egui::pos2(240.0, 280.0)));
        assert!(cell_tip_near(
            panel,
            egui::pos2(200.0 - CELL_TIP_PAD, 280.0)
        ));
        assert!(!cell_tip_near(
            panel,
            egui::pos2(200.0 - CELL_TIP_PAD - 1.0, 280.0)
        ));
        assert!(!cell_tip_near(
            egui::Rect::NOTHING,
            egui::pos2(240.0, 280.0)
        ));

        assert!(
            cell_tip_keep(true, false, false),
            "the source cell holds it"
        );
        assert!(cell_tip_keep(false, true, false), "the panel holds it");
        assert!(!cell_tip_keep(false, false, false));
        assert!(!cell_tip_keep(true, true, true), "a click dismisses it");
        assert!(cell_tip_blocked_by_click(0.0, 1.0));
        assert!(!cell_tip_blocked_by_click(2.0, 1.0));
    }

    #[test]
    fn motion_stays_on_until_the_user_turns_it_off() {
        let mut app = ParqApp::default();
        assert!(app.motion);
        let mut store = MemStore(std::collections::HashMap::new());
        app.save_prefs(&mut store);
        app.motion = false;
        app.save_prefs(&mut store);

        let mut restored = ParqApp::default();
        restored.load_prefs(&store);
        assert!(!restored.motion);

        let mut missing = ParqApp::default();
        missing.load_prefs(&MemStore(std::collections::HashMap::new()));
        assert!(missing.motion, "a missing pref leaves motion on");
    }

    #[test]
    fn history_keeps_recent_statements_and_restores_them() {
        let mut app = ParqApp::default();
        app.remember_sql("   ");
        app.remember_sql(&"x".repeat(HISTORY_MAX_CHARS + 1));
        assert!(app.history.is_empty());

        app.remember_sql("SELECT 1");
        app.remember_sql("SELECT 1");
        app.remember_sql("  SELECT 2  ");
        app.remember_sql("SELECT 1");
        assert_eq!(
            app.history,
            vec!["SELECT 2".to_string(), "SELECT 1".to_string()]
        );

        for n in 0..HISTORY_CAP + 5 {
            app.remember_sql(&format!("SELECT {n} AS n"));
        }
        assert_eq!(app.history.len(), HISTORY_CAP);
        let newest = format!("SELECT {} AS n", HISTORY_CAP + 4);
        assert_eq!(
            app.history.last().map(String::as_str),
            Some(newest.as_str())
        );

        app.editor_open = false;
        let mut store = MemStore(std::collections::HashMap::new());
        app.save_prefs(&mut store);
        let mut restored = ParqApp::default();
        restored.load_prefs(&store);
        assert!(!restored.editor_open);
        assert_eq!(restored.history, app.history);

        let mut bad = MemStore(std::collections::HashMap::new());
        bad.set_string(PREF_HISTORY, "not-json".into());
        let mut ignored = ParqApp::default();
        ignored.load_prefs(&bad);
        assert!(ignored.history.is_empty());
        // The editor starts collapsed; a stored choice still wins.
        assert!(!ignored.editor_open);
    }

    #[test]
    fn prefs_roundtrip_the_folder_limit_and_schema_panel() {
        let dir = temp_workspace();
        let other = temp_workspace();
        let mut app = ParqApp::default();
        app.tree.set_root(dir.0.clone());
        app.preview_limit = 250;
        app.show_schema = false;

        let mut store = MemStore(std::collections::HashMap::new());
        app.save_prefs(&mut store);

        let mut restored = ParqApp::default();
        restored.load_prefs(&store);
        assert_eq!(restored.tree.root.as_deref(), Some(dir.0.as_path()));
        assert_eq!(restored.preview_limit, 250);
        assert!(!restored.show_schema);
        assert!(
            restored.open_path.is_none(),
            "a remembered folder is not opened"
        );

        restored.apply_startup(None);
        assert_eq!(
            restored.tree.root.as_deref(),
            Some(dir.0.as_path()),
            "no CLI argument keeps the remembered folder"
        );

        restored.apply_startup(Some(other.0.clone()));
        let cli_root = other.0.canonicalize().unwrap_or_else(|_| other.0.clone());
        assert_eq!(restored.tree.root.as_deref(), Some(cli_root.as_path()));

        store.set_string(PREF_ROOT, "this-folder-does-not-exist-parqview".into());
        store.set_string(PREF_LIMIT, "999999".into());
        store.set_string(PREF_SCHEMA, "1".into());
        let mut clamped = ParqApp::default();
        clamped.load_prefs(&store);
        assert!(clamped.tree.root.is_none());
        assert_eq!(clamped.preview_limit, 50_000);
        assert!(clamped.show_schema);

        store.set_string(PREF_LIMIT, "nope".into());
        let mut ignored = ParqApp::default();
        ignored.load_prefs(&store);
        assert_eq!(ignored.preview_limit, 100);
    }

    #[test]
    fn startup_does_not_open_the_first_file_in_a_folder() {
        let dir = temp_workspace();
        std::fs::write(dir.0.join("a.csv"), "id\n1\n").unwrap();
        std::fs::create_dir(dir.0.join("nested")).unwrap();
        std::fs::write(dir.0.join("nested").join("b.parquet"), b"").unwrap();

        let plan = startup_from(Some(dir.0.clone()));
        let root = plan.root.expect("folder becomes the tree root");
        assert_eq!(root, dir.0.canonicalize().unwrap_or(dir.0.clone()));
        assert!(plan.open_data.is_none());
        assert!(plan.load_sql.is_none());
        assert!(plan.selected.is_none());
    }

    #[test]
    fn startup_opens_an_explicit_file_and_loads_sql() {
        let dir = temp_workspace();
        let data = dir.0.join("rows.csv");
        let sql = dir.0.join("q.sql");
        std::fs::write(&data, "id\n1\n").unwrap();
        std::fs::write(&sql, "SELECT 1;\n").unwrap();

        let opened = startup_from(Some(data.clone()));
        let data = data.canonicalize().unwrap_or(data);
        assert_eq!(opened.open_data.as_deref(), Some(data.as_path()));
        assert!(opened.load_sql.is_none());
        assert!(opened.root.is_some());

        let loaded = startup_from(Some(sql.clone()));
        let sql = sql.canonicalize().unwrap_or(sql);
        assert!(loaded.open_data.is_none());
        assert_eq!(loaded.load_sql.as_deref(), Some(sql.as_path()));
    }

    #[test]
    fn long_json_opens_the_inspector_and_short_text_does_not() {
        assert!(!cell_needs_drawer(&Cell::Null));
        assert!(!cell_needs_drawer(&Cell::Text("hello".into())));
        assert!(!cell_needs_drawer(&Cell::Number("42".into())));
        assert!(cell_needs_drawer(&Cell::Text("{\"a\":1}".into())));
        assert!(cell_needs_drawer(&Cell::Text("[1, 2]".into())));
        let long = "x".repeat(121);
        assert!(cell_needs_drawer(&Cell::Text(long)));
        assert!(cell_needs_drawer(&Cell::Text("line\nline".into())));
        let pretty = duck::pretty_json_text("{\"a\":1}");
        assert!(pretty.contains('\n'), "{pretty}");
    }

    #[test]
    fn cell_copy_keeps_null_distinct_from_empty_text() {
        assert_eq!(cell_copy_text(&Cell::Null), "null");
        assert_eq!(cell_copy_text(&Cell::Text(String::new())), "");
        assert_eq!(cell_copy_text(&Cell::Number("1.5".into())), "1.5");
        assert_eq!(cell_copy_text(&Cell::Bool(false)), "false");
        assert_eq!(cell_copy_text(&Cell::Text("{\"a\":1}".into())), "{\"a\":1}");
    }

    fn key(column: &str, descending: bool) -> SortKey {
        SortKey {
            column: column.to_string(),
            descending,
        }
    }

    #[test]
    fn header_sort_orders_the_full_query_before_limit() {
        let page = "SELECT * FROM data LIMIT 100";
        let sorted = sql_ordered(page, &[key("revenue", false)], 100);
        assert!(
            !sorted.contains("LIMIT 100) AS"),
            "the page limit must not stay inside the sort: {sorted}"
        );
        assert!(
            sorted.contains("ORDER BY \"revenue\" ASC LIMIT 100"),
            "{sorted}"
        );
        assert!(sorted.contains("SELECT * FROM data"), "{sorted}");

        let again = sql_ordered(&sorted, &[key("revenue", true)], 100);
        assert!(
            again.matches("ORDER BY").count() == 1,
            "toggle should not nest another sort: {again}"
        );
        assert!(
            again.contains("ORDER BY \"revenue\" DESC LIMIT 100"),
            "{again}"
        );

        let both = sql_ordered(&again, &[key("revenue", true), key("region", false)], 100);
        assert_eq!(both.matches("ORDER BY").count(), 1, "{both}");
        assert!(
            both.contains("ORDER BY \"revenue\" DESC, \"region\" ASC LIMIT 100"),
            "{both}"
        );

        let filtered = "SELECT * FROM data WHERE id > 1 LIMIT 50 OFFSET 2";
        let kept = sql_ordered(filtered, &[key("id", false)], 25);
        assert!(kept.contains("WHERE id > 1"), "{kept}");
        assert!(!kept.contains("OFFSET"), "{kept}");
        assert!(kept.contains("LIMIT 25"), "{kept}");

        let inner = "SELECT * FROM (SELECT * FROM data LIMIT 5) t";
        let wrapped = sql_ordered(inner, &[key("id", false)], 10);
        assert!(
            wrapped.contains("LIMIT 5"),
            "an inner limit is not the page size: {wrapped}"
        );
        assert!(wrapped.contains("LIMIT 10"), "{wrapped}");

        let named = sql_ordered("SELECT * FROM data", &[key("a\"b", false)], 3);
        assert!(named.contains("ORDER BY \"a\"\"b\" ASC"), "{named}");

        assert!(
            sql_ordered("SELECT limit FROM data", &[key("limit", false)], 4)
                .contains("SELECT limit FROM data")
        );

        let narrowed = sql_ordered(
            "SELECT open FROM data LIMIT 100",
            &[key("high", false)],
            100,
        );
        assert_eq!(
            narrowed,
            "SELECT open FROM data ORDER BY \"high\" ASC LIMIT 100"
        );

        let named_order = sql_ordered("SELECT order FROM data LIMIT 4", &[key("id", false)], 4);
        assert!(
            named_order.starts_with("SELECT order FROM data ORDER BY"),
            "{named_order}"
        );
    }

    #[test]
    fn clicking_a_column_inserts_a_quoted_name_at_the_caret() {
        let quoted = |sql: &str, span: std::ops::Range<usize>| {
            sql.chars()
                .skip(span.start)
                .take(span.end - span.start)
                .collect::<String>()
        };

        let (sql, caret, span) = insert_ident("SELECT", None, "id");
        assert_eq!(sql, "SELECT \"id\"");
        assert_eq!(caret, sql.chars().count());
        assert_eq!(quoted(&sql, span), "\"id\"");

        let (sql, caret, span) = insert_ident("", None, "id");
        assert_eq!(sql, "\"id\"");
        assert_eq!(caret, 4);
        assert_eq!(span, 0..4);

        let (sql, caret, span) = insert_ident("SELECT foo FROM t", Some((7, 10)), "id");
        assert_eq!(sql, "SELECT \"id\" FROM t");
        assert_eq!(caret, 11);
        assert_eq!(quoted(&sql, span), "\"id\"");

        let (sql, _, span) = insert_ident("SELECT", None, "a\"b");
        assert_eq!(sql, "SELECT \"a\"\"b\"");
        assert_eq!(quoted(&sql, span), "\"a\"\"b\"");

        let (sql, caret, _) = insert_ident("SELECT FROM t", Some((7, 7)), "id");
        assert_eq!(sql, "SELECT \"id\" FROM t");
        assert_eq!(sql.chars().nth(caret), Some('F'));

        let (sql, caret, span) = insert_ident("SELECT café", None, "id");
        assert_eq!(sql, "SELECT café \"id\"");
        assert_eq!(caret, sql.chars().count());
        assert_eq!(quoted(&sql, span.clone()), "\"id\"");
        let bytes = char_to_byte(&sql, span.start)..char_to_byte(&sql, span.end);
        assert_eq!(&sql[bytes], "\"id\"");

        let (sql, _, span) = insert_ident("SELECT open, FROM data", Some((13, 13)), "high");
        assert_eq!(sql, "SELECT open, \"high\" FROM data");
        assert_eq!(quoted(&sql, span), "\"high\"");
    }

    #[test]
    fn select_star_quotes_a_hive_parquet_path() {
        let path = std::path::Path::new(
            r"F:\quantsys_lake\gold\bars\symbol=AAOI\timeframe=15m\obt.parquet",
        );
        let relation = crate::describe::relation_sql(path).unwrap();
        let sql = derive::select_star_from(&relation, &[], 100);
        assert_eq!(
            sql,
            "SELECT * FROM 'F:/quantsys_lake/gold/bars/symbol=AAOI/timeframe=15m/obt.parquet' LIMIT 100"
        );
    }

    #[test]
    fn clear_sort_peels_one_wrapper_and_keeps_a_page_limit() {
        let page = "SELECT * FROM data LIMIT 100";
        let sorted = sql_ordered(page, &[key("revenue", false), key("region", true)], 100);
        assert_eq!(sorted.matches("ORDER BY").count(), 1, "{sorted}");
        let cleared = sql_without_sort(&sorted, 100);
        assert!(!cleared.contains("pv_sort"), "{cleared}");
        assert!(!cleared.contains("ORDER BY"), "{cleared}");
        assert_eq!(cleared, "SELECT * FROM data LIMIT 100");

        let bare = sql_ordered("SELECT * FROM data", &[key("id", false)], 40);
        assert_eq!(sql_without_sort(&bare, 40), "SELECT * FROM data LIMIT 40");

        let inner_limit =
            "SELECT * FROM (SELECT * FROM data LIMIT 5) AS pv_sort ORDER BY \"id\" ASC LIMIT 10";
        assert_eq!(
            sql_without_sort(inner_limit, 100),
            "SELECT * FROM data LIMIT 5"
        );

        assert_eq!(sql_without_sort("   ", 10), "");
        assert_eq!(sql_without_sort(";", 10), "");
    }

    #[test]
    fn shift_click_adds_a_secondary_sort_and_can_remove_it() {
        let revenue = key("revenue", false);
        assert_eq!(
            next_sort(&[], "revenue", true),
            vec![revenue.clone()],
            "shift before the first sort is just the first sort"
        );

        let desc = next_sort(std::slice::from_ref(&revenue), "revenue", true);
        assert_eq!(desc, vec![key("revenue", true)]);
        assert_eq!(sort_mark(&desc, "revenue"), " ▼");
        assert_eq!(sort_hover(&[], "revenue"), "Click to sort");
        assert_eq!(sort_hover(&desc, "revenue"), "Click reverses the sort");
        assert_eq!(
            sort_hover(&desc, "region"),
            "Click sorts by this column only · Shift-click adds it as a secondary sort"
        );

        let both = next_sort(&desc, "region", true);
        assert_eq!(both, vec![key("revenue", true), key("region", false)]);
        assert_eq!(sort_mark(&both, "revenue"), " ▼1");
        assert_eq!(sort_mark(&both, "region"), " ▲2");
        assert_eq!(
            sort_hover(&both, "revenue"),
            "Click sorts by this column only · Shift-click reverses it and keeps the secondary sort"
        );
        assert_eq!(
            sort_hover(&both, "region"),
            "Click sorts by this column only · Shift-click reverses this secondary sort, then removes it"
        );
        assert_eq!(
            sort_hover(&both, "name"),
            "Click sorts by this column only · Shift-click replaces the secondary sort"
        );

        let flipped = next_sort(&both, "region", true);
        assert_eq!(flipped, vec![key("revenue", true), key("region", true)]);
        let primary_only = next_sort(&flipped, "region", true);
        assert_eq!(
            primary_only,
            vec![key("revenue", true)],
            "the third shift-click drops the secondary key and keeps the primary direction"
        );

        let replaced = next_sort(&both, "name", true);
        assert_eq!(replaced, vec![key("revenue", true), key("name", false)]);

        let toggled_primary = next_sort(&both, "revenue", true);
        assert_eq!(
            toggled_primary,
            vec![key("revenue", false), key("region", false)]
        );

        assert_eq!(
            next_sort(&both, "revenue", false),
            vec![key("revenue", false)],
            "a plain click sorts by that column alone"
        );
        assert_eq!(
            next_sort(&both, "region", false),
            vec![key("region", false)]
        );
        assert_eq!(
            next_sort(&[key("revenue", false)], "name", false),
            vec![key("name", false)]
        );
    }

    fn tiny_result(column: &str, text: &str) -> QueryResult {
        QueryResult {
            columns: vec![column.into()],
            types: vec!["VARCHAR".into()],
            rows: vec![vec![Cell::Text(text.into())]],
            row_count_hint: Some(1),
            elapsed_ms: 1,
            sql: format!("SELECT {column}"),
        }
    }

    #[test]
    fn dismiss_restores_the_short_status_and_keeps_the_grid() {
        let mut app = ParqApp {
            result: Some(tiny_result("n", "1")),
            ..Default::default()
        };
        app.note_ready("✓ query  ·  1 cols".into());
        let message = "Parser Error: syntax error at or near \"FORM\"".to_string();
        app.apply_output(JobOutput::Sql(Err(message.clone())));
        assert_eq!(app.error_banner.as_deref(), Some(message.as_str()));
        assert!(app.result.is_some(), "a failed query leaves the grid up");
        match &app.screen {
            Screen::Failed => {
                let message = app.error_banner.as_deref().unwrap_or_default();
                assert!(message.contains("FORM"), "{message}");
            }
            other => panic!("expected a failure, got {other:?}"),
        }

        app.dismiss_error();
        assert!(app.error_banner.is_none());
        match &app.screen {
            Screen::Ready { status } => assert_eq!(status, "✓ query  ·  1 cols"),
            other => panic!("expected the previous status, got {other:?}"),
        }

        app.fail_now("SQL is empty".into());
        app.apply_query(tiny_result("n", "7"));
        assert!(
            app.error_banner.is_none(),
            "a finished query clears the banner"
        );
        assert!(matches!(app.screen, Screen::Ready { .. }));
    }

    #[test]
    fn describe_keeps_the_data_grid() {
        let mut app = ParqApp {
            result: Some(tiny_result("revenue", "10")),
            sort: vec![key("revenue", true)],
            show_file_total: true,
            sql: "SELECT * FROM data LIMIT 100".into(),
            ..Default::default()
        };

        app.apply_describe(
            tiny_result("column_name", "revenue"),
            "describe · 4 rows".into(),
        );

        assert_eq!(app.grid_tab, GridTab::Profile);
        assert_eq!(
            app.profile.as_ref().map(|r| r.columns.clone()),
            Some(vec!["column_name".to_string()])
        );
        let data = app.result.as_ref().expect("preview stays");
        assert_eq!(data.columns, vec!["revenue".to_string()]);
        assert_eq!(app.sort, vec![key("revenue", true)]);
        assert!(app.show_file_total);
        assert_eq!(app.sql, "SELECT * FROM data LIMIT 100");

        app.apply_open(OpenOutcome::Loaded(Box::new(LoadedFile {
            path: PathBuf::from("other.parquet"),
            total_rows: Some(1),
            schema: None,
            derived: Vec::new(),
            sql: "SELECT 1".into(),
            relation: "read_parquet('other.parquet')".into(),
            sheets: Vec::new(),
            sheet: None,
            result: Some(tiny_result("n", "1")),
            status: "opened".into(),
            error: None,
        })));
        assert!(app.profile.is_none(), "a new file drops the old profile");
        assert_eq!(app.grid_tab, GridTab::Data);
        assert!(app.sheets.is_empty());
    }

    #[test]
    fn opening_a_workbook_keeps_the_sheet_list() {
        let mut app = ParqApp::default();
        app.apply_open(OpenOutcome::Loaded(Box::new(LoadedFile {
            path: PathBuf::from("book.xlsx"),
            total_rows: Some(3),
            schema: None,
            derived: Vec::new(),
            sql: "SELECT * FROM data LIMIT 100".into(),
            relation: "read_xlsx('book.xlsx', sheet := 'Notes & Ideas', header := false)".into(),
            sheets: vec!["Sales".into(), "Notes & Ideas".into()],
            sheet: Some("Notes & Ideas".into()),
            result: Some(tiny_result("A", "Quarterly notes")),
            status: "opened".into(),
            error: None,
        })));
        assert_eq!(
            app.sheets,
            vec!["Sales".to_string(), "Notes & Ideas".to_string()]
        );
        assert_eq!(app.sheet.as_deref(), Some("Notes & Ideas"));
        assert!(app.relation.contains("Notes & Ideas"));
    }

    #[test]
    fn results_summary_uses_the_file_count_only_for_a_preview() {
        assert_eq!(results_summary(4, 100, None), "4 × 100");
        assert_eq!(
            results_summary(4, 100, Some(50_000)),
            "4 × 100 shown / 50000 in file"
        );
        assert_eq!(results_summary(8, 12, None), "8 × 12");
    }

    #[test]
    fn startup_with_no_args_leaves_results_empty() {
        let plan = startup_from(None);
        assert!(plan.root.is_some());
        assert!(plan.open_data.is_none());
        assert!(plan.load_sql.is_none());
        assert!(plan.selected.is_none());
    }
    #[test]
    fn numeric_type_names_cover_decimals_but_not_lists_or_text() {
        for ty in [
            "DECIMAL(18,4)",
            "BIGINT",
            "DOUBLE",
            "HUGEINT",
            "UBIGINT",
            "FLOAT",
        ] {
            assert!(is_numeric_type_name(ty), "{ty}");
        }
        for ty in [
            "VARCHAR",
            "BIGINT[]",
            "STRUCT(a INTEGER)",
            "TIMESTAMP",
            "BOOLEAN",
            "INTERVAL",
        ] {
            assert!(!is_numeric_type_name(ty), "{ty}");
        }
    }

    #[test]
    fn quoted_decimals_right_align_when_the_schema_says_decimal() {
        let mut r = tiny_result("price", "0.0100");
        r.rows = vec![vec![Cell::Text("0.0100".into())], vec![Cell::Null]];
        r.types = vec!["VARCHAR".into()];
        assert!(!r.column_is_numeric(0));
        assert!(column_right_aligned(&r, 0, Some("DECIMAL(18,4)")));
        assert!(column_right_aligned(&r, 0, None), "plain numeric text");
        assert!(!column_right_aligned(&r, 0, Some("VARCHAR")));
    }
    #[test]
    fn theme_is_saved_loaded_and_falls_back_to_ink() {
        let mut app = ParqApp::default();
        assert_eq!(app.look, theme::Look::Character);
        app.look = theme::Look::Light;
        app.saved_look = theme::Look::Light;
        let mut store = MemStore(std::collections::HashMap::new());
        app.save_prefs(&mut store);
        let mut restored = ParqApp::default();
        restored.load_prefs(&store);
        assert_eq!(restored.look, theme::Look::Light);

        for bad in ["", "solarized", "??"] {
            let mut bad_store = MemStore(std::collections::HashMap::new());
            bad_store.set_string(PREF_THEME, bad.into());
            let mut restored = ParqApp {
                look: theme::Look::Light,
                ..Default::default()
            };
            restored.load_prefs(&bad_store);
            assert_eq!(restored.look, theme::Look::Character, "{bad:?}");
        }
        // A launch override changes the display but not what gets saved.
        let overridden = ParqApp {
            saved_look: theme::Look::Light,
            look: theme::Look::Character,
            ..Default::default()
        };
        let mut store2 = MemStore(std::collections::HashMap::new());
        overridden.save_prefs(&mut store2);
        assert_eq!(store2.get_string(PREF_THEME).as_deref(), Some("light"));

        let empty = MemStore(std::collections::HashMap::new());
        let mut fresh = ParqApp::default();
        fresh.load_prefs(&empty);
        assert_eq!(fresh.look, theme::Look::Character);
    }
}
