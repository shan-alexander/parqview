//! Folder tree browser. Data files, `.sql`, and directories.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};

use eframe::egui;

use crate::motion;
use crate::theme;

const SUPPORTED_EXT: &[&str] = &[
    "parquet", "csv", "tsv", "json", "jsonl", "ndjson", "xlsx", "arrow", "arrows", "feather", "sql",
];

/// Shown when a path is not a table this program can open.
pub const DATA_KINDS: &str = "parquet/csv/json/jsonl/xlsx/arrow";

#[derive(Debug, Clone)]
pub struct DirEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
}

/// Result of interacting with the tree.
#[derive(Debug, Clone)]
pub enum TreeAction {
    /// Open tabular data (left-click on data file).
    OpenData(PathBuf),
    /// Load SQL into editor (context menu only).
    LoadSql(PathBuf),
    /// Put `SELECT * FROM` this file or folder into the editor.
    SelectStar(PathBuf),
}

#[derive(Default)]
pub struct FolderTree {
    pub root: Option<PathBuf>,
    expanded: HashSet<PathBuf>,
    cache: HashMap<PathBuf, Vec<DirEntry>>,
    pub selected: Option<PathBuf>,
    pub error: Option<String>,
    /// Case-insensitive substring. Blank shows every entry.
    filter: String,
    /// Set by the find shortcut. The next draw focuses the filter and selects its text.
    focus_filter: bool,
    /// Row to bring into view after a key press. Cleared once painted.
    scroll_to: Option<usize>,
}

pub fn path_breadcrumbs(path: &Path) -> Vec<(String, PathBuf)> {
    let mut crumbs = Vec::new();
    let mut current = PathBuf::new();

    for component in path.components() {
        match component {
            std::path::Component::RootDir => {
                current.push(std::path::MAIN_SEPARATOR.to_string());
                crumbs.push(("/".to_string(), current.clone()));
            }
            std::path::Component::Prefix(prefix) => {
                let s = prefix.as_os_str().to_string_lossy().to_string();
                current.push(&s);
                crumbs.push((s, current.clone()));
            }
            std::path::Component::Normal(name) => {
                let s = name.to_string_lossy().to_string();
                current.push(&s);
                crumbs.push((s, current.clone()));
            }
            _ => {}
        }
    }
    crumbs
}

impl FolderTree {
    pub fn focus_filter(&mut self) {
        self.focus_filter = true;
    }

    pub fn set_root(&mut self, root: PathBuf) {
        self.root = Some(root.clone());
        self.expanded.clear();
        self.cache.clear();
        self.expanded.insert(root);
        self.error = None;
        self.selected = None;
    }

    pub fn refresh(&mut self) {
        self.cache.clear();
        self.error = None;
    }

    pub fn is_supported(path: &Path) -> bool {
        path.extension()
            .and_then(|e| e.to_str())
            .map(|e| SUPPORTED_EXT.iter().any(|s| e.eq_ignore_ascii_case(s)))
            .unwrap_or(false)
    }

