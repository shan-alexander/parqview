//! Main egui application — folder tree + schema + results + SQL, independent scrolls.

use std::borrow::Cow;
use std::path::PathBuf;
use std::time::Duration;

use eframe::egui;
use egui_extras::{Column, TableBuilder};

use crate::derive::{self, DerivedCol};
use crate::duck::{self, Cell, QueryResult};
use crate::jobs::{self, JobKind, JobOutput, LoadedFile, OpenOutcome, Runtime};
use crate::theme;
use crate::tree::{FolderTree, TreeAction};

const IDLE_HINT: &str = "Open a folder · parquet · csv · json · jsonl · sql";

/// What the status bar is showing. Data (`result`, `schema`) stays put while loading.
#[derive(Debug)]
enum Screen {
    Idle,
    Loading { label: String },
    Ready { status: String },
    Failed { message: String },
}

pub struct ParqApp {
    tree: FolderTree,
    open_path: Option<PathBuf>,
    total_rows: Option<u64>,
    schema: Option<QueryResult>,
    result: Option<QueryResult>,
    /// Ethereal derived columns for the open data file.
    derived: Vec<DerivedCol>,
    sql: String,
    screen: Screen,
    /// Job id the status bar is waiting on. Older results are ignored.
    inflight: Option<u64>,
    runtime: Runtime,
    preview_limit: u64,
    /// `total_rows` counts the open file. Show it beside the grid only for that preview.
    show_file_total: bool,
    show_schema: bool,
    theme_applied: bool,
    /// `None` until the worker reports. Avoids a false "missing" flash at startup.
    duckdb_version: Option<String>,
    duckdb_checked: bool,
}

impl Default for ParqApp {
    fn default() -> Self {
        Self {
            tree: FolderTree::default(),
            open_path: None,
            total_rows: None,
            schema: None,
            result: None,
            derived: Vec::new(),
            sql: String::new(),
            screen: Screen::Idle,
            inflight: None,
            runtime: Runtime::spawn(),
            preview_limit: 100,
            show_file_total: false,
            show_schema: true,
            theme_applied: false,
            duckdb_version: None,
            duckdb_checked: false,
        }
    }
}

impl ParqApp {
    pub fn new(cc: &eframe::CreationContext<'_>, initial: Option<PathBuf>) -> Self {
        egui_extras::install_image_loaders(&cc.egui_ctx);
        let mut app = Self::default();
        theme::apply_theme(&cc.egui_ctx);
        app.theme_applied = true;

        let plan = startup_from(initial);
        if let Some(root) = plan.root {
            app.tree.set_root(root);
        }
        if let Some(selected) = plan.selected {
            app.tree.selected = Some(selected);
        }
        if let Some(path) = plan.load_sql {
            app.load_sql_file(path);
        } else if let Some(path) = plan.open_data {
            app.open_data_file(path);
        }
        app
    }

