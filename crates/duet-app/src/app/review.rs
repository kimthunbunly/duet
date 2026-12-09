//! The AI review loop in the app (copane's `ai/review.ts` actions, `editor/AiReviewBar.tsx`,
//! `ai/TurnsModal.tsx` and the watcher flow of `main.tsx`): turns follow prompts, changed files
//! get review bases, the editor marks unreviewed changes, Alt+N steps through them with a peek of
//! what they replaced, and each change, file or turn can be accepted or undone.

use super::{ConfirmAction, CopaneApp, Focus, Modal, NoticeKind};
use crate::editor_view::{Decorations, Peek};
use crate::style::c;
use duet_core::buffers::BufferId;
use duet_core::diff::{Hunk, counts, hunk_at, hunks, revert_hunk};
use duet_core::fileio::FileError;
use duet_core::review::{AiReview, review_state_path};
use duet_core::theme::ui as col;
use duet_core::turns::TurnLog;
use egui::{Event, FontId, Frame, Key, Margin, Modifiers, RichText, Sense, vec2};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The mark of unreviewed AI changes (a Nerd Font star; the bundled font has no ✦).
pub const AI_MARK: &str = "\u{f005}";

const FLASH: Duration = Duration::from_millis(1600);

pub struct ReviewState {
    pub turns: TurnLog,
    pub review: AiReview,
    state_path: PathBuf,
    last_save: Instant,
    /// Unreviewed hunks per buffer, by (text version, review version).
    cache: HashMap<BufferId, (u64, u64, Vec<Hunk>)>,
    /// Lines reloaded from disk per buffer, flashing until the instant + FLASH.
    flash: HashMap<BufferId, (Vec<(usize, usize)>, Instant)>,
    /// The peek under the AI change at the caret (Alt+N).
    pub peek: Option<BufferId>,
    /// Scroll the caret into view on the next frame.
    pub reveal: bool,
}

/// A row of the turns dialog: a turn, or one of its files.
#[derive(Clone)]
pub struct TurnRow {
    pub turn: u64,
    pub file: Option<PathBuf>,
    pub label: String,
    pub added: usize,
    pub removed: usize,
    pub known: bool,
}

impl ReviewState {
    pub fn new(root: &Path) -> Self {
        let state_path = review_state_path(root);
        let mut review = AiReview::default();
        review.load(&state_path);
        Self {
            turns: TurnLog::new(root),
            review,
            state_path,
            last_save: Instant::now(),
            cache: HashMap::new(),
            flash: HashMap::new(),
            peek: None,
            reveal: false,
        }
    }

    pub fn save_now(&mut self, root: &Path) {
        if self.review.dirty {
            self.review.save(&self.state_path, root);
        }
    }
}

fn text_now(app: &CopaneApp, path: &Path) -> Option<String> {
    match app.buffers.by_path(path) {
        Some(b) => Some(b.text.text()),
        None => std::fs::read_to_string(path).ok().map(|t| t.replace("\r\n", "\n")),
    }
}

impl CopaneApp {
    // ---- saving (our own writes are not the AI's) ----

    /// Write a buffer. Without `force` it refuses when the file changed on disk or lost control
    /// characters (see `BufferStore::save`); `save_asking` turns those into questions.
    pub(super) fn save_buffer(&mut self, id: BufferId, force: bool) -> Result<(), FileError> {
        if let Some(b) = self.buffers.by_id(id) {
            let text = b.text.text();
            self.rv.turns.expect_own_write(&b.path.clone(), Some(&text));
        }
        let r = self.buffers.save(id, force);
        if r.is_err()
            && let Some(b) = self.buffers.by_id(id)
        {
            // Nothing was written: don't let the mark hide the next real change.
            self.rv.turns.file_changed(&b.path.clone(), None);
        }
        r
    }

