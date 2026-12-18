//! Project search and replace: the sidebar's SEARCH tab (Ctrl+Alt+F / Ctrl+Shift+F). Port of
//! copane's `files/SearchPanel.tsx` on `duet_core::project_search`, which runs on a thread.
//!
//! Results are grouped by file. Enter or a click opens a match and keeps the keyboard in the
//! list; Esc goes back to the editor. ▸ (or Ctrl+F) adds the replace row with ⇄ All (Alt+Enter or
//! Ctrl+Enter, after a confirm). Aa / ab / .* (Alt+C / Alt+W / Alt+R) toggle case, whole word,
//! regex. On the selected row ⇄ replaces just it and × hides it (Replace all then skips it).

use super::{ConfirmAction, CopaneApp, Focus, Modal, NoticeKind};
use crate::style::{self, c};
use duet_core::project_search::{self as ps, FileMatches, SearchOptions};
use duet_core::theme::ui as col;
use egui::text::{CCursor, CCursorRange, LayoutJob, TextFormat};
use egui::{Align2, FontId, Frame, Key, Margin, Modifiers, RichText, Sense, Stroke, pos2, vec2};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Query,
    Replace,
    Files,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    File(usize),
    Hit(usize, usize),
}

struct Job {
    cancel: Arc<AtomicBool>,
    rx: Receiver<Result<ps::SearchResults, String>>,
}

#[derive(Default)]
pub struct SearchPanel {
    pub query: String,
    pub replace: String,
    pub files: String,
    /// `Some(true)`: Aa on. Off is smart case.
    case: bool,
    word: bool,
    regex: bool,
    pub show_replace: bool,
    pub field: Option<Field>,
    /// Select the query's text on the next frame (after a seed).
    select_all: bool,
    results: Option<ps::SearchResults>,
    /// The options the results (or the running job) are for.
    searched: Option<SearchOptions>,
    error: Option<String>,
    job: Option<Job>,
    /// The query changed: search once this passes (a short pause while typing).
    due: Option<Instant>,
    selected: usize,
    /// Matches hidden with ×, as (path, line).
    dismissed: HashSet<(PathBuf, usize)>,
    collapsed: HashSet<PathBuf>,
    /// Scroll the selected row into view.
    scroll_to_sel: bool,
}

impl SearchPanel {
    fn options(&self) -> SearchOptions {
        let (include, exclude) = ps::parse_globs(&self.files);
        SearchOptions {
            query: self.query.clone(),
            regex: self.regex,
            case_sensitive: self.case.then_some(true),
            whole_word: self.word,
            include,
            exclude,
            ..Default::default()
        }
    }

    fn rows(&self) -> Vec<Row> {
        let mut out = vec![];
        let Some(r) = &self.results else { return out };
        for (fi, f) in r.files.iter().enumerate() {
            let hits: Vec<usize> = (0..f.matches.len()).filter(|&mi| !self.dismissed.contains(&(f.path.clone(), f.matches[mi].line))).collect();
            if hits.is_empty() {
                continue;
            }
            out.push(Row::File(fi));
            if !self.collapsed.contains(&f.path) {
                out.extend(hits.into_iter().map(|mi| Row::Hit(fi, mi)));
            }
        }
        out
    }

    fn visible_hits(&self) -> usize {
        let Some(r) = &self.results else { return 0 };
        r.files.iter().flat_map(|f| f.matches.iter().map(move |m| (&f.path, m.line))).filter(|(p, l)| !self.dismissed.contains(&((*p).clone(), *l))).count()
    }

    fn dismissed_lines(&self, path: &Path) -> Vec<usize> {
        self.dismissed.iter().filter(|(p, _)| p == path).map(|(_, l)| *l).collect()
    }

