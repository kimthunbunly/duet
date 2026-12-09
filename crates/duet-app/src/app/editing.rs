//! Editor features around the text view (copane's `FindBar.tsx`, `MultiEdit.tsx`,
//! `ConflictBar.tsx` and the syntax worker): find and replace, multi-cursor occurrences, word
//! wrap, merge-conflict blocks, the file-changed-on-disk merge, and syntax highlighting.

use super::{CopaneApp, Focus, Modal, NoticeKind};
use crate::editor_view::{Decorations, ViewState};
use crate::style::c;
use duet_core::buffers::BufferId;
use duet_core::conflicts::{Conflict, Side, conflict_at, find_conflicts, resolve};
use duet_core::diff::hunks;
use duet_core::search::{Match, add_next_occurrence, find_all, nearest_match, replace_matches, select_all_occurrences};
use duet_core::text::Selection;
use duet_core::theme::ui as col;
use egui::text::{CCursor, CCursorRange};
use egui::{Frame, Key, Margin, Modifiers, RichText};
use std::collections::HashMap;
use std::sync::Arc;

const FIND_LIMIT: usize = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Find,
    Replace,
}

#[derive(Default)]
pub struct FindState {
    pub open: bool,
    pub query: String,
    pub replace: String,
    pub show_replace: bool,
    /// Which field has (or should get) the keyboard.
    field: Option<Field>,
    /// Select the field's text on the next frame.
    select_all: bool,
    /// (buffer, text version, query) the matches belong to.
    key: Option<(BufferId, u64, String)>,
    pub matches: Arc<Vec<Match>>,
    pub current: Option<usize>,
}

/// Highlighting, wrap and conflicts, per buffer.
pub struct EditorState {
    pub views: HashMap<BufferId, ViewState>,
    pub syntax: duet_syntax::Service,
    pub wrap: bool,
    /// Merge-conflict blocks of a buffer at a text version.
    conflicts: HashMap<BufferId, (u64, Vec<Conflict>)>,
    pub find: FindState,
}

impl EditorState {
    pub fn new(ctx: &egui::Context, wrap: bool) -> Self {
        let ctx = ctx.clone();
        Self {
            views: HashMap::new(),
            syntax: duet_syntax::Service::new(move || ctx.request_repaint()),
            wrap,
            conflicts: HashMap::new(),
            find: FindState::default(),
        }
    }
}

impl CopaneApp {
    // ---- syntax ----

    /// Take finished highlights; ask for the active buffer's when its text changed.
    pub(super) fn syntax_tick(&mut self) {
        for r in self.ed.syntax.take() {
            let view = self.ed.views.entry(r.key).or_default();
            if r.version >= view.hl_version {
                view.hl_version = r.version;
                view.highlights = Some(r.lines);
            }
        }
        let max = self.config.editor.highlight_max_bytes;
        let Some(b) = self.buffers.active() else { return };
        let Some(lang) = duet_syntax::language_for(&b.name) else { return };
        let view = self.ed.views.entry(b.id).or_default();
        if view.hl_requested == Some(b.text.version) || b.text.len_chars() > max {
            return;
        }
        view.hl_requested = Some(b.text.version);
        self.ed.syntax.request(b.id, b.text.version, lang, b.text.text());
    }

    // ---- decorations ----

    pub(super) fn conflicts_of_active(&mut self) -> Vec<Conflict> {
        let Some(b) = self.buffers.active() else { return vec![] };
        if let Some((v, list)) = self.ed.conflicts.get(&b.id)
            && *v == b.text.version
        {
            return list.clone();
        }
        let list = find_conflicts(&b.text.text());
        self.ed.conflicts.insert(b.id, (b.text.version, list.clone()));
        list
    }

    pub(super) fn editing_decorations(&mut self, d: &mut Decorations) {
        d.conflicts = self.conflicts_of_active();
        if self.ed.find.open {
            self.refresh_matches(false);
            d.find = Some(self.ed.find.matches.clone());
            d.find_current = self.ed.find.current;
        }
    }