    /// Save, asking first when the file changed on disk (Overwrite / Compare / Cancel) or would
    /// lose control characters. True when it was written.
    pub(super) fn save_asking(&mut self, id: BufferId) -> bool {
        let rel = self.buffers.by_id(id).map(|b| b.rel_path.clone()).unwrap_or_default();
        match self.save_buffer(id, false) {
            Ok(()) => {
                self.notify(format!("Saved {rel}"), NoticeKind::Info);
                true
            }
            Err(FileError::DiskChanged(_)) => {
                self.modal = Some(Modal::Confirm {
                    title: format!("{rel} changed on disk"),
                    body: "The file changed since you opened it (the AI, or another program). Saving now would replace that change with your version.".into(),
                    options: vec![
                        ("Overwrite it with my version".into(), ConfirmAction::ForceSave(id)),
                        ("Compare first".into(), ConfirmAction::CompareDisk(id)),
                        ("Cancel".into(), ConfirmAction::Cancel),
                    ],
                });
                false
            }
            Err(FileError::ControlChars(_)) => {
                self.modal = Some(Modal::Confirm {
                    title: format!("Save {rel}?"),
                    body: "This file has control characters (form feeds, escape codes…) the editor can't hold. Saving writes it without them.".into(),
                    options: vec![("Save without them".into(), ConfirmAction::ForceSave(id)), ("Cancel (keep the file as it is)".into(), ConfirmAction::Cancel)],
                });
                false
            }
            Err(e) => {
                self.notify(format!("Save failed: {e}"), NoticeKind::Error);
                false
            }
        }
    }

    /// Save every dirty buffer. False (and a notice) when any failed or needs a decision first.
    pub(super) fn save_all_buffers(&mut self) -> bool {
        let ids: Vec<BufferId> = self.buffers.list().iter().filter(|b| b.dirty()).map(|b| b.id).collect();
        let mut waiting = vec![];
        for id in ids {
            let rel = self.buffers.by_id(id).map(|b| b.rel_path.clone()).unwrap_or_default();
            match self.save_buffer(id, false) {
                Ok(()) => {}
                Err(FileError::DiskChanged(_) | FileError::ControlChars(_)) => waiting.push(rel),
                Err(e) => {
                    self.notify(format!("Save failed for {rel}: {e}"), NoticeKind::Error);
                    return false;
                }
            }
        }
        if !waiting.is_empty() {
            let key = self.keymap.shortcut_for("file.save").unwrap_or_default();
            self.notify(format!("Not saved, needs a decision first ({key} in each): {}", waiting.join(", ")), NoticeKind::Warn);
            return false;
        }
        true
    }

    /// The AI reads files from disk, so unsaved edits are invisible to it: save the dirty
    /// buffers (except ones in a conflict, which need a decision first).
    pub(super) fn save_before_ai(&mut self) {
        if !self.config.editor.save_before_ai {
            return;
        }
        let dirty: Vec<(BufferId, String)> = self.buffers.list().iter().filter(|b| b.dirty() && !b.conflict).map(|b| (b.id, b.rel_path.clone())).collect();
        let saved: Vec<&String> = dirty.iter().filter(|(id, _)| self.save_buffer(*id, false).is_ok()).map(|(_, r)| r).collect();
        match saved.len() {
            0 => {}
            1 => {
                let msg = format!("Saved {} so the AI sees your changes", saved[0]);
                self.notify(msg, NoticeKind::Info);
            }
            n => self.notify(format!("Saved {n} files so the AI sees your changes"), NoticeKind::Info),
        }
    }

    // ---- the watcher flow ----

    /// Before buffers reload: the running turn records each changed file with what it held.
    pub(super) fn record_turn_changes(&mut self, paths: &[PathBuf]) {
        if !self.rv.turns.is_open() {
            // Still drop our own-write marks for these paths.
            for p in paths {
                self.rv.turns.file_changed(p, None);
            }
            return;
        }
        for p in paths {
            if p.is_dir() || self.tree.matcher.is_ignored(p, false) {
                continue;
            }
            let hint = self.buffers.by_path(p).map(|b| b.disk_text.clone());
            self.rv.turns.file_changed(p, hint.as_deref());
        }
    }