    fn load_sql_file(&mut self, path: PathBuf) {
        match std::fs::read_to_string(&path) {
            Ok(s) => {
                self.tree.selected = Some(path.clone());
                self.sql = s;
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
                "unsupported type (want parquet/csv/json/jsonl): {}",
                path.display()
            ));
            return;
        }
        self.tree.selected = Some(path.clone());
        self.start_job(JobKind::Open {
            path,
            preview_limit: self.preview_limit,
        });
    }

    fn apply_open(&mut self, outcome: OpenOutcome) {
        match outcome {
            OpenOutcome::Rejected { message } => {
                self.screen = Screen::Failed { message };
            }
            OpenOutcome::Loaded(loaded) => {
                let LoadedFile {
                    path,
                    total_rows,
                    schema,
                    derived,
                    sql,
                    result,
                    status,
                    error,
                } = *loaded;
                self.open_path = Some(path.clone());
                self.tree.selected = Some(path);
                self.total_rows = total_rows;
                self.schema = schema;
                self.derived = derived;
                self.sql = sql;
                self.result = result;
                self.show_file_total = true;
                if let Some(message) = error {
                    self.screen = Screen::Failed { message };
                } else {
                    self.screen = Screen::Ready { status };
                }
            }
        }
    }

    fn run_sql(&mut self) {
        let sql = self.sql.trim().to_string();
        if sql.is_empty() {
            self.fail_now("SQL is empty".into());
            return;
        }
        self.start_job(JobKind::Sql { sql });
    }

    fn apply_query(&mut self, r: QueryResult) {
        let status = format!(
            "✓ query  ·  {} cols  ·  {} rows  ·  {} ms",
            r.columns.len(),
            r.rows.len(),
            r.elapsed_ms
        );
        self.result = Some(r);
        self.show_file_total = false;
        self.screen = Screen::Ready { status };
    }

    fn run_describe(&mut self) {
        let Some(path) = self.open_path.clone() else {
            self.fail_now("open a data file first (parquet/csv/json/jsonl)".into());
            return;
        };
        if !FolderTree::is_tabular(&path) {
            self.fail_now("Describe table needs a tabular file open".into());
            return;
        }
        self.start_job(JobKind::Describe { path });
    }

    fn apply_describe(&mut self, r: QueryResult, summary: String) {
        let status = format!("✓ {summary}  ·  {} ms", r.elapsed_ms);
        self.result = Some(r);
        self.show_file_total = false;
        self.screen = Screen::Ready { status };
    }

    fn copy_results(&mut self, ctx: &egui::Context) {
        let Some(r) = &self.result else {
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
        let (id, label) = self.runtime.submit(kind);
        self.inflight = Some(id);
        self.screen = Screen::Loading { label };
    }

    /// Show `message` and drop any in-flight DuckDB work so it cannot overwrite it.
    fn fail_now(&mut self, message: String) {
        self.runtime.cancel();
        self.inflight = None;
        self.screen = Screen::Failed { message };
    }

    fn note_ready(&mut self, status: String) {
        if self.inflight.is_none() {
            self.screen = Screen::Ready { status };
        }
    }

    fn note_failed(&mut self, message: String) {
        if self.inflight.is_none() {
            self.screen = Screen::Failed { message };
        }
    }

    fn poll_jobs(&mut self) {
        loop {
            match self.runtime.try_recv() {
                Ok(jobs::JobEvent::Version(result)) => {
                    self.duckdb_checked = true;
                    self.duckdb_version = result.ok();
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
            JobOutput::Sql(Err(message)) => self.screen = Screen::Failed { message },
            JobOutput::Describe(Ok((result, summary))) => self.apply_describe(result, summary),
            JobOutput::Describe(Err(message)) => self.screen = Screen::Failed { message },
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
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if !self.theme_applied {
            theme::apply_theme(ctx);
            self.theme_applied = true;
        }
        self.poll_jobs();
        if matches!(self.screen, Screen::Loading { .. }) {
            ctx.request_repaint_after(Duration::from_millis(50));
        }

        // ── Top bar ──────────────────────────────────────────────────────
        egui::TopBottomPanel::top("top")
            .frame(
                egui::Frame::new()
                    .fill(theme::BG_PANEL)
                    .inner_margin(egui::Margin::symmetric(12, 8))
                    .stroke(egui::Stroke::new(1.0_f32, theme::BORDER)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.heading(
                        egui::RichText::new("parqview")
                            .color(theme::ACCENT)
                            .strong(),
                    );
                    ui.label(
                        egui::RichText::new("parquet · csv · json · jsonl · sql")
                            .small()
                            .color(theme::TEXT_MUTED),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.checkbox(&mut self.show_schema, "schema");
                        ui.add(
                            egui::DragValue::new(&mut self.preview_limit)
                                .range(1..=50_000)
                                .prefix("limit ")
                                .speed(5.0),
                        );
                        if let Some(ver) = &self.duckdb_version {
                            ui.label(
                                egui::RichText::new(format!("🦆 {ver}"))
                                    .small()
                                    .color(theme::OK),
                            )
                            .on_hover_text("DuckDB CLI is available on PATH");
                        } else if self.duckdb_checked {
                            ui.label(
                                egui::RichText::new("⚠️ DuckDB missing")
                                    .small()
                                    .color(theme::ERR),
                            )
                            .on_hover_text("DuckDB CLI not found on PATH!\nInstall DuckDB:\n• macOS: brew install duckdb\n• Windows: winget install DuckDB.DuckDB\n• Linux: nix-env -iA nixpkgs.duckdb / apt install duckdb");
                        } else {
                            ui.label(
                                egui::RichText::new("checking duckdb…")
                                    .small()
                                    .color(theme::TEXT_MUTED),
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
                    .fill(theme::BG_PANEL)
                    .inner_margin(egui::Margin::symmetric(12, 4))
                    .stroke(egui::Stroke::new(1.0_f32, theme::BORDER)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| match &self.screen {
                    Screen::Idle => {
                        ui.colored_label(theme::TEXT_MUTED, IDLE_HINT);
                    }
                    Screen::Loading { label } => {
                        ui.add(egui::Spinner::new().size(12.0).color(theme::ACCENT));
                        ui.colored_label(theme::ACCENT, label);
                    }
                    Screen::Ready { status } => {
                        ui.colored_label(theme::OK, status);
                    }
                    Screen::Failed { message } => {
                        ui.colored_label(theme::ERR, format!("✗ {message}"));
                    }
                });
            });

        // ── SQL editor ───────────────────────────────────────────────────
        egui::TopBottomPanel::bottom("sql_panel")
            .resizable(true)
            .default_height(180.0)
            .min_height(100.0)
            .frame(
                egui::Frame::new()
                    .fill(theme::BG)
                    .inner_margin(egui::Margin::same(10)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    theme::section_label(ui, "SQL");
                    ui.add_space(8.0);
                    let run = ui
                        .add(
                            egui::Button::new(
                                egui::RichText::new("▶  Run").color(theme::BG).strong(),
                            )
                            .fill(theme::ACCENT)
                            .corner_radius(6),
                        )
                        .on_hover_text("Ctrl+Enter");
                    if run.clicked()
                        || ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Enter))
                    {
                        self.run_sql();
                    }
                    if ui
                        .button("Describe table")
                        .on_hover_text(
                            "Grain detection + column profiles (coverage, uniqueness, quantiles)",
                        )
                        .clicked()
                    {
                        self.run_describe();
                    }
                    if ui
                        .button("SELECT * LIMIT …")
                        .on_hover_text("Reset SQL for current data file (includes derived cols)")
                        .clicked()
                    {
                        if let Some(p) = &self.open_path {
                            if FolderTree::is_tabular(p) {
                                self.sql = derive::select_star_from(
                                    "data",
                                    &self.derived,
                                    self.preview_limit,
                                );
                            }
                        }
                    }
                    if ui.button("Clear").clicked() {
                        self.sql.clear();
                    }
                });
                ui.add_space(4.0);

                egui::ScrollArea::vertical()
                    .id_salt("sql_editor_scroll")
                    .auto_shrink([false, false])
                    .max_height(ui.available_height())
                    .show(ui, |ui| {
                        ui.add(
                            egui::TextEdit::multiline(&mut self.sql)
                                .desired_width(f32::INFINITY)
                                .desired_rows(6)
                                .font(egui::TextStyle::Monospace)
                                .frame(true)
                                .hint_text("SELECT * FROM 'file.parquet' LIMIT 100"),
                        );
                    });
            });

        // ── Left: folder tree ────────────────────────────────────────────
        egui::SidePanel::left("tree_panel")
            .resizable(true)
            .default_width(280.0)
            .min_width(180.0)
            .frame(theme::panel_frame())
            .show(ctx, |ui| {
                theme::section_label(ui, "Files");
                ui.label(
                    egui::RichText::new(".parquet  .csv  .json  .jsonl  .sql")
                        .small()
                        .color(theme::TEXT_MUTED),
                );
                ui.label(
                    egui::RichText::new("Σ .sql → click to load")
                        .small()
                        .color(theme::TEXT_MUTED),
                );
                ui.add_space(4.0);
                let avail = ui.available_height();
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), avail),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        if let Some(act) = self.tree.ui(ui) {
                            match act {
                                TreeAction::OpenData(p) => self.open_data_file(p),
                                TreeAction::LoadSql(p) => self.load_sql_file(p),
                            }
                        }
                    },
                );
            });

        // ── Right: schema ────────────────────────────────────────────────
        if self.show_schema {
            egui::SidePanel::right("schema_panel")
                .resizable(true)
                .default_width(240.0)
                .min_width(160.0)
                .frame(theme::panel_frame())
                .show(ctx, |ui| {
                    theme::section_label(ui, "Schema");
                    if let Some(path) = &self.open_path {
                        ui.label(
                            egui::RichText::new(
                                path.file_name().and_then(|s| s.to_str()).unwrap_or("file"),
                            )
                            .monospace()
                            .color(theme::TEXT),
                        );
                        if let Some(n) = self.total_rows {
                            ui.label(
                                egui::RichText::new(format!("{n} rows"))
                                    .small()
                                    .color(theme::TEXT_MUTED),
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

                                        ui.horizontal(|ui| {
                                            let lbl = ui.label(
                                                egui::RichText::new(col_name)
                                                    .strong()
                                                    .color(theme::TEXT),
                                            );
                                            if let Some(d) = derived_col {
                                                let num_badge =
                                                    if d.is_numeric() { " [num]" } else { "" };
                                                lbl.on_hover_text(format!(
                                                    "{}{}\nType: {}\nNote: {}",
                                                    d.name,
                                                    num_badge,
                                                    d.data_type_label(),
                                                    d.note
                                                ));
                                            }

                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    let type_str = if let Some(d) = derived_col {
                                                        d.data_type_label()
                                                    } else {
                                                        col_type
                                                    };
                                                    let type_text = egui::RichText::new(type_str)
                                                        .small()
                                                        .monospace()
                                                        .color(if derived_col.is_some() {
                                                            theme::ACCENT
                                                        } else {
                                                            theme::ACCENT_DIM
                                                        });
                                                    ui.label(type_text);
                                                },
                                            );
                                        });
                                        ui.add_space(2.0);
                                    }
                                }
                            } else {
                                ui.weak("No schema");
                            }
                        });
                });
        }

        // ── Center: results (horizontal + vertical scroll) ───────────────
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(theme::BG)
                    .inner_margin(egui::Margin::same(12)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    theme::section_label(ui, "Results");
                    if let Some(r) = &self.result {
                        let hint_str = results_summary(
                            r.columns.len(),
                            r.rows.len(),
                            self.show_file_total.then_some(self.total_rows).flatten(),
                        );
                        ui.label(
                            egui::RichText::new(hint_str)
                                .small()
                                .color(theme::TEXT_MUTED),
                        )
                        .on_hover_text(format!("Executed SQL:\n{}", r.sql));
                    }
                    if ui
                        .small_button("Refresh")
                        .on_hover_text("Re-preview open file")
                        .clicked()
                    {
                        if let Some(p) = self.open_path.clone() {
                            if FolderTree::is_tabular(&p) {
                                self.open_data_file(p);
                            }
                        }
                    }
                    if ui
                        .small_button("Copy")
                        .on_hover_text("Copy results as TSV to clipboard")
                        .clicked()
                    {
                        self.copy_results(ctx);
                    }
                });
                ui.add_space(6.0);

                let Some(result) = self.result.as_ref() else {
                    ui.vertical_centered(|ui| {
                        ui.add_space(40.0);
                        if let Screen::Loading { label } = &self.screen {
                            ui.add(egui::Spinner::new().size(28.0).color(theme::ACCENT));
                            ui.add_space(8.0);
                            ui.label(
                                egui::RichText::new(label)
                                    .size(16.0)
                                    .color(theme::ACCENT),
                            );
                        } else {
                            ui.label(
                                egui::RichText::new("No results yet")
                                    .size(16.0)
                                    .color(theme::TEXT_MUTED),
                            );
                            ui.label(
                                egui::RichText::new(
                                    "Pick a data file, or write SQL and Run · Describe table for profiles",
                                )
                                .small()
                                .color(theme::TEXT_MUTED),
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
                let numeric: Vec<bool> = (0..result.columns.len())
                    .map(|i| result.column_is_numeric(i))
                    .collect();
                let cols = &result.columns;
                let rows = &result.rows;
                let avail_h = ui.available_height().max(120.0);
                let col_w = 140.0_f32;
                let index_w = 52.0_f32;
                let table_w = index_w + (cols.len() as f32) * col_w;

                // Independent horizontal scroll for wide results.
                egui::ScrollArea::horizontal()
                    .id_salt("results_hscroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.set_min_width(table_w.max(ui.available_width()));
                        TableBuilder::new(ui)
                            .striped(true)
                            .resizable(true)
                            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                            .column(Column::exact(index_w).resizable(false))
                            .columns(
                                Column::initial(col_w)
                                    .at_least(80.0)
                                    .clip(true)
                                    .resizable(true),
                                cols.len(),
                            )
                            .vscroll(true)
                            .min_scrolled_height(avail_h - 8.0)
                            .max_scroll_height(avail_h - 8.0)
                            .header(22.0, |mut header| {
                                header.col(|ui| {
                                    ui.label(
                                        egui::RichText::new("#")
                                            .small()
                                            .color(theme::TEXT_MUTED),
                                    )
                                    .on_hover_text("Row in this result");
                                });
                                for c in cols {
                                    header.col(|ui| {
                                        ui.label(
                                            egui::RichText::new(c)
                                                .strong()
                                                .color(theme::ACCENT)
                                                .small(),
                                        );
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
                                                        .color(theme::TEXT_MUTED),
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
                                            .truncate();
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
                                            response.on_hover_ui(|ui| {
                                                ui.label(
                                                    egui::RichText::new(cell_hover(cell))
                                                        .monospace(),
                                                );
                                            });
                                        });
                                    }
                                });
                            });
                    });
            });
    }
}