    /// Start (or restart) the search for the current fields, unless the results are for them.
    fn tick(&mut self, root: &Path, ctx: &egui::Context, force: bool) {
        if let Some(job) = &self.job {
            match job.rx.try_recv() {
                Ok(res) => {
                    self.job = None;
                    match res {
                        Ok(r) => {
                            self.results = Some(r);
                            self.error = None;
                        }
                        Err(e) => {
                            self.results = None;
                            self.error = Some(e);
                        }
                    }
                    let n = self.rows().len();
                    self.selected = self.selected.min(n.saturating_sub(1));
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.job = None,
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        let opts = self.options();
        if !force && self.searched.as_ref() == Some(&opts) {
            return;
        }
        if opts.query.trim().chars().count() < 2 {
            self.cancel();
            self.results = None;
            self.error = None;
            self.searched = Some(opts);
            return;
        }
        if !force {
            let due = *self.due.get_or_insert_with(|| Instant::now() + Duration::from_millis(200));
            if Instant::now() < due {
                ctx.request_repaint_after(due - Instant::now());
                return;
            }
        }
        self.due = None;
        let fresh = self.searched.as_ref().is_none_or(|s| s.query != opts.query || s.regex != opts.regex || s.case_sensitive != opts.case_sensitive || s.whole_word != opts.whole_word || s.include != opts.include || s.exclude != opts.exclude);
        if fresh && !force {
            self.dismissed.clear();
            self.selected = 0;
        }
        self.cancel();
        self.searched = Some(opts.clone());
        if let Err(e) = ps::Matcher::new(&opts) {
            self.results = None;
            self.error = Some(e);
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = channel();
        let (root, flag, ctx2) = (root.to_path_buf(), Arc::clone(&cancel), ctx.clone());
        std::thread::spawn(move || {
            let r = ps::search_project(&root, &opts, &flag);
            if !flag.load(Ordering::Relaxed) {
                let _ = tx.send(r);
                ctx2.request_repaint();
            }
        });
        self.job = Some(Job { cancel, rx });
    }

    fn cancel(&mut self) {
        if let Some(j) = self.job.take() {
            j.cancel.store(true, Ordering::Relaxed);
        }
    }

    fn status(&self) -> (String, bool) {
        if let Some(e) = &self.error {
            return (format!("Invalid regex: {e}"), true);
        }
        if self.query.trim().chars().count() < 2 {
            return ("Type to search all files".into(), false);
        }
        let Some(r) = &self.results else { return ("Searching…".into(), false) };
        let hits = self.visible_hits();
        let files = self.rows().iter().filter(|r| matches!(r, Row::File(_))).count();
        let more = if r.truncated { "+" } else { "" };
        let hidden = if self.dismissed.is_empty() { String::new() } else { format!(" · {} hidden", self.dismissed.len()) };
        (format!("{hits}{more} in {}{hidden}", plural(files, "file")), false)
    }
}

fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

fn clip(s: &str) -> String {
    if s.chars().count() > 18 { format!("{}…", s.chars().take(17).collect::<String>()) } else { s.to_string() }
}

/// Keys the panel handles itself while it has the keyboard; the keymap leaves them alone.
pub fn panel_owns(key: Key, m: Modifiers) -> bool {
    let cmd = m.command || m.ctrl;
    match key {
        Key::Escape | Key::Tab | Key::Enter | Key::ArrowUp | Key::ArrowDown | Key::PageUp | Key::PageDown => true,
        Key::F => cmd && !m.shift && !m.alt,
        Key::W | Key::R => m.alt && !cmd,
        Key::C => m.alt != cmd,
        Key::A | Key::Z | Key::Y | Key::X | Key::V => cmd && !m.alt,
        _ => false,
    }
}

impl CopaneApp {
    /// Ctrl+Alt+F: the SEARCH tab with the keyboard in its query, seeded with the selection or
    /// the word under the cursor (from the editor); everything in it selected.
    pub(super) fn open_search(&mut self, replace: bool) {
        if !self.fs.is_local() {
            return self.notify("Search in a server's project isn't supported yet: Go to file (⌘P) works", NoticeKind::Info);
        }
        let seed = if self.focus == Focus::Editor || self.focus == Focus::Find {
            self.buffers.active().and_then(|b| {
                let t = &b.text;
                let sel = t.selected_text();
                if !sel.is_empty() {
                    return (!sel.contains('\n')).then_some(sel);
                }
                let (s, e) = t.word_at(t.primary().head);
                (e > s).then(|| t.slice(s, e))
            })
        } else {
            None
        };
        let p = &mut self.search;
        if let Some(s) = seed {
            p.query = s;
        }
        if replace {
            p.show_replace = true;
        }
        p.field = Some(Field::Query);
        p.select_all = true;
        self.tree_visible = true;
        self.maximized = None;
        self.git.sidebar = super::git::Sidebar::Search;
        self.focus = Focus::Search;
    }

    /// Open a match; in the panel the keyboard stays in the list, so ↓ Enter walks the results.
    fn search_open(&mut self, path: &Path, line: usize, col: usize, len: usize) {
        self.record_jump();
        if self.buffers.by_path(path).is_none_or(|b| self.buffers.active_id() != Some(b.id)) {
            self.open_file(path);
        }
        if let Some(b) = self.buffers.active_mut()
            && b.path == path
        {
            let line = line.min(b.text.len_lines().saturating_sub(1));
            let start = b.text.line_col_to_pos(line, col);
            let end = b.text.line_col_to_pos(line, col + len);
            b.text.selections = vec![duet_core::text::Selection { anchor: start, head: end }];
            self.rv.reveal = true;
        }
        self.focus = Focus::Search;
    }

    /// Replace in one file: the open buffer in place (one undo step, left unsaved), else on disk.
    /// `only`: just these lines. Returns the number of replacements.
    fn search_replace_file(&mut self, fm: &FileMatches, opts: &SearchOptions, only: Option<&[usize]>) -> Result<usize, String> {
        let skip = self.search.dismissed_lines(&fm.path);
        let replacement = self.search.replace.clone();
        if let Some(id) = self.buffers.by_path(&fm.path).map(|b| b.id) {
            let Some(b) = self.buffers.by_id_mut(id) else { return Ok(0) };
            let text = b.text.text();
            let (new, n) = ps::replace_in_text_lines(&text, opts, &replacement, only, &skip)?;
            if new != text {
                b.text.set_text(&new);
                b.text.break_undo_group();
            }
            return Ok(n);
        }
        let mut sub = fm.clone();
        sub.matches.retain(|m| !skip.contains(&m.line) && only.is_none_or(|o| o.contains(&m.line)));
        let rep = ps::replace_in_files(std::slice::from_ref(&sub), opts, &replacement)?;
        if !rep.skipped.is_empty() {
            return Err(format!("{} changed on disk since the search; search again", fm.rel));
        }
        Ok(rep.replacements)
    }

    fn search_replace_row(&mut self, row: Row) {
        let (Some(r), Some(opts)) = (self.search.results.clone(), self.search.searched.clone()) else { return };
        let (fi, only) = match row {
            Row::File(fi) => (fi, None),
            Row::Hit(fi, mi) => (fi, Some(vec![r.files[fi].matches[mi].line])),
        };
        let fm = &r.files[fi];
        let open = self.buffers.by_path(&fm.path).is_some();
        match self.search_replace_file(fm, &opts, only.as_deref()) {
            Ok(0) => self.notify("Nothing to replace", NoticeKind::Info),
            Ok(_) => {
                let at = match only {
                    Some(l) => format!("{}:{}", fm.rel, l[0] + 1),
                    None => fm.rel.clone(),
                };
                let undo = if open { " (Ctrl+Z undoes)" } else { "" };
                self.notify(format!("Replaced in {at}{undo}"), NoticeKind::Info);
            }
            Err(e) => self.notify(e, NoticeKind::Error),
        }
        self.search_again();
    }

    fn search_replace_all_ask(&mut self) {
        let p = &self.search;
        if !p.show_replace || p.error.is_some() {
            return;
        }
        let files = p.rows().iter().filter(|r| matches!(r, Row::File(_))).count();
        if files == 0 {
            self.notify("Nothing to replace", NoticeKind::Info);
            return;
        }
        let skipped = if p.dismissed.is_empty() { String::new() } else { format!(" ({} skipped)", p.dismissed.len()) };
        let body = format!("{}: \"{}\" → \"{}\"{skipped}", plural(files, "file"), clip(&p.query), clip(&p.replace));
        self.modal = Some(Modal::Confirm {
            title: "Replace in files".into(),
            body,
            options: vec![("Replace all (y)".into(), ConfirmAction::SearchReplaceAll), ("Cancel (n)".into(), ConfirmAction::Cancel)],
        });
    }

    pub(super) fn search_replace_all(&mut self) {
        let (Some(r), Some(opts)) = (self.search.results.clone(), self.search.searched.clone()) else { return };
        let mut n = 0;
        let mut errors = vec![];
        for fm in &r.files {
            match self.search_replace_file(fm, &opts, None) {
                Ok(k) if k > 0 => n += 1,
                Ok(_) => {}
                Err(e) => errors.push(e),
            }
        }
        if let Some(e) = errors.first() {
            self.notify(format!("Replaced in {}; {e}", plural(n, "file")), NoticeKind::Warn);
        } else {
            self.notify(format!("Replaced in {} (open files: Ctrl+Z undoes)", plural(n, "file")), NoticeKind::Info);
        }
        self.search_again();
    }

    pub(super) fn search_refresh(&mut self) {
        self.search_again();
    }

    pub(super) fn search_collapse_all(&mut self) {
        if let Some(r) = &self.search.results {
            self.search.collapsed = r.files.iter().map(|f| f.path.clone()).collect();
            self.search.selected = 0;
        }
    }

    /// After a replace: search again, keeping the selection where it was.
    fn search_again(&mut self) {
        let root = self.root.clone();
        self.search.tick(&root, &self.ctx.clone(), true);
    }

    fn search_choose(&mut self, row: Row) {
        let Some(r) = &self.search.results else { return };
        match row {
            Row::File(fi) => {
                let p = r.files[fi].path.clone();
                if !self.search.collapsed.remove(&p) {
                    self.search.collapsed.insert(p);
                }
            }
            Row::Hit(fi, mi) => {
                let f = &r.files[fi];
                let m = &f.matches[mi];
                let len = m.ranges.first().map_or(0, |(s, e)| e - s);
                let (path, line, col) = (f.path.clone(), m.line, m.col);
                self.search_open(&path, line, col, len);
            }
        }
    }

    fn search_dismiss(&mut self, row: Row) {
        let Some(r) = &self.search.results else { return };
        match row {
            Row::File(fi) => {
                let f = &r.files[fi];
                for m in &f.matches {
                    self.search.dismissed.insert((f.path.clone(), m.line));
                }
            }
            Row::Hit(fi, mi) => {
                let f = &r.files[fi];
                self.search.dismissed.insert((f.path.clone(), f.matches[mi].line));
            }
        }
        let n = self.search.rows().len();
        self.search.selected = self.search.selected.min(n.saturating_sub(1));
    }

    /// The panel's own keys (see `panel_owns`), consumed before its text fields see them.
    fn search_keys(&mut self, ui: &mut egui::Ui, rows: &[Row], page: usize) {
        if self.focus != Focus::Search || self.modal.is_some() {
            return;
        }
        enum A {
            Leave,
            ToggleReplace,
            Case,
            Word,
            Regex,
            Field(bool),
            ReplaceAll,
            Choose,
            Move(isize),
        }
        let a = ui.input_mut(|i| {
            let alt = Modifiers::ALT;
            if i.consume_key(Modifiers::NONE, Key::Escape) {
                Some(A::Leave)
            } else if i.consume_key(Modifiers::COMMAND, Key::F) {
                Some(A::ToggleReplace)
            } else if i.consume_key(alt, Key::C) {
                Some(A::Case)
            } else if i.consume_key(alt, Key::W) {
                Some(A::Word)
            } else if i.consume_key(alt, Key::R) {
                Some(A::Regex)
            } else if i.consume_key(Modifiers::SHIFT, Key::Tab) {
                Some(A::Field(false))
            } else if i.consume_key(Modifiers::NONE, Key::Tab) {
                Some(A::Field(true))
            } else if i.consume_key(alt, Key::Enter) || i.consume_key(Modifiers::COMMAND, Key::Enter) {
                Some(A::ReplaceAll)
            } else if i.consume_key(Modifiers::NONE, Key::Enter) {
                Some(A::Choose)
            } else if i.consume_key(Modifiers::NONE, Key::ArrowDown) {
                Some(A::Move(1))
            } else if i.consume_key(Modifiers::NONE, Key::ArrowUp) {
                Some(A::Move(-1))
            } else if i.consume_key(Modifiers::NONE, Key::PageDown) {
                Some(A::Move(page as isize))
            } else if i.consume_key(Modifiers::NONE, Key::PageUp) {
                Some(A::Move(-(page as isize)))
            } else {
                None
            }
        });
        let p = &mut self.search;
        match a {
            None => {}
            Some(A::Leave) => self.focus = Focus::Editor,
            Some(A::ToggleReplace) => {
                p.show_replace = !p.show_replace;
                if !p.show_replace && p.field == Some(Field::Replace) {
                    p.field = Some(Field::Query);
                }
            }
            Some(A::Case) => p.case = !p.case,
            Some(A::Word) => p.word = !p.word,
            Some(A::Regex) => p.regex = !p.regex,
            Some(A::Field(fwd)) => {
                let fields: &[Field] = if p.show_replace { &[Field::Query, Field::Replace, Field::Files] } else { &[Field::Query, Field::Files] };
                let i = fields.iter().position(|f| Some(*f) == p.field).unwrap_or(0);
                let n = fields.len();
                p.field = Some(fields[if fwd { (i + 1) % n } else { (i + n - 1) % n }]);
            }
            Some(A::ReplaceAll) => self.search_replace_all_ask(),
            Some(A::Choose) => {
                if let Some(r) = rows.get(p.selected.min(rows.len().saturating_sub(1))).copied() {
                    self.search_choose(r);
                }
            }
            Some(A::Move(d)) if !rows.is_empty() => {
                p.selected = (p.selected as isize + d).clamp(0, rows.len() as isize - 1) as usize;
                p.scroll_to_sel = true;
            }
            Some(A::Move(_)) => {}
        }
    }

    pub(super) fn search_panel(&mut self, ui: &mut egui::Ui) {
        let root = self.root.clone();
        let ctx = ui.ctx().clone();
        self.search.tick(&root, &ctx, false);
        let rows = self.search.rows();
        let row_h = style::ROW_H;
        let page = ((ui.available_height() - 110.0) / row_h).max(1.0) as usize;
        self.search_keys(ui, &rows, page);
        let rows = self.search.rows();
        let active = self.focus == Focus::Search && self.modal.is_none();
        let ids = [egui::Id::unique("duet-search-query"), egui::Id::unique("duet-search-replace"), egui::Id::unique("duet-search-files")];
        let mut toggle_replace = false;
        let mut replace_all = false;
        Frame::new().inner_margin(Margin { left: 8, right: 8, top: 6, bottom: 2 }).show(ui, |ui| {
            ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
            let p = &mut self.search;
            let mut field_row = |ui: &mut egui::Ui, which: Field, text: &mut String, hint: &str| {
                let w = ui.available_width().max(40.0);
                let id = ids[which as usize];
                let r = ui.add(egui::TextEdit::singleline(text).id(id).hint_text(hint).desired_width(w).font(egui::TextStyle::Monospace));
                if r.clicked() || r.gained_focus() {
                    p.field = Some(which);
                    self.focus = Focus::Search;
                }
            };
            // The toggles above the fields: replace on the left, match options on the right.
            ui.horizontal(|ui| {
                let label = RichText::new(format!("{} Replace", if p.show_replace { style::icon::CHEVRON_DOWN } else { style::icon::CHEVRON_RIGHT })).size(12.0).color(c(col::DIM));
                if ui.add(egui::Button::new(label).frame_when_inactive(false)).on_hover_text("Toggle replace (Ctrl+F)").clicked() {
                    toggle_replace = true;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if style::icon_button_text(ui, ".*", "Regular expression (Alt+R)", p.regex).clicked() {
                        p.regex = !p.regex;
                    }
                    if style::icon_button_text(ui, "ab", "Whole word (Alt+W)", p.word).clicked() {
                        p.word = !p.word;
                    }
                    if style::icon_button_text(ui, "Aa", "Match case (Alt+C)", p.case).clicked() {
                        p.case = !p.case;
                    }
                });
            });
            field_row(ui, Field::Query, &mut p.query, "Search");
            if p.show_replace {
                // The fields take what the button leaves: a row wider than the panel makes the
                // resizable sidebar grow every frame.
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let any = !rows.is_empty();
                        let b = egui::Button::new(RichText::new("⇄ All").size(12.0).color(if any { c(col::TEXT) } else { c(col::DIM) })).fill(if any { c(col::ACCENT_DIM) } else { egui::Color32::TRANSPARENT });
                        if ui.add_enabled(any, b).on_hover_text("Replace all (Alt+Enter)").clicked() {
                            replace_all = true;
                        }
                        field_row(ui, Field::Replace, &mut p.replace, "Replace");
                    });
                });
            }
            field_row(ui, Field::Files, &mut p.files, "files: src/**, !*.test.ts");
            let (status, bad) = p.status();
            ui.label(RichText::new(status).size(12.0).color(if bad { c(col::ERROR) } else { c(col::DIM) }));
        });
        // The keyboard follows `field` while the panel has it.
        let p = &mut self.search;
        if active {
            let field = p.field.unwrap_or(Field::Query);
            let field = if field == Field::Replace && !p.show_replace { Field::Query } else { field };
            let id = ids[field as usize];
            if !ui.memory(|m| m.has_focus(id)) {
                ui.memory_mut(|m| m.request_focus(id));
            }
            if std::mem::take(&mut p.select_all)
                && let Some(mut st) = egui::TextEdit::load_state(ui.ctx(), id)
            {
                let len = p.query.chars().count();
                st.cursor.set_char_range(Some(CCursorRange::two(CCursor::new(0), CCursor::new(len))));
                st.store(ui.ctx(), id);
            }
        } else {
            for id in ids {
                if ui.memory(|m| m.has_focus(id)) {
                    ui.memory_mut(|m| m.surrender_focus(id));
                }
            }
        }
        if toggle_replace {
            p.show_replace = !p.show_replace;
            p.field = Some(if p.show_replace { Field::Replace } else { Field::Query });
            self.focus = Focus::Search;
        }
        if replace_all {
            self.search_replace_all_ask();
        }
        ui.painter().hline(ui.available_rect_before_wrap().x_range(), ui.cursor().top(), Stroke::new(1.0, c(col::DIVIDER)));
        self.search_results(ui, &rows, active);
    }

    fn search_results(&mut self, ui: &mut egui::Ui, rows: &[Row], active: bool) {
        let Some(res) = self.search.results.clone() else { return };
        let row_h = style::ROW_H;
        let sel = self.search.selected.min(rows.len().saturating_sub(1));
        let replace = self.search.show_replace.then(|| self.search.replace.clone());
        let opts = self.search.searched.clone().unwrap_or_default();
        let scroll = std::mem::take(&mut self.search.scroll_to_sel);
        let mut chosen = None;
        let mut replace_row = None;
        let mut dismiss = None;
        let mut hover_sel = None;
        egui::ScrollArea::vertical().id_salt("search-results").auto_shrink([false, false]).show_rows(ui, row_h, rows.len(), |ui, range| {
            for i in range {
                let row = rows[i];
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
                if scroll && i == sel {
                    ui.scroll_to_rect(rect, None);
                }
                if resp.hovered() && ui.ctx().input(|i| i.pointer.delta() != egui::Vec2::ZERO) {
                    hover_sel = Some(i);
                }
                let is_sel = i == sel;
                if is_sel {
                    ui.painter().rect_filled(rect, 0.0, if active { c(col::SELECTION_BG) } else { c(col::TAB_ACTIVE_BG) });
                } else if resp.hovered() {
                    ui.painter().rect_filled(rect, 0.0, c(col::CURRENT_LINE_BG));
                }
                // ⇄ and × on the selected row; a file's count otherwise.
                let mut right = rect.right() - 6.0;
                if is_sel {
                    let mut btn = |glyph: &str, tip: &str, color| {
                        let r = egui::Rect::from_min_size(pos2(right - 22.0, rect.top() + 1.0), vec2(22.0, row_h - 2.0));
                        let b = ui.interact(r, ui.scope_id().with(("search-btn", i, glyph.to_string())), Sense::click()).on_hover_text(tip);
                        if b.hovered() {
                            ui.painter().rect_filled(r, 3.0, c(col::ACCENT_DIM));
                        }
                        ui.painter().text(r.center(), Align2::CENTER_CENTER, glyph, FontId::proportional(13.0), color);
                        right -= 24.0;
                        b.clicked()
                    };
                    if btn("×", "Hide (Replace all skips it)", c(col::DIM)) {
                        dismiss = Some(row);
                    }
                    if replace.is_some() && btn("⇄", "Replace", c(col::ACCENT)) {
                        replace_row = Some(row);
                    }
                }
                let font = FontId::proportional(13.0);
                match row {
                    Row::File(fi) => {
                        let f = &res.files[fi];
                        let open = self.search.collapsed.contains(&f.path);
                        let mut x = rect.left() + 8.0;
                        ui.painter().text(pos2(x, rect.center().y), Align2::LEFT_CENTER, if open { "▸" } else { "▾" }, font.clone(), c(col::DIM));
                        x += 14.0;
                        let name = f.rel.rsplit('/').next().unwrap_or(&f.rel);
                        if let Some(icon) = duet_core::icons::icon_for(name, false, false, self.config.tree.icons) {
                            ui.painter().text(pos2(x, rect.center().y), Align2::LEFT_CENTER, icon.glyph, FontId::monospace(13.0), c(icon.color));
                            x += 18.0;
                        }
                        let dir = f.rel.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
                        let mut job = LayoutJob::default();
                        job.append(name, 0.0, TextFormat::simple(font.clone(), c(col::TEXT)));
                        job.append(dir, 6.0, TextFormat::simple(FontId::proportional(12.0), c(col::DIM)));
                        job.wrap.max_width = (right - x - 24.0).max(10.0);
                        job.wrap.max_rows = 1;
                        job.wrap.break_anywhere = true;
                        let g = ui.painter().layout_job(job);
                        ui.painter().galley(pos2(x, rect.center().y - g.size().y / 2.0), g, c(col::TEXT));
                        if !is_sel {
                            let n = f.matches.iter().filter(|m| !self.search.dismissed.contains(&(f.path.clone(), m.line))).map(|m| m.ranges.len()).sum::<usize>();
                            style::badge(ui.painter(), pos2(rect.right() - 16.0, rect.center().y), n, c(col::SEGMENT_BG));
                        }
                    }
                    Row::Hit(fi, mi) => {
                        let m = &res.files[fi].matches[mi];
                        let job = hit_job(&m.text, m.ranges.first().copied(), replace.as_deref(), &opts, is_sel, (right - rect.left() - 34.0).max(10.0));
                        let g = ui.painter().layout_job(job);
                        ui.painter().galley(pos2(rect.left() + 34.0, rect.center().y - g.size().y / 2.0), g, c(col::TEXT));
                    }
                }
                if resp.clicked() && dismiss.is_none() && replace_row.is_none() {
                    chosen = Some((i, row));
                }
            }
        });
        if let Some(i) = hover_sel {
            self.search.selected = i;
        }
        if let Some(r) = dismiss {
            self.search_dismiss(r);
        } else if let Some(r) = replace_row {
            self.search_replace_row(r);
        } else if let Some((i, r)) = chosen {
            self.search.selected = i;
            self.focus = Focus::Search;
            self.search_choose(r);
        }
    }
}