    pub fn is_sql(path: &Path) -> bool {
        path.extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("sql"))
            .unwrap_or(false)
    }

    pub fn is_tabular(path: &Path) -> bool {
        if path.is_dir() {
            return Self::dir_has_tabular(path);
        }
        Self::is_supported(path) && !Self::is_sql(path)
    }

    pub fn dir_has_tabular(dir: &Path) -> bool {
        // Hive layouts keep files under key=value directories, not in the root.
        let mut budget = 2000u32;
        Self::dir_has_tabular_at(dir, 8, &mut budget)
    }

    fn dir_has_tabular_at(dir: &Path, depth: u32, budget: &mut u32) -> bool {
        if depth == 0 || *budget == 0 {
            return false;
        }
        let Ok(rd) = fs::read_dir(dir) else {
            return false;
        };
        let mut subdirs = Vec::new();
        for ent in rd.flatten() {
            let name = ent.file_name();
            if name.to_string_lossy().starts_with('.') {
                continue;
            }
            let path = ent.path();
            if path.is_dir() {
                subdirs.push(path);
            } else if Self::is_supported(&path) && !Self::is_sql(&path) {
                return true;
            }
        }
        for sub in subdirs {
            if *budget == 0 {
                return false;
            }
            *budget -= 1;
            if Self::dir_has_tabular_at(&sub, depth - 1, budget) {
                return true;
            }
        }
        false
    }

    pub fn is_jsonl(path: &Path) -> bool {
        path.extension()
            .and_then(|e| e.to_str())
            .map(|e| {
                let e = e.to_ascii_lowercase();
                e == "jsonl" || e == "ndjson"
            })
            .unwrap_or(false)
    }

    fn list_dir(&mut self, dir: &Path) -> &[DirEntry] {
        if !self.cache.contains_key(dir) {
            let mut entries = Vec::new();
            match fs::read_dir(dir) {
                Ok(rd) => {
                    for ent in rd.flatten() {
                        let path = ent.path();
                        let name = ent.file_name().to_string_lossy().to_string();
                        if name.starts_with('.') {
                            continue;
                        }
                        let is_dir = path.is_dir();
                        if is_dir {
                            entries.push(DirEntry {
                                name,
                                path,
                                is_dir: true,
                            });
                        } else if Self::is_supported(&path) {
                            entries.push(DirEntry {
                                name,
                                path,
                                is_dir: false,
                            });
                        }
                    }
                    entries.sort_by(|a, b| {
                        b.is_dir
                            .cmp(&a.is_dir)
                            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                    });
                }
                Err(e) => {
                    self.error = Some(format!("read {}: {e}", dir.display()));
                }
            }
            self.cache.insert(dir.to_path_buf(), entries);
        }
        self.cache.get(dir).map(|v| v.as_slice()).unwrap_or(&[])
    }

    /// Draw tree; returns open/load actions.
    /// `motion` eases the selected file's highlight. Off snaps it.
    pub fn ui(&mut self, ui: &mut egui::Ui, motion: bool) -> Option<TreeAction> {
        let mut action = None;
        let root = match &self.root {
            Some(r) => r.clone(),
            None => {
                ui.weak("No folder open");
                ui.add_space(6.0);
                if ui.button("Open folder…").clicked() {
                    if let Some(p) = rfd::FileDialog::new().pick_folder() {
                        self.set_root(p);
                    }
                }
                return None;
            }
        };

        let mut new_root = None;

        ui.horizontal(|ui| {
            if let Some(parent) = root.parent() {
                if motion::button(ui, motion, motion::ButtonKind::Small, "Up")
                    .on_hover_text(format!("Navigate upstream to: {}", parent.display()))
                    .clicked()
                {
                    new_root = Some(parent.to_path_buf());
                }
            }
            if motion::button(ui, motion, motion::ButtonKind::Small, "Reload")
                .on_hover_text("Refresh folder tree")
                .clicked()
            {
                self.refresh();
            }
            if motion::button(ui, motion, motion::ButtonKind::Small, "CWD")
                .on_hover_text("Reset root to current working directory")
                .clicked()
            {
                if let Ok(cwd) = std::env::current_dir() {
                    new_root = Some(cwd);
                }
            }
            if motion::button(ui, motion, motion::ButtonKind::Small, "Browse…")
                .on_hover_text("Choose a folder via OS dialog")
                .clicked()
            {
                if let Some(p) = rfd::FileDialog::new().pick_folder() {
                    new_root = Some(p);
                }
            }
        });

        ui.add_space(2.0);

        let crumbs = path_breadcrumbs(&root);
        ui.horizontal_wrapped(|ui| {
            let last_idx = crumbs.len().saturating_sub(1);
            for (idx, (label, target_path)) in crumbs.into_iter().enumerate() {
                let is_last = idx == last_idx;
                let text = if is_last {
                    egui::RichText::new(&label).strong().color(theme::accent())
                } else {
                    egui::RichText::new(&label).color(theme::text_muted())
                };
                if ui
                    .link(text)
                    .on_hover_text(format!("Navigate upstream to {}", target_path.display()))
                    .clicked()
                {
                    new_root = Some(target_path);
                }
                if !is_last && label != "/" {
                    ui.label(egui::RichText::new("/").small().color(theme::text_muted()));
                }
            }
        });

        if let Some(nr) = new_root {
            self.set_root(nr);
            return None;
        }

        ui.add_space(4.0);
        ui.separator();

        let mut filter_focused = false;
        let filter_id = egui::Id::new("parqview_tree_filter");
        ui.horizontal(|ui| {
            if ui.memory(|mem| mem.has_focus(filter_id))
                && ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
            {
                self.filter.clear();
            }
            let width = if self.filter.trim().is_empty() {
                ui.available_width()
            } else {
                (ui.available_width() - 28.0).max(40.0)
            };
            let mut output = egui::TextEdit::singleline(&mut self.filter)
                .id(filter_id)
                .hint_text("Filter names")
                .desired_width(width)
                .show(ui);
            let find = ui.ctx().format_shortcut(&egui::KeyboardShortcut::new(
                egui::Modifiers::COMMAND,
                egui::Key::F,
            ));
            output.response = output
                .response
                .on_hover_text(format!("{find} focuses the filter. Escape clears it."));
            if self.focus_filter {
                output.response.request_focus();
                let end = self.filter.chars().count();
                output
                    .state
                    .cursor
                    .set_char_range(Some(egui::text::CCursorRange::two(
                        egui::text::CCursor::new(0),
                        egui::text::CCursor::new(end),
                    )));
                output.state.store(ui.ctx(), output.response.id);
                self.focus_filter = false;
                filter_focused = true;
            } else {
                filter_focused = output.response.has_focus();
            }
            if !self.filter.is_empty()
                && motion::button(ui, motion, motion::ButtonKind::Small, "×")
                    .on_hover_text("Clear filter")
                    .clicked()
            {
                self.filter.clear();
            }
        });
        ui.add_space(4.0);

        self.ensure_listed(&root);
        if let Some(key_action) = self.handle_keys(ui, &root, filter_focused) {
            action = Some(key_action);
        }
        self.ensure_listed(&root);
        let total = self.row_count(&root);
        let row_h = ui.spacing().interact_size.y;
        egui::ScrollArea::both()
            .id_salt("folder_tree_scroll")
            .auto_shrink([false, false])
            .show_rows(ui, row_h, total, |ui, range| {
                // Reserved so the sliding selection paints behind the rows.
                let highlight_slot = ui.painter().add(egui::Shape::Noop);
                let mut selected_rect = None;
                if let Some(index) = self.scroll_to.take() {
                    let y = index as f32 * (row_h + ui.spacing().item_spacing.y);
                    ui.scroll_to_rect(
                        egui::Rect::from_min_size(egui::pos2(0.0, y), egui::vec2(1.0, row_h)),
                        Some(egui::Align::Center),
                    );
                }
                for row in self.rows_in(&root, range) {
                    if let Some(a) = self.draw_row(ui, &row, motion, &mut selected_rect) {
                        action = Some(a);
                    }
                }
                let slide = motion::slide_rect(
                    ui.ctx(),
                    motion,
                    egui::Id::new("tree_selection_slide"),
                    selected_rect,
                );
                if let Some(rect) = slide {
                    ui.painter().set(
                        highlight_slot,
                        egui::Shape::rect_filled(rect, 4.0, theme::bg_selected()),
                    );
                }
            });

        if let Some(err) = &self.error {
            ui.colored_label(theme::err(), err);
        }
        action
    }

    /// List `dir` and every expanded descendant. Drawing only paints a window of these rows.
    fn ensure_listed(&mut self, dir: &Path) {
        let children: Vec<PathBuf> = self
            .list_dir(dir)
            .iter()
            .filter(|e| e.is_dir)
            .map(|e| e.path.clone())
            .collect();
        for child in children {
            if self.expanded.contains(&child) {
                self.ensure_listed(&child);
            }
        }
    }

    fn filtering(&self) -> bool {
        !self.filter.trim().is_empty()
    }

    fn row_count(&self, dir: &Path) -> usize {
        if self.filtering() {
            return self.count_filtered(dir);
        }
        let Some(entries) = self.cache.get(dir) else {
            return 0;
        };
        let mut n = entries.len();
        for entry in entries {
            if entry.is_dir && self.expanded.contains(&entry.path) {
                n += self.row_count(&entry.path);
            }
        }
        n
    }

    fn count_filtered(&self, dir: &Path) -> usize {
        let plan = self.filtered_plan(dir);
        let mut n = 0;
        for (show, child) in plan {
            if show {
                n += 1;
            }
            if let Some(path) = child {
                n += self.count_filtered(&path);
            }
        }
        n
    }

    /// Rows in `range`, in the same order the tree paints them.
    fn rows_in(&self, dir: &Path, range: Range<usize>) -> Vec<TreeRow> {
        let mut out = Vec::new();
        let mut cursor = 0;
        if self.filtering() {
            self.collect_filtered(dir, 0, &range, &mut cursor, &mut out);
        } else {
            self.collect_rows(dir, 0, &range, &mut cursor, &mut out);
        }
        out
    }

    /// `(show this row, expanded child to walk)`.
    ///
    /// A directory that does not match stays visible when it is expanded and a
    /// descendant matches, so the path to that file does not disappear.
    fn filtered_plan(&self, dir: &Path) -> Vec<(bool, Option<PathBuf>)> {
        let needle = self.filter.trim().to_string();
        let n = self
            .cache
            .get(dir)
            .map(|entries| entries.len())
            .unwrap_or(0);
        let mut plan = Vec::with_capacity(n);
        for i in 0..n {
            let (name_hit, expanded, path) = {
                let entry = &self.cache.get(dir).expect("listed dir")[i];
                (
                    contains_ignore_ascii_case(&entry.name, &needle),
                    entry.is_dir && self.expanded.contains(&entry.path),
                    entry.is_dir.then(|| entry.path.clone()),
                )
            };
            let show = name_hit
                || expanded
                    && path
                        .as_ref()
                        .is_some_and(|p| self.has_visible_descendant(p));
            let child = expanded.then_some(path).flatten();
            plan.push((show, child));
        }
        plan
    }

    fn has_visible_descendant(&self, dir: &Path) -> bool {
        let needle = self.filter.trim().to_string();
        let n = self
            .cache
            .get(dir)
            .map(|entries| entries.len())
            .unwrap_or(0);
        for i in 0..n {
            let (hit, child) = {
                let entry = &self.cache.get(dir).expect("listed dir")[i];
                let hit = contains_ignore_ascii_case(&entry.name, &needle);
                let child = if !hit && entry.is_dir && self.expanded.contains(&entry.path) {
                    Some(entry.path.clone())
                } else {
                    None
                };
                (hit, child)
            };
            if hit
                || child
                    .as_ref()
                    .is_some_and(|path| self.has_visible_descendant(path))
            {
                return true;
            }
        }
        false
    }

    fn collect_filtered(
        &self,
        dir: &Path,
        depth: u32,
        range: &Range<usize>,
        cursor: &mut usize,
        out: &mut Vec<TreeRow>,
    ) {
        for (index, (show, child)) in self.filtered_plan(dir).into_iter().enumerate() {
            if *cursor >= range.end {
                return;
            }
            if show {
                if *cursor >= range.start {
                    if let Some(row) = self.row_at(dir, index, depth) {
                        out.push(row);
                    }
                }
                *cursor += 1;
            }
            if let Some(path) = child {
                self.collect_filtered(&path, depth + 1, range, cursor, out);
            }
        }
    }

    fn collect_rows(
        &self,
        dir: &Path,
        depth: u32,
        range: &Range<usize>,
        cursor: &mut usize,
        out: &mut Vec<TreeRow>,
    ) {
        let n = self
            .cache
            .get(dir)
            .map(|entries| entries.len())
            .unwrap_or(0);
        let mut i = 0;
        while i < n && *cursor < range.end {
            if *cursor < range.start {
                let (next_i, next_cursor, expand) = self.skip_above(dir, i, *cursor, range.start);
                i = next_i;
                *cursor = next_cursor;
                if let Some(path) = expand {
                    *cursor += 1;
                    i += 1;
                    self.collect_rows(&path, depth + 1, range, cursor, out);
                }
                continue;
            }
            let Some(row) = self.row_at(dir, i, depth) else {
                break;
            };
            let expanded = row.is_dir && self.expanded.contains(&row.path);
            let child = row.path.clone();
            out.push(row);
            *cursor += 1;
            i += 1;
            if expanded {
                self.collect_rows(&child, depth + 1, range, cursor, out);
            }
        }
    }

    /// Advance through rows strictly above `start`. An expanded directory is returned
    /// instead of skipped, because its children may fall inside the window.
    fn skip_above(
        &self,
        dir: &Path,
        mut i: usize,
        mut cursor: usize,
        start: usize,
    ) -> (usize, usize, Option<PathBuf>) {
        let Some(entries) = self.cache.get(dir) else {
            return (i, cursor, None);
        };
        while i < entries.len() && cursor < start {
            let entry = &entries[i];
            if entry.is_dir && self.expanded.contains(&entry.path) {
                return (i, cursor, Some(entry.path.clone()));
            }
            i += 1;
            cursor += 1;
        }
        (i, cursor, None)
    }

    fn row_at(&self, dir: &Path, index: usize, depth: u32) -> Option<TreeRow> {
        let entry = self.cache.get(dir)?.get(index)?;
        Some(TreeRow {
            depth,
            name: entry.name.clone(),
            path: entry.path.clone(),
            is_dir: entry.is_dir,
        })
    }

    fn handle_keys(
        &mut self,
        ui: &mut egui::Ui,
        root: &Path,
        filter_focused: bool,
    ) -> Option<TreeAction> {
        let typing_elsewhere = ui.ctx().wants_keyboard_input() && !filter_focused;
        if typing_elsewhere {
            return None;
        }
        let mods = egui::Modifiers::NONE;
        let (up, down, left, right, enter) = ui.input_mut(|input| {
            (
                input.count_and_consume_key(mods, egui::Key::ArrowUp),
                input.count_and_consume_key(mods, egui::Key::ArrowDown),
                if filter_focused {
                    0
                } else {
                    input.count_and_consume_key(mods, egui::Key::ArrowLeft)
                },
                if filter_focused {
                    0
                } else {
                    input.count_and_consume_key(mods, egui::Key::ArrowRight)
                },
                input.count_and_consume_key(mods, egui::Key::Enter),
            )
        });
        let mut action = None;
        for _ in 0..up {
            self.navigate(root, TreeKey::Up);
        }
        for _ in 0..down {
            self.navigate(root, TreeKey::Down);
        }
        for _ in 0..left {
            self.navigate(root, TreeKey::Left);
        }
        for _ in 0..right {
            self.navigate(root, TreeKey::Right);
        }
        for _ in 0..enter {
            action = self.navigate(root, TreeKey::Enter);
        }
        action
    }

    fn navigate(&mut self, root: &Path, key: TreeKey) -> Option<TreeAction> {
        match key {
            TreeKey::Up => self.move_selection(root, -1),
            TreeKey::Down => self.move_selection(root, 1),
            TreeKey::Left => self.collapse_or_parent(root),
            TreeKey::Right => self.expand_or_child(root),
            TreeKey::Enter => return self.activate_selected(root),
        }
        None
    }

    fn move_selection(&mut self, root: &Path, delta: isize) {
        let total = self.row_count(root);
        if total == 0 {
            return;
        }
        let current = self
            .selected
            .as_ref()
            .and_then(|path| self.index_of(root, path));
        let next = match current {
            Some(index) => {
                let next = index as isize + delta;
                if next < 0 {
                    0
                } else if next >= total as isize {
                    total - 1
                } else {
                    next as usize
                }
            }
            None => {
                if delta < 0 {
                    total - 1
                } else {
                    0
                }
            }
        };
        self.select_index(root, next);
    }

    fn select_index(&mut self, root: &Path, index: usize) {
        let Some(row) = self.rows_in(root, index..index + 1).into_iter().next() else {
            return;
        };
        self.selected = Some(row.path);
        self.scroll_to = Some(index);
    }

    fn collapse_or_parent(&mut self, root: &Path) {
        let Some(path) = self.selected.clone() else {
            return;
        };
        if path.is_dir() && self.expanded.contains(&path) {
            self.expanded.remove(&path);
            return;
        }
        let Some(parent) = path.parent() else {
            return;
        };
        if parent == root {
            return;
        }
        if let Some(index) = self.index_of(root, parent) {
            self.select_index(root, index);
        }
    }

    fn expand_or_child(&mut self, root: &Path) {
        let Some(path) = self.selected.clone() else {
            return;
        };
        if !path.is_dir() {
            return;
        }
        if !self.expanded.contains(&path) {
            self.expanded.insert(path);
            return;
        }
        let Some(index) = self.index_of(root, &path) else {
            return;
        };
        let Some(row) = self.rows_in(root, index + 1..index + 2).into_iter().next() else {
            return;
        };
        if row.path.starts_with(&path) {
            self.select_index(root, index + 1);
        }
    }

    fn activate_selected(&mut self, root: &Path) -> Option<TreeAction> {
        let visible = self
            .selected
            .as_ref()
            .and_then(|path| self.index_of(root, path))
            .is_some();
        if !visible {
            self.move_selection(root, 1);
        }
        let path = self.selected.clone()?;
        if path.is_dir() {
            if self.expanded.contains(&path) {
                self.expanded.remove(&path);
            } else {
                self.expanded.insert(path);
            }
            None
        } else {
            Some(activate_file(&path))
        }
    }

    fn index_of(&self, dir: &Path, target: &Path) -> Option<usize> {
        let mut cursor = 0;
        self.index_in(dir, target, &mut cursor)
    }

    fn index_in(&self, dir: &Path, target: &Path, cursor: &mut usize) -> Option<usize> {
        if self.filtering() {
            for (i, (show, child)) in self.filtered_plan(dir).into_iter().enumerate() {
                if show {
                    let path = self.row_at(dir, i, 0)?.path;
                    if path == target {
                        return Some(*cursor);
                    }
                    *cursor += 1;
                }
                if let Some(child) = child {
                    if let Some(found) = self.index_in(&child, target, cursor) {
                        return Some(found);
                    }
                }
            }
            return None;
        }
        let n = self
            .cache
            .get(dir)
            .map(|entries| entries.len())
            .unwrap_or(0);
        for i in 0..n {
            let (path, expanded) = {
                let entry = self.cache.get(dir)?.get(i)?;
                let expanded = entry.is_dir && self.expanded.contains(&entry.path);
                (entry.path.clone(), expanded)
            };
            if path == target {
                return Some(*cursor);
            }
            *cursor += 1;
            if expanded {
                if let Some(found) = self.index_in(&path, target, cursor) {
                    return Some(found);
                }
            }
        }
        None
    }

    fn draw_row(
        &mut self,
        ui: &mut egui::Ui,
        row: &TreeRow,
        motion: bool,
        selected_rect: &mut Option<egui::Rect>,
    ) -> Option<TreeAction> {
        let mut action = None;
        let indent = (row.depth as f32) * 14.0;
        if row.is_dir {
            let is_open = self.expanded.contains(&row.path);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.add_space(indent);
                let mark_h = ui.spacing().interact_size.y;
                let (mark_rect, mark_resp) =
                    ui.allocate_exact_size(egui::vec2(16.0, mark_h), egui::Sense::click());
                let (icon_rect, _) =
                    ui.allocate_exact_size(egui::vec2(16.0, mark_h), egui::Sense::hover());
                crate::icons::paint_folder(ui.painter(), icon_rect, theme::text_muted());
                let name = ui.selectable_label(
                    false,
                    egui::RichText::new(row.name.as_str()).color(theme::text()),
                );
                let resp = mark_resp.union(name);
                motion::paint_tree_disclosure(
                    ui,
                    mark_rect,
                    motion,
                    egui::Id::new("tree_disclosure").with(&row.path),
                    is_open,
                    resp.hovered(),
                    resp.is_pointer_button_down_on(),
                );
                if resp.clicked() {
                    if is_open {
                        self.expanded.remove(&row.path);
                    } else {
                        self.expanded.insert(row.path.clone());
                    }
                }
                resp.context_menu(|ui| {
                    if ui.button("Open folder as dataset").clicked() {
                        self.selected = Some(row.path.clone());
                        action = Some(TreeAction::OpenData(row.path.clone()));
                        ui.close_menu();
                    }
                    if ui
                        .button("Select *")
                        .on_hover_text("Put SELECT * FROM this folder into the editor")
                        .clicked()
                    {
                        self.selected = Some(row.path.clone());
                        action = Some(TreeAction::SelectStar(row.path.clone()));
                        ui.close_menu();
                    }
                });
            });
        } else {
            let selected = self.selected.as_ref() == Some(&row.path);
            let is_sql = Self::is_sql(&row.path);
            let resting = if is_sql {
                theme::text_muted()
            } else {
                theme::text()
            };
            ui.horizontal(|ui| {
                ui.add_space(indent + 4.0);
                let color = if selected { theme::accent() } else { resting };
                let (icon_rect, _) = ui.allocate_exact_size(
                    egui::vec2(16.0, ui.spacing().interact_size.y),
                    egui::Sense::hover(),
                );
                let icon_color = if selected { color } else { theme::text_muted() };
                crate::icons::paint_file(
                    ui.painter(),
                    icon_rect,
                    crate::icons::file_kind(&row.path),
                    icon_color,
                );
                ui.spacing_mut().item_spacing.x = 4.0;
                let resp = file_label(ui, row.name.clone(), color, egui::Color32::TRANSPARENT);
                if selected {
                    let row_rect = ui.max_rect();
                    let top = resp.rect.top().min(icon_rect.top());
                    let bottom = resp.rect.bottom().max(icon_rect.bottom());
                    *selected_rect = Some(egui::Rect::from_min_max(
                        egui::pos2(row_rect.left(), top),
                        egui::pos2(row_rect.right(), bottom),
                    ));
                }
                let activate = resp.clicked() || resp.double_clicked();

                if is_sql {
                    resp.context_menu(|ui| {
                        if ui.button("Load SQL into editor").clicked() {
                            self.selected = Some(row.path.clone());
                            action = Some(activate_file(&row.path));
                            ui.close_menu();
                        }
                    });
                    if activate {
                        self.selected = Some(row.path.clone());
                        action = Some(activate_file(&row.path));
                    }
                } else {
                    if activate {
                        self.selected = Some(row.path.clone());
                        action = Some(activate_file(&row.path));
                    }
                    resp.context_menu(|ui| {
                        if ui.button("Open").clicked() {
                            self.selected = Some(row.path.clone());
                            action = Some(activate_file(&row.path));
                            ui.close_menu();
                        }
                        if ui
                            .button("Select *")
                            .on_hover_text("Put SELECT * FROM this file into the editor")
                            .clicked()
                        {
                            self.selected = Some(row.path.clone());
                            action = Some(TreeAction::SelectStar(row.path.clone()));
                            ui.close_menu();
                        }
                    });
                }
            });
        }
        action
    }
}