    /// After buffers reload: new review bases, files back at their base drop out.
    pub(super) fn update_review(&mut self, paths: &[PathBuf]) {
        self.rv.review.take(&self.rv.turns);
        for p in paths {
            if self.rv.review.has(p) {
                let now = text_now(self, p);
                self.rv.review.check(p, now.as_deref());
            }
        }
    }

    /// A buffer took new text from disk: flash the lines that changed.
    pub(super) fn flash_reload(&mut self, id: BufferId, old: &str) {
        let Some(b) = self.buffers.by_id(id) else { return };
        let new = b.text.text();
        let ranges: Vec<(usize, usize)> = hunks(old, &new).iter().filter(|h| h.new_lines > 0).map(|h| (h.new_start, h.new_lines)).collect();
        if !ranges.is_empty() {
            self.rv.flash.insert(id, (ranges, Instant::now()));
        }
    }

    // ---- per frame ----

    pub(super) fn review_tick(&mut self, ctx: &egui::Context) {
        if self.rv.review.dirty && self.rv.last_save.elapsed() > Duration::from_millis(500) {
            self.rv.last_save = Instant::now();
            let root = self.root.clone();
            self.rv.save_now(&root);
        }
        if self.rv.flash.values().any(|(_, at)| at.elapsed() < FLASH) {
            ctx.request_repaint_after(Duration::from_millis(33));
        }
        self.rv.flash.retain(|_, (_, at)| at.elapsed() < FLASH);
    }

    /// The active buffer's unreviewed AI changes (cached until its text or the review changes).
    pub(super) fn active_hunks(&mut self) -> Vec<Hunk> {
        let Some(b) = self.buffers.active() else { return vec![] };
        if !self.rv.review.has(&b.path) {
            return vec![];
        }
        let (id, tv, rv) = (b.id, b.text.version, self.rv.review.version);
        if let Some((t, r, h)) = self.rv.cache.get(&id)
            && *t == tv
            && *r == rv
        {
            return h.clone();
        }
        let path = b.path.clone();
        let text = b.text.text();
        let hs = self.rv.review.changes(&path, &text);
        if hs.is_empty() {
            // Your edits (or an undo) brought it back to its base.
            self.rv.review.check(&path, Some(&text));
        }
        let rv = self.rv.review.version;
        self.rv.cache.insert(id, (tv, rv, hs.clone()));
        hs
    }

    pub(super) fn decorations(&mut self) -> Decorations {
        let hs = self.active_hunks();
        let Some(b) = self.buffers.active() else { return Decorations::default() };
        let (id, caret_row) = (b.id, b.text.pos_to_line_col(b.text.primary().head).0);
        let mut d = Decorations { ai: hs.iter().map(|h| (h.new_start, h.new_lines)).collect(), ..Default::default() };
        if let Some((ranges, at)) = self.rv.flash.get(&id) {
            d.flash = ranges.clone();
            d.flash_alpha = 1.0 - at.elapsed().as_secs_f32() / FLASH.as_secs_f32();
        }
        if self.rv.peek == Some(id) {
            match hunk_at(&hs, caret_row) {
                Some(i) => {
                    let h = &hs[i];
                    let what = if h.removed.is_empty() { "added by the AI".to_string() } else { format!("replaced {} line{}", h.removed.len(), if h.removed.len() == 1 { "" } else { "s" }) };
                    d.peek = Some(Peek {
                        after: h.last_row(),
                        removed: h.removed.clone(),
                        title: format!("AI change {}/{} · {what} · a accept · r undo · ↑↓ step · Esc", i + 1, hs.len()),
                    });
                }
                None => self.rv.peek = None,
            }
        }
        d
    }