    // ---- find ----

    /// Recompute the matches when the text or the query changed. `jump`: select the one nearest
    /// the caret (as you type the query).
    fn refresh_matches(&mut self, jump: bool) {
        let Some(b) = self.buffers.active() else { return };
        let key = (b.id, b.text.version, self.ed.find.query.clone());
        if self.ed.find.key.as_ref() == Some(&key) {
            return;
        }
        let query_changed = self.ed.find.key.as_ref().is_none_or(|k| k.2 != key.2 || k.0 != key.0);
        let matches = find_all(&b.text.text(), &self.ed.find.query, false, FIND_LIMIT);
        let p = b.text.primary();
        let (line, col) = b.text.pos_to_line_col(if query_changed { p.start() } else { p.head });
        self.ed.find.current = nearest_match(&matches, line, col);
        self.ed.find.matches = Arc::new(matches);
        self.ed.find.key = Some(key);
        if jump && query_changed {
            self.select_match();
        }
    }

    fn select_match(&mut self) {
        let Some(i) = self.ed.find.current else { return };
        let Some(m) = self.ed.find.matches.get(i).copied() else { return };
        if let Some(b) = self.buffers.active_mut() {
            let a = b.text.line_col_to_pos(m.line, m.start);
            let e = b.text.line_col_to_pos(m.line, m.end);
            b.text.selections = vec![Selection { anchor: a, head: e }];
            self.rv.reveal = true;
        }
    }

    fn find_go(&mut self, dir: isize) {
        self.refresh_matches(false);
        let n = self.ed.find.matches.len();
        if n == 0 {
            return;
        }
        let cur = self.ed.find.current.unwrap_or(0) as isize;
        // The current match is "selected" only when the selection is on it; else start there.
        let on_it = self.buffers.active().is_some_and(|b| {
            let p = b.text.primary();
            let m = self.ed.find.matches[cur as usize];
            b.text.pos_to_line_col(p.start()) == (m.line, m.start) && !p.is_empty()
        });
        let next = if on_it || dir < 0 { (cur + dir).rem_euclid(n as isize) } else { cur };
        self.ed.find.current = Some(next as usize);
        self.select_match();
    }

    pub(super) fn open_find(&mut self, replace: bool) {
        let f = &mut self.ed.find;
        if f.open && self.focus == Focus::Find && !replace {
            // Ctrl+F again: toggle the replace row.
            f.show_replace = !f.show_replace;
            f.field = Some(if f.show_replace { Field::Replace } else { Field::Find });
            return;
        }
        // Like VS Code: the selection, or else the word under the cursor.
        if let Some(b) = self.buffers.active() {
            let p = b.text.primary();
            let seed = if p.is_empty() {
                let (s, e) = b.text.word_at(p.head);
                if e > s && b.text.char_at(s).is_some_and(duet_core::text::is_word) { b.text.slice(s, e) } else { String::new() }
            } else {
                b.text.slice(p.start(), p.end())
            };
            if !seed.is_empty() && !seed.contains('\n') {
                f.query = seed;
            }
        }
        f.open = true;
        f.key = None;
        f.show_replace |= replace;
        f.field = Some(if replace && !f.query.is_empty() { Field::Replace } else { Field::Find });
        f.select_all = true;
        self.focus = Focus::Find;
    }

    pub(super) fn close_find(&mut self) {
        self.ed.find.open = false;
        self.focus = Focus::Editor;
    }

    fn replace(&mut self, all: bool) {
        self.refresh_matches(false);
        let f = &self.ed.find;
        if f.matches.is_empty() {
            return;
        }
        let (matches, rep, cur) = (f.matches.clone(), f.replace.clone(), f.current);
        let Some(b) = self.buffers.active_mut() else { return };
        let text = b.text.text();
        if all {
            b.text.set_text(&replace_matches(&text, &matches, &rep, None));
            self.notify(format!("Replaced {} match{}", matches.len(), if matches.len() == 1 { "" } else { "es" }), NoticeKind::Info);
        } else if let Some(i) = cur {
            let m = matches[i];
            b.text.set_text(&replace_matches(&text, &matches, &rep, Some(i)));
            // Stay where the replaced text ends: the next match is next.
            let pos = b.text.line_col_to_pos(m.line, m.start + rep.chars().count());
            b.text.set_caret(pos);
            self.refresh_matches(false);
            self.select_match();
        }
    }