/// Rows returned, plus the open file's row count when this grid is that file's preview.
fn results_summary(columns: usize, shown: usize, file_rows: Option<u64>) -> String {
    match file_rows {
        Some(total) => format!("{columns} × {shown} shown / {total} in file"),
        None => format!("{columns} × {shown}"),
    }
}

/// Shown text and color for one grid cell. Hover text is built separately.
fn cell_face(cell: &Cell) -> (String, egui::Color32) {
    match cell {
        Cell::Null => ("null".to_string(), theme::TEXT_MUTED),
        Cell::Bool(b) => {
            let s = if *b { "true" } else { "false" }.to_string();
            (s, theme::TEXT)
        }
        Cell::Text(s) if s.is_empty() => ("∅".to_string(), theme::TEXT_MUTED),
        Cell::Text(s) | Cell::Number(s) => (preview_line(s), theme::TEXT),
    }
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
            if let Screen::Failed { message } = &app.screen {
                panic!("error opening {f}: {message}");
            }
            assert!(app.result.is_some(), "no result for {f}");
            let r = app.result.as_ref().unwrap();
            assert!(!r.columns.is_empty(), "empty columns for {f}");
        }
    }

    #[test]
    fn missing_file_fails_on_the_ui_thread() {
        let mut app = ParqApp::default();
        app.open_data_file(PathBuf::from("this-file-does-not-exist.parquet"));
        assert!(app.inflight.is_none());
        match &app.screen {
            Screen::Failed { message } => assert!(message.contains("not found"), "{message}"),
            other => panic!("expected a failure, got {other:?}"),
        }
    }

    #[test]
    fn query_runs_without_blocking_the_caller() {
        let probe = std::process::Command::new("duckdb")
            .arg("--version")
            .output();
        if probe.is_err() {
            return;
        }
        let mut app = ParqApp::default();
        app.sql = "SELECT 7 AS n".into();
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
}