    /// While the peek shows: a / r / ↑ / ↓ / Esc act on it; any other key closes it and goes on.
    pub(super) fn peek_keys(&mut self, events: Vec<Event>, ctx: &egui::Context) -> Vec<Event> {
        if self.rv.peek.is_none() || self.buffers.active_id() != self.rv.peek {
            return events;
        }
        let mut rest = vec![];
        let mut drop_text = false;
        for ev in events {
            match &ev {
                Event::Key { key, pressed: true, modifiers, .. } if *modifiers == Modifiers::NONE || *modifiers == Modifiers::SHIFT => {
                    drop_text = true;
                    match key {
                        Key::A => self.run("ai.acceptChange", ctx),
                        Key::R => self.run("ai.undoChange", ctx),
                        Key::ArrowDown => self.run("ai.nextChange", ctx),
                        Key::ArrowUp => self.run("ai.prevChange", ctx),
                        Key::Escape => self.rv.peek = None,
                        _ => {
                            self.rv.peek = None;
                            drop_text = false;
                            rest.push(ev);
                        }
                    }
                }
                Event::Text(_) if drop_text => drop_text = false,
                _ => rest.push(ev),
            }
        }
        rest
    }

    // ---- commands ----

    /// Alt+N / Alt+P: the next or previous unreviewed AI change; past the last one in this file,
    /// the next file with changes.
    pub(super) fn goto_ai_change(&mut self, dir: isize) {
        if self.rv.review.is_empty() {
            self.notify("No AI changes to review", NoticeKind::Info);
            return;
        }
        let hs = self.active_hunks();
        if let Some(b) = self.buffers.active() {
            let row = b.text.pos_to_line_col(b.text.primary().head).0;
            let h = if dir > 0 { hs.iter().find(|h| h.new_start > row) } else { hs.iter().rev().find(|h| h.last_row() < row) };
            if let Some(h) = h.cloned() {
                self.move_to_hunk(&h);
                return;
            }
        }
        let files = self.rv.review.files();
        let at = self.buffers.active().and_then(|b| files.iter().position(|p| *p == b.path)).map_or(-1, |i| i as isize);
        let n = files.len() as isize;
        for k in 1..=n {
            let path = files[((at + dir * k) % n + n) as usize % n as usize].clone();
            let Some(text) = text_now(self, &path) else { continue };
            let hs = self.rv.review.changes(&path, &text);
            let Some(h) = (if dir > 0 { hs.first() } else { hs.last() }).cloned() else { continue };
            if self.buffers.active().is_none_or(|b| b.path != path) {
                self.open_file(&path);
            }
            self.move_to_hunk(&h);
            return;
        }
        self.notify("No AI changes to review", NoticeKind::Info);
    }

    /// Open a file at its first unreviewed AI change (`peek`: with the change's diff shown).
    pub(super) fn open_at_first_ai_change(&mut self, path: &Path, peek: bool) -> bool {
        let Some(text) = text_now(self, path) else { return false };
        let Some(h) = self.rv.review.changes(path, &text).first().cloned() else { return false };
        self.open_file(path);
        self.move_to_hunk(&h);
        if !peek {
            self.rv.peek = None;
        }
        true
    }

    /// A click on an AI change's marker: that change, with its diff shown.
    pub(super) fn peek_ai_at(&mut self, line: usize) {
        let hs = self.active_hunks();
        if let Some(h) = hs.iter().find(|h| line >= h.new_start && line <= h.last_row().max(h.new_start)).cloned() {
            self.move_to_hunk(&h);
        }
    }

    fn move_to_hunk(&mut self, h: &Hunk) {
        let Some(b) = self.buffers.active_mut() else { return };
        let row = h.new_start.min(b.text.len_lines().saturating_sub(1));
        let pos = b.text.line_col_to_pos(row, 0);
        b.text.set_caret(pos);
        let id = b.id;
        self.rv.peek = Some(id);
        self.rv.reveal = true;
        self.focus = Focus::Editor;
    }