/// One result line: leading indentation dropped, long text before the match shortened so the
/// match stays visible; with replace on, the match struck in red and the replacement after it.
fn hit_job(text: &str, range: Option<(usize, usize)>, replace: Option<&str>, opts: &SearchOptions, selected: bool, width: f32) -> LayoutJob {
    let chars: Vec<char> = text.chars().collect();
    let (s, e) = range.unwrap_or((0, 0));
    let (s, e) = (s.min(chars.len()), e.min(chars.len()));
    let lead = chars.iter().take_while(|c| c.is_whitespace()).count().min(s);
    let pre: String = chars[lead..s].iter().collect();
    let pre = if pre.chars().count() > 16 { format!("…{}", pre.chars().rev().take(15).collect::<Vec<_>>().into_iter().rev().collect::<String>()) } else { pre };
    let matched: String = chars[s..e].iter().collect();
    let post: String = chars[e..].iter().collect();
    let font = FontId::monospace(12.5);
    let base = if selected { c(col::TEXT) } else { c(col::DIM) };
    let mut job = LayoutJob::default();
    job.append(&pre, 0.0, TextFormat::simple(font.clone(), base));
    match replace {
        None => job.append(&matched, 0.0, TextFormat { background: c(col::FIND_MATCH_BG), ..TextFormat::simple(font.clone(), c(col::WARN)) }),
        Some(rep) => {
            job.append(&matched, 0.0, TextFormat { strikethrough: Stroke::new(1.0, c(col::ERROR)), background: c(col::DIFF_REMOVED_BG), ..TextFormat::simple(font.clone(), c(col::ERROR)) });
            let shown = ps::preview_replacement(opts, &matched, rep);
            job.append(&shown, 0.0, TextFormat { background: c(col::DIFF_ADDED_BG), ..TextFormat::simple(font.clone(), c(col::OK)) });
        }
    }
    job.append(&post, 0.0, TextFormat::simple(font, base));
    job.wrap.max_width = width;
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job
}