#[derive(Clone, Copy)]
enum TreeKey {
    Up,
    Down,
    Left,
    Right,
    Enter,
}

struct TreeRow {
    depth: u32,
    name: String,
    path: PathBuf,
    is_dir: bool,
}

/// File row with our own highlight, so egui's selection fill does not snap.
fn file_label(
    ui: &mut egui::Ui,
    label: String,
    color: egui::Color32,
    fill: egui::Color32,
) -> egui::Response {
    let font = egui::TextStyle::Body.resolve(ui.style());
    let galley = ui.fonts(|fonts| fonts.layout_no_wrap(label, font, color));
    let text_size = galley.rect.size();
    let height = text_size.y.max(ui.spacing().interact_size.y);
    let (rect, mut resp) =
        ui.allocate_exact_size(egui::vec2(text_size.x, height), egui::Sense::click());
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect, 4.0, theme::hover().gamma_multiply(0.6));
    }
    if fill.a() > 0 {
        ui.painter().rect_filled(rect, 4.0, fill);
    }
    let pos = egui::pos2(rect.left(), rect.center().y - text_size.y * 0.5);
    ui.painter().galley(pos, galley, color);
    resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    resp
}

/// Left-click, Enter, and the context menu all use this.
fn activate_file(path: &Path) -> TreeAction {
    if FolderTree::is_sql(path) {
        TreeAction::LoadSql(path.to_path_buf())
    } else {
        TreeAction::OpenData(path.to_path_buf())
    }
}

fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    let haystack = haystack.as_bytes();
    let needle = needle.as_bytes();
    if needle.is_empty() {
        return true;
    }
    if needle.len() > haystack.len() {
        return false;
    }
    haystack
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn temp_workspace() -> TempDir {
        let path = std::env::temp_dir().join(format!(
            "parqview-tree-{}-{}",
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
    fn a_hive_folder_is_tabular_and_an_empty_one_is_not() {
        let hive = temp_workspace();
        let part = hive.0.join("symbol=AAPL").join("timeframe=5m");
        std::fs::create_dir_all(&part).unwrap();
        std::fs::write(part.join("obt.parquet"), b"").unwrap();
        assert!(FolderTree::is_tabular(&hive.0));

        let empty = temp_workspace();
        std::fs::create_dir(empty.0.join("notes")).unwrap();
        std::fs::write(empty.0.join("notes").join("readme.txt"), b"hi").unwrap();
        assert!(!FolderTree::is_tabular(&empty.0));
    }

    #[test]
    fn large_directory_keeps_every_row_addressable() {
        let dir = temp_workspace();
        std::fs::write(dir.0.join(".secret.csv"), "hidden\n").unwrap();
        std::fs::create_dir(dir.0.join("nested")).unwrap();
        std::fs::write(dir.0.join("nested").join("inside.csv"), "id\n").unwrap();
        for i in 0..350 {
            std::fs::write(dir.0.join(format!("f{i:03}.csv")), "id\n").unwrap();
        }

        let mut tree = FolderTree::default();
        tree.set_root(dir.0.clone());
        tree.ensure_listed(&dir.0);
        assert_eq!(
            tree.row_count(&dir.0),
            351,
            "dir plus 350 files, hidden skipped"
        );

        let all = tree.rows_in(&dir.0, 0..351);
        assert_eq!(all.len(), 351);
        assert_eq!(all[0].name, "nested");
        assert!(all[0].is_dir);
        assert_eq!(all[0].depth, 0);
        assert_eq!(all[300].name, "f299.csv");
        assert_eq!(all[350].name, "f349.csv");

        let past_old_cap = tree.rows_in(&dir.0, 300..351);
        assert_eq!(past_old_cap.len(), 51);
        assert_eq!(past_old_cap[0].name, "f299.csv");
        assert_eq!(past_old_cap[50].name, "f349.csv");
        assert!(tree.rows_in(&dir.0, 351..400).is_empty());

        let nested = dir.0.join("nested");
        tree.expanded.insert(nested);
        tree.ensure_listed(&dir.0);
        assert_eq!(tree.row_count(&dir.0), 352);
        let window = tree.rows_in(&dir.0, 0..3);
        assert_eq!(window[0].name, "nested");
        assert_eq!(window[1].name, "inside.csv");
        assert_eq!(window[1].depth, 1);
        assert_eq!(window[2].name, "f000.csv");
        let tail = tree.rows_in(&dir.0, 351..352);
        assert_eq!(tail[0].name, "f349.csv");
        assert_eq!(tail[0].depth, 0);
    }

    #[test]
    fn filter_keeps_matches_and_expanded_parents() {
        let dir = temp_workspace();
        std::fs::write(dir.0.join("alpha.csv"), "id\n").unwrap();
        std::fs::write(dir.0.join("beta.csv"), "id\n").unwrap();
        std::fs::create_dir(dir.0.join("nested")).unwrap();
        std::fs::write(dir.0.join("nested").join("inside.csv"), "id\n").unwrap();

        let mut tree = FolderTree::default();
        tree.set_root(dir.0.clone());
        tree.ensure_listed(&dir.0);

        tree.filter = "BETA".into();
        let rows = tree.rows_in(&dir.0, 0..10);
        assert_eq!(tree.row_count(&dir.0), 1);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "beta.csv");

        tree.filter = "inside".into();
        assert_eq!(
            tree.row_count(&dir.0),
            0,
            "collapsed parent hides the match"
        );

        tree.expanded.insert(dir.0.join("nested"));
        tree.ensure_listed(&dir.0);
        let rows = tree.rows_in(&dir.0, 0..10);
        assert_eq!(tree.row_count(&dir.0), 2);
        assert_eq!(rows[0].name, "nested");
        assert!(rows[0].is_dir);
        assert_eq!(rows[1].name, "inside.csv");
        assert_eq!(rows[1].depth, 1);

        tree.filter = "   ".into();
        assert_eq!(tree.row_count(&dir.0), 4);
    }

    #[test]
    fn activating_sql_loads_it_and_activating_a_table_opens_it() {
        match activate_file(Path::new("notes.sql")) {
            TreeAction::LoadSql(path) => assert_eq!(path, PathBuf::from("notes.sql")),
            other => panic!("expected LoadSql, got {other:?}"),
        }
        match activate_file(Path::new("rows.csv")) {
            TreeAction::OpenData(path) => assert_eq!(path, PathBuf::from("rows.csv")),
            other => panic!("expected OpenData, got {other:?}"),
        }
        match activate_file(Path::new("Q.SQL")) {
            TreeAction::LoadSql(_) => {}
            other => panic!("expected LoadSql, got {other:?}"),
        }
    }

    #[test]
    fn arrow_keys_move_through_visible_rows_and_enter_activates() {
        let dir = temp_workspace();
        std::fs::create_dir(dir.0.join("nested")).unwrap();
        std::fs::write(dir.0.join("nested").join("inside.csv"), "id\n").unwrap();
        std::fs::write(dir.0.join("alpha.csv"), "id\n").unwrap();
        std::fs::write(dir.0.join("beta.sql"), "SELECT 1;\n").unwrap();

        let mut tree = FolderTree::default();
        tree.set_root(dir.0.clone());
        tree.ensure_listed(&dir.0);

        assert!(tree.navigate(&dir.0, TreeKey::Down).is_none());
        assert_eq!(
            tree.selected.as_deref().and_then(|p| p.file_name()),
            Some(std::ffi::OsStr::new("nested"))
        );
        assert_eq!(tree.scroll_to, Some(0));

        tree.navigate(&dir.0, TreeKey::Right);
        assert!(tree.expanded.contains(&dir.0.join("nested")));
        tree.ensure_listed(&dir.0);

        tree.navigate(&dir.0, TreeKey::Down);
        assert_eq!(
            tree.selected.as_deref().and_then(|p| p.file_name()),
            Some(std::ffi::OsStr::new("inside.csv"))
        );

        tree.navigate(&dir.0, TreeKey::Left);
        assert_eq!(
            tree.selected.as_deref().and_then(|p| p.file_name()),
            Some(std::ffi::OsStr::new("nested"))
        );
        tree.navigate(&dir.0, TreeKey::Left);
        assert!(!tree.expanded.contains(&dir.0.join("nested")));

        tree.navigate(&dir.0, TreeKey::Up);
        assert_eq!(
            tree.selected.as_deref().and_then(|p| p.file_name()),
            Some(std::ffi::OsStr::new("nested")),
            "up from the first row stays put"
        );

        tree.filter = "beta".into();
        tree.ensure_listed(&dir.0);
        match tree.navigate(&dir.0, TreeKey::Enter) {
            Some(TreeAction::LoadSql(path)) => {
                assert_eq!(path.file_name().and_then(|n| n.to_str()), Some("beta.sql"));
            }
            other => panic!("expected to load beta.sql, got {other:?}"),
        }
    }
}