    fn hunk_at_caret(&mut self) -> Option<(Hunk, String, PathBuf)> {
        let hs = self.active_hunks();
        let b = self.buffers.active()?;
        let row = b.text.pos_to_line_col(b.text.primary().head).0;
        let i = hunk_at(&hs, row)?;
        Some((hs[i].clone(), b.text.text(), b.path.clone()))
    }

    pub(super) fn accept_change(&mut self) {
        match self.hunk_at_caret() {
            Some((h, text, path)) => {
                self.rv.review.accept(&path, &h, &text);
                self.after_review_action();
            }
            None => self.notify("No AI change on this line", NoticeKind::Info),
        }
    }

    pub(super) fn undo_change(&mut self) {
        match self.hunk_at_caret() {
            Some((h, text, _)) => {
                let Some(b) = self.buffers.active_mut() else { return };
                b.text.set_text(&revert_hunk(&text, &h)); // one undo step
                let row = h.new_start.min(b.text.len_lines().saturating_sub(1));
                let pos = b.text.line_col_to_pos(row, 0);
                b.text.set_caret(pos);
                self.after_review_action();
            }
            None => self.notify("No AI change on this line", NoticeKind::Info),
        }
    }

    /// After accepting or undoing at the peek: go on to the next change, if any.
    fn after_review_action(&mut self) {
        if self.rv.peek.is_some() {
            self.rv.peek = None;
            if !self.rv.review.is_empty() {
                let hs = self.active_hunks();
                let row = self.buffers.active().map_or(0, |b| b.text.pos_to_line_col(b.text.primary().head).0);
                if let Some(h) = hs.iter().find(|h| h.new_start >= row).or(hs.first()).cloned() {
                    self.move_to_hunk(&h);
                } else {
                    self.goto_ai_change(1);
                }
            }
        }
    }

    pub(super) fn accept_file(&mut self) {
        if let Some(p) = self.buffers.active().map(|b| b.path.clone()) {
            self.rv.review.accept_file(&p);
            self.rv.peek = None;
        }
    }

    pub(super) fn undo_file(&mut self) {
        let Some(b) = self.buffers.active() else { return };
        let Some(base) = self.rv.review.base(&b.path).map(str::to_owned) else {
            self.notify("No AI changes in this file", NoticeKind::Info);
            return;
        };
        if let Some(b) = self.buffers.active_mut() {
            b.text.set_text(&base);
        }
        self.rv.peek = None;
    }

    pub(super) fn review_changes(&mut self) {
        let Some(repo) = duet_core::git::GitRepo::discover(&self.root) else {
            self.notify("Not a git repository", NoticeKind::Warn);
            return;
        };
        let (diff, stat, staged, untracked) = repo.changes_for_review();
        let body = duet_core::git::format_changes_for_agent(&diff, &stat, staged, &untracked, 40_000);
        if body.is_empty() {
            self.notify("No changes to review", NoticeKind::Info);
            return;
        }
        self.ask_ai(duet_core::ai::REVIEW_PROMPT, &body);
    }

    // ---- drawing ----

    /// Above a file with unreviewed AI changes: how many, and the ways through them.
    pub(super) fn review_bar(&mut self, ui: &mut egui::Ui) {
        let hs = self.active_hunks();
        if hs.is_empty() {
            return;
        }
        let path = self.buffers.active().map(|b| b.path.clone()).unwrap_or_default();
        let others = self.rv.review.files().iter().filter(|p| **p != path).count();
        let mut cmd = None;
        Frame::new().fill(c(col::AI_REVIEW_BG)).inner_margin(Margin::symmetric(10, 3)).show(ui, |ui| {
            ui.horizontal(|ui| {
                let more = if others > 0 { format!(" (+{others} file{})", if others == 1 { "" } else { "s" }) } else { String::new() };
                ui.label(RichText::new(format!("{AI_MARK}  {} AI change{}{more}", hs.len(), if hs.len() == 1 { "" } else { "s" })).color(c(col::AI_EDIT)));
                ui.add_space(8.0);
                let keys = self.keymap.shortcut_for("ai.nextChange").unwrap_or_default();
                if ui.button(RichText::new(format!("Review {keys}")).color(c(col::AI_EDIT))).clicked() {
                    cmd = Some("ai.nextChange");
                }
                if ui.button("Accept file").clicked() {
                    cmd = Some("ai.acceptFile");
                }
                if ui.button("Undo file").clicked() {
                    cmd = Some("ai.undoFile");
                }
                if others > 0 && ui.button("Accept all").clicked() {
                    cmd = Some("ai.acceptAll");
                }
            });
        });
        if let Some(id) = cmd {
            self.run(id, ui.ctx());
        }
    }