    /// The find bar above the editor. Keys: Enter / Shift+Enter, ↑ / ↓, Tab, Esc; in the replace
    /// field Enter replaces one and Ctrl/Cmd+Enter all.
    pub(super) fn find_bar(&mut self, ui: &mut egui::Ui) {
        if !self.ed.find.open {
            return;
        }
        let has_focus = self.focus == Focus::Find && self.modal.is_none();
        let find_id = egui::Id::unique("duet-find-query");
        let rep_id = egui::Id::unique("duet-find-replace");
        let mut action: Option<&str> = None;
        if has_focus {
            ui.input_mut(|i| {
                let field = self.ed.find.field.unwrap_or(Field::Find);
                if i.consume_key(Modifiers::NONE, Key::Escape) {
                    action = Some("close");
                } else if i.consume_key(Modifiers::COMMAND, Key::Enter) {
                    action = Some(if field == Field::Replace { "replaceAll" } else { "next" });
                } else if i.consume_key(Modifiers::SHIFT, Key::Enter) || i.consume_key(Modifiers::NONE, Key::ArrowUp) {
                    action = Some("prev");
                } else if i.consume_key(Modifiers::NONE, Key::Enter) {
                    action = Some(if field == Field::Replace { "replaceOne" } else { "next" });
                } else if i.consume_key(Modifiers::NONE, Key::ArrowDown) {
                    action = Some("next");
                } else if self.ed.find.show_replace && (i.consume_key(Modifiers::NONE, Key::Tab) || i.consume_key(Modifiers::SHIFT, Key::Tab)) {
                    action = Some("tab");
                }
            });
        }
        let before = self.ed.find.query.clone();
        Frame::new().fill(c(col::PANEL_BG)).inner_margin(Margin::symmetric(8, 4)).show(ui, |ui| {
            ui.horizontal(|ui| {
                let f = &mut self.ed.find;
                let r = ui.add(egui::TextEdit::singleline(&mut f.query).id(find_id).hint_text("Find").desired_width(260.0).font(egui::TextStyle::Monospace));
                if r.clicked() || r.gained_focus() {
                    f.field = Some(Field::Find);
                    self.focus = Focus::Find;
                }
                let n = f.matches.len();
                let count = match (n, f.current) {
                    (0, _) if !f.query.is_empty() => "No results".to_string(),
                    (0, _) => String::new(),
                    (n, Some(i)) => format!("{} of {}{}", i + 1, n, if n >= FIND_LIMIT { "+" } else { "" }),
                    (n, None) => format!("{n}"),
                };
                ui.label(RichText::new(count).color(if n == 0 && !f.query.is_empty() { c(col::ERROR) } else { c(col::DIM) }).size(12.0));
                if ui.small_button("↑").on_hover_text("Previous (Shift+Enter)").clicked() {
                    action = Some("prev");
                }
                if ui.small_button("↓").on_hover_text("Next (Enter)").clicked() {
                    action = Some("next");
                }
                if ui.small_button(if f.show_replace { "Replace ▴" } else { "Replace ▾" }).clicked() {
                    f.show_replace = !f.show_replace;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("×").on_hover_text("Close (Esc)").clicked() {
                        action = Some("close");
                    }
                });
            });
            if self.ed.find.show_replace {
                ui.horizontal(|ui| {
                    let f = &mut self.ed.find;
                    let r = ui.add(egui::TextEdit::singleline(&mut f.replace).id(rep_id).hint_text("Replace").desired_width(260.0).font(egui::TextStyle::Monospace));
                    if r.clicked() || r.gained_focus() {
                        f.field = Some(Field::Replace);
                        self.focus = Focus::Find;
                    }
                    if ui.small_button("Replace").on_hover_text("Enter").clicked() {
                        action = Some("replaceOne");
                    }
                    if ui.small_button("Replace all").on_hover_text("Ctrl/Cmd+Enter").clicked() {
                        action = Some("replaceAll");
                    }
                });
            }
        });
        // Keyboard focus follows `field` while the bar has it; else neither field keeps it.
        let f = &mut self.ed.find;
        if self.focus == Focus::Find && self.modal.is_none() {
            let (id, len) = match f.field.unwrap_or(Field::Find) {
                Field::Find => (find_id, f.query.chars().count()),
                Field::Replace => (rep_id, f.replace.chars().count()),
            };
            if !ui.memory(|m| m.has_focus(id)) {
                ui.memory_mut(|m| m.request_focus(id));
            }
            if std::mem::take(&mut f.select_all)
                && let Some(mut st) = egui::TextEdit::load_state(ui.ctx(), id)
            {
                st.cursor.set_char_range(Some(CCursorRange::two(CCursor::new(0), CCursor::new(len))));
                st.store(ui.ctx(), id);
            }
        } else {
            ui.memory_mut(|m| {
                if m.has_focus(find_id) || m.has_focus(rep_id) {
                    m.surrender_focus(find_id);
                    m.surrender_focus(rep_id);
                }
            });
        }
        if self.ed.find.query != before {
            self.refresh_matches(true);
        }
        match action {
            Some("close") => self.close_find(),
            Some("next") => self.find_go(1),
            Some("prev") => self.find_go(-1),
            Some("replaceOne") => self.replace(false),
            Some("replaceAll") => self.replace(true),
            Some("tab") => {
                let f = &mut self.ed.find;
                f.field = Some(if f.field == Some(Field::Replace) { Field::Find } else { Field::Replace });
                f.select_all = true;
            }
            _ => {}
        }
    }

    // ---- multi-cursor ----

    pub(super) fn add_occurrence(&mut self) {
        if let Some(b) = self.buffers.active_mut()
            && add_next_occurrence(&mut b.text)
        {
            self.rv.reveal = true;
        }
    }

    pub(super) fn all_occurrences(&mut self) {
        if let Some(b) = self.buffers.active_mut() {
            let n = select_all_occurrences(&mut b.text);
            if n > 1 {
                self.notify(format!("{n} cursors"), NoticeKind::Info);
            }
        }
    }

    // ---- merge conflicts ----

    pub(super) fn accept_conflict(&mut self, side: Side) {
        let list = self.conflicts_of_active();
        let Some(b) = self.buffers.active_mut() else { return };
        let line = b.text.pos_to_line_col(b.text.primary().head).0;
        let Some(cf) = conflict_at(&list, line).copied() else {
            self.notify("No merge conflict here", NoticeKind::Info);
            return;
        };
        b.text.set_text(&resolve(&b.text.text(), &cf, side));
        let pos = b.text.line_col_to_pos(cf.start.min(b.text.len_lines().saturating_sub(1)), 0);
        b.text.set_caret(pos);
        self.rv.reveal = true;
    }

    /// Next / previous merge conflict (git changes join these in phase 6).
    pub(super) fn goto_conflict(&mut self, dir: isize) {
        let list = self.conflicts_of_active();
        let Some(b) = self.buffers.active_mut() else { return };
        let line = b.text.pos_to_line_col(b.text.primary().head).0;
        let target = if dir > 0 { list.iter().find(|c| c.start > line).or(list.first()) } else { list.iter().rev().find(|c| c.end < line).or(list.last()) };
        match target {
            Some(cf) => {
                let pos = b.text.line_col_to_pos(cf.start, 0);
                b.text.set_caret(pos);
                self.rv.reveal = true;
            }
            None => self.notify("No changes or merge conflicts in this file", NoticeKind::Info),
        }
    }

    /// Above a file with merge conflicts: the one at the caret and what to do with it.
    pub(super) fn conflict_bar(&mut self, ui: &mut egui::Ui) {
        let list = self.conflicts_of_active();
        if list.is_empty() {
            return;
        }
        let line = self.buffers.active().map_or(0, |b| b.text.pos_to_line_col(b.text.primary().head).0);
        let here = list.iter().position(|c| line >= c.start && line <= c.end);
        let mut cmd = None;
        Frame::new().fill(c(col::WARN_BAR_BG)).inner_margin(Margin::symmetric(10, 3)).show(ui, |ui| {
            ui.horizontal(|ui| {
                let label = match here {
                    Some(i) => format!("Merge conflict {} of {}", i + 1, list.len()),
                    None => format!("{} merge conflict{}", list.len(), if list.len() == 1 { "" } else { "s" }),
                };
                ui.label(RichText::new(label).color(c(col::WARN)));
                if here.is_some() {
                    for (title, id) in [("Accept current", "conflict.acceptCurrent"), ("Accept incoming", "conflict.acceptIncoming"), ("Accept both", "conflict.acceptBoth")] {
                        if ui.small_button(title).clicked() {
                            cmd = Some(id);
                        }
                    }
                }
                if ui.small_button("Next").clicked() {
                    cmd = Some("git.nextChange");
                }
            });
        });
        if let Some(id) = cmd {
            self.run(id, ui.ctx());
        }
    }

    // ---- the file changed on disk while edited ----

    pub(super) fn merge_disk(&mut self) {
        let Some(id) = self.buffers.active_id() else { return };
        if self.buffers.merge_both(id) {
            self.notify("Merged the disk's changes into yours (unsaved)", NoticeKind::Info);
        } else {
            self.notify("You and the disk changed the same lines: Compare to see them", NoticeKind::Warn);
        }
    }

    pub(super) fn compare_disk(&mut self) {
        let Some(b) = self.buffers.active() else { return };
        let disk = duet_core::fileio::load_file(&b.path).map(|l| l.text).unwrap_or_default();
        let mine = b.text.text();
        let mut rows = vec![];
        let dl: Vec<&str> = disk.split('\n').collect();
        let ml: Vec<&str> = mine.split('\n').collect();
        for h in hunks(&disk, &mine) {
            rows.push((' ', format!("@@ line {} @@", h.new_start + 1)));
            if let Some(l) = h.old_start.checked_sub(1).and_then(|i| dl.get(i)) {
                rows.push((' ', l.to_string()));
            }
            rows.extend(h.removed.iter().map(|l| ('-', l.clone())));
            rows.extend(h.added.iter().map(|l| ('+', l.clone())));
            if let Some(l) = ml.get(h.new_start + h.new_lines) {
                rows.push((' ', l.to_string()));
            }
        }
        self.modal = Some(Modal::Compare { title: format!("{}: disk (−) vs yours (+)", b.name), rows });
    }

    pub(super) fn toggle_wrap(&mut self) {
        self.ed.wrap = !self.ed.wrap;
        self.notify(if self.ed.wrap { "Word wrap on" } else { "Word wrap off" }, NoticeKind::Info);
    }
}

/// The compare dialog's body: a unified diff.
pub(super) fn compare_ui(ui: &mut egui::Ui, title: &str, rows: &[(char, String)]) {
    ui.label(RichText::new(title).strong());
    ui.add_space(4.0);
    if rows.is_empty() {
        ui.label(RichText::new("No differences.").color(c(col::DIM)));
        return;
    }
    egui::ScrollArea::both().max_height(480.0).auto_shrink([false, true]).show(ui, |ui| {
        for (tag, line) in rows {
            let (bg, fg) = match tag {
                '-' => (c(col::DIFF_REMOVED_BG), c(col::TEXT)),
                '+' => (c(col::DIFF_ADDED_BG), c(col::TEXT)),
                _ if line.starts_with("@@") => (egui::Color32::TRANSPARENT, c(col::ACCENT)),
                _ => (egui::Color32::TRANSPARENT, c(col::DIM)),
            };
            Frame::new().fill(bg).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(format!("{tag} {line}")).monospace().color(fg));
            });
        }
    });
}