    /// What the tree marks: ✎ the running turn is editing it, ✦ it has unreviewed changes.
    pub(super) fn tree_mark(&self, path: &Path, is_dir: bool, editing: &[PathBuf]) -> Option<(&'static str, egui::Color32)> {
        if is_dir {
            let inside = editing.iter().any(|p| p.starts_with(path)) || self.rv.review.files().iter().any(|p| p.starts_with(path));
            return inside.then_some(("•", c(col::AI_EDIT)));
        }
        if editing.iter().any(|p| p == path) {
            Some(("\u{f040}", c(col::ACCENT)))
        } else if self.rv.review.has(path) {
            Some((AI_MARK, c(col::AI_EDIT)))
        } else {
            None
        }
    }

    pub(super) fn turn_rows(&self) -> Vec<TurnRow> {
        let mut rows = vec![];
        for t in self.rv.turns.turns.iter().rev() {
            let mut files = vec![];
            let (mut ta, mut tr) = (0, 0);
            for f in &t.files {
                let now = std::fs::read_to_string(&f.path).ok().map(|s| s.replace("\r\n", "\n"));
                let (a, r) = match (&f.before, &now) {
                    (Some(b), Some(n)) => counts(&hunks(b, n)),
                    (None, Some(n)) => (n.lines().count(), 0),
                    (Some(b), None) => (0, b.lines().count()),
                    (None, None) => (0, 0),
                };
                ta += a;
                tr += r;
                let rel = f.path.strip_prefix(&self.root).unwrap_or(&f.path).to_string_lossy().into_owned();
                let tag = match (&f.before, &now) {
                    (None, Some(_)) => " (new)",
                    (Some(_), None) => " (deleted)",
                    _ => "",
                };
                files.push(TurnRow { turn: t.id, file: Some(f.path.clone()), label: format!("{rel}{tag}"), added: a, removed: r, known: f.known });
            }
            let prompt = if t.prompt.is_empty() { "(prompt not captured)".to_string() } else { t.prompt.lines().next().unwrap_or("").chars().take(80).collect() };
            let ago = t.started_at.elapsed().map(fmt_ago).unwrap_or_default();
            let state = if t.ended { "" } else { " · running" };
            rows.push(TurnRow {
                turn: t.id,
                file: None,
                label: format!("{prompt}  ({ago}, {} file{}{state})", t.files.len(), if t.files.len() == 1 { "" } else { "s" }),
                added: ta,
                removed: tr,
                known: t.files.iter().all(|f| f.known),
            });
            rows.extend(files);
        }
        rows
    }

    /// The turns dialog (Ctrl+Alt+Z). Returns whether it should close.
    pub(super) fn turns_ui(&mut self, ui: &mut egui::Ui, selected: &mut usize, rows: &mut Vec<TurnRow>, up: bool, down: bool, enter: bool) -> bool {
        ui.label(RichText::new("AI turns: what each prompt changed").strong());
        ui.label(RichText::new("u undo the turn · x undo the file · Enter open · Esc close").color(c(col::DIM)).size(12.0));
        ui.add_space(4.0);
        if rows.is_empty() {
            ui.label(RichText::new("No turns yet. Each prompt you send to the agent becomes one, listing the files it changed.").color(c(col::DIM)));
            return false;
        }
        if up {
            *selected = selected.saturating_sub(1);
        }
        if down {
            *selected = (*selected + 1).min(rows.len() - 1);
        }
        let (u, x) = ui.input_mut(|i| (i.consume_key(Modifiers::NONE, Key::U), i.consume_key(Modifiers::NONE, Key::X)));
        let mut action: Option<(&'static str, usize)> = None;
        egui::ScrollArea::vertical().max_height(420.0).auto_shrink([false, true]).show(ui, |ui| {
            for (i, r) in rows.iter().enumerate() {
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::click());
                if i == *selected {
                    ui.painter().rect_filled(rect, 3.0, c(col::SELECTION_BG));
                } else if resp.hovered() {
                    ui.painter().rect_filled(rect, 3.0, c(col::CURRENT_LINE_BG));
                }
                let indent = if r.file.is_some() { 26.0 } else { 8.0 };
                let color = if r.file.is_some() { c(col::TEXT) } else { c(col::ACCENT) };
                ui.painter().text(rect.left_center() + vec2(indent, 0.0), egui::Align2::LEFT_CENTER, &r.label, FontId::proportional(13.0), color);
                let counts = if r.known { format!("+{} −{}", r.added, r.removed) } else { "can't undo".into() };
                ui.painter().text(rect.right_center() - vec2(8.0, 0.0), egui::Align2::RIGHT_CENTER, counts, FontId::monospace(12.0), c(col::DIM));
                if resp.clicked() {
                    *selected = i;
                }
                if resp.double_clicked() {
                    action = Some(("open", i));
                }
            }
        });
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if ui.button("Undo turn (u)").clicked() {
                action = Some(("turn", *selected));
            }
            if rows.get(*selected).is_some_and(|r| r.file.is_some()) && ui.button("Undo file (x)").clicked() {
                action = Some(("file", *selected));
            }
        });
        if u {
            action = Some(("turn", *selected));
        }
        if x && rows.get(*selected).is_some_and(|r| r.file.is_some()) {
            action = Some(("file", *selected));
        }
        if enter && rows.get(*selected).is_some_and(|r| r.file.is_some()) {
            action = Some(("open", *selected));
        }
        let Some((what, i)) = action else { return false };
        let row = rows[i].clone();
        match what {
            "open" => {
                if let Some(p) = row.file {
                    self.record_jump();
                    self.open_file(&p);
                    return true;
                }
            }
            "turn" | "file" => {
                let Some(turn) = self.rv.turns.turns.iter().find(|t| t.id == row.turn).cloned() else { return false };
                let only: Option<Vec<PathBuf>> = if what == "file" { row.file.clone().map(|p| vec![p]) } else { None };
                let edited: Vec<PathBuf> = self.rv.turns.edited_since(&turn).into_iter().filter(|p| only.as_ref().is_none_or(|o| o.contains(p))).collect();
                if !edited.is_empty() && !self.confirm_turn_undo {
                    self.confirm_turn_undo = true;
                    self.notify(format!("{} changed since that turn; press again to undo anyway (those edits are lost)", edited.len()), NoticeKind::Warn);
                    return false;
                }
                self.confirm_turn_undo = false;
                // Unsaved edits in those files would hide the undo: save them first.
                self.save_all_buffers();
                let n = self.rv.turns.undo(row.turn, only.as_deref());
                self.notify(format!("Undid {n} file{}", if n == 1 { "" } else { "s" }), NoticeKind::Info);
                *rows = self.turn_rows();
                *selected = (*selected).min(rows.len().saturating_sub(1));
            }
            _ => {}
        }
        false
    }

    pub(super) fn open_turns(&mut self) {
        self.confirm_turn_undo = false;
        self.modal = Some(Modal::Turns { selected: 0, rows: self.turn_rows() });
    }
}

fn fmt_ago(d: Duration) -> String {
    let s = d.as_secs();
    match s {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", s / 60),
        _ => format!("{} h ago", s / 3600),
    }
}
