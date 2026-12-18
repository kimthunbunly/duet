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

/// The turns dialog (copane's `TurnsModal`): turns, the selected turn's files, and the selected
/// file's changes since before the turn, side by side.
pub struct TurnsView {
    turns: Vec<TurnView>,
    ti: usize,
    fi: usize,
    hi: usize,
    /// The column with the keyboard: 0 turns, 1 files, 2 changes.
    focus: u8,
    /// An undo waiting for y: (question, turn, files or all).
    confirm: Option<(String, u64, Option<Vec<PathBuf>>)>,
}

struct TurnView {
    id: u64,
    prompt: String,
    when: String,
    running: bool,
    added: usize,
    removed: usize,
    files: Vec<FileView>,
}

struct FileView {
    path: PathBuf,
    label: String,
    known: bool,
    added: usize,
    removed: usize,
    /// Its changes now: before the turn → the file's current content.
    hunks: Vec<Hunk>,
}

impl ReviewState {
    /// `key`: what the saved review is filed under (see `state_key`).
    pub fn new(fs: duet_core::pfs::Fs, key: &Path, repo: Option<duet_core::git::GitRepo>) -> Self {
        let state_path = review_state_path(key);
        let mut review = AiReview::default();
        review.load(&state_path);
        Self {
            turns: TurnLog::with_repo(fs, repo),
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
        None => app.fs.read_to_string(path).ok().map(|t| t.replace("\r\n", "\n")),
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
            if self.fs.is_dir(p) || self.tree.matcher.is_ignored(p, false) {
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
        let Some(repo) = duet_core::git::GitRepo::discover(&self.fs, &self.root) else {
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

    fn turn_views(&self) -> Vec<TurnView> {
        let mut now_text: HashMap<PathBuf, Option<String>> = HashMap::new(); // each file read once
        let mut out = vec![];
        for t in self.rv.turns.turns.iter().rev() {
            let mut files = vec![];
            for f in &t.files {
                let now = now_text.entry(f.path.clone()).or_insert_with(|| self.fs.read_to_string(&f.path).ok().map(|s| s.replace("\r\n", "\n"))).clone();
                let hs = if f.known { hunks(f.before.as_deref().unwrap_or(""), now.as_deref().unwrap_or("")) } else { vec![] };
                let (added, removed) = counts(&hs);
                let rel = f.path.strip_prefix(&self.root).unwrap_or(&f.path).to_string_lossy().into_owned();
                let tag = match (&f.before, &now) {
                    (None, Some(_)) if f.known => " (new)",
                    (Some(_), None) => " (deleted)",
                    _ => "",
                };
                files.push(FileView { path: f.path.clone(), label: format!("{rel}{tag}"), known: f.known, added, removed, hunks: hs });
            }
            let prompt = if t.prompt.is_empty() { "(prompt not captured)".to_string() } else { t.prompt.lines().next().unwrap_or("").chars().take(80).collect() };
            let when = t.started_at.elapsed().map(fmt_ago).unwrap_or_default();
            let (added, removed) = files.iter().fold((0, 0), |(a, r), f| (a + f.added, r + f.removed));
            out.push(TurnView { id: t.id, prompt, when, running: !t.ended, added, removed, files });
        }
        out
    }

    /// The turns dialog (Ctrl+Alt+Z). Returns whether it should close.
    pub(super) fn turns_ui(&mut self, ui: &mut egui::Ui, v: &mut TurnsView, up: bool, down: bool, enter: bool) -> bool {
        let width = (ui.ctx().content_rect().width() - 40.0).min(1300.0);
        ui.set_width(width);
        ui.horizontal(|ui| {
            ui.label(RichText::new("AI turns").strong());
            ui.label(RichText::new("Tab next column · u undo the turn · x undo the file · r undo the change · Enter open · Esc close").size(11.5).color(c(col::DIM)));
        });
        ui.add_space(4.0);
        if v.turns.is_empty() {
            ui.label(RichText::new("No AI changes yet. Each prompt you send that changes files becomes a turn here, with undo.").color(c(col::DIM)));
            return false;
        }
        let (tab, shift_tab, j, k, u, x, r, y) = ui.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::Tab),
                i.consume_key(Modifiers::SHIFT, Key::Tab),
                i.consume_key(Modifiers::NONE, Key::J),
                i.consume_key(Modifiers::NONE, Key::K),
                i.consume_key(Modifiers::NONE, Key::U),
                i.consume_key(Modifiers::NONE, Key::X),
                i.consume_key(Modifiers::NONE, Key::R),
                i.consume_key(Modifiers::NONE, Key::Y),
            )
        });
        // A question waits: y does it, any other key (or the buttons) drops it.
        if let Some((q, turn, only)) = v.confirm.clone() {
            let mut answer = None;
            ui.horizontal(|ui| {
                ui.label(RichText::new(q).color(c(col::WARN)));
                if ui.button("Undo anyway (y)").clicked() || y {
                    answer = Some(true);
                }
                if ui.button("Cancel (n)").clicked() || ui.input(|i| i.events.iter().any(|e| matches!(e, Event::Key { pressed: true, key, .. } if *key != Key::Y))) {
                    answer = answer.or(Some(false));
                }
            });
            match answer {
                Some(true) => {
                    v.confirm = None;
                    self.turns_undo(v, turn, only.as_deref());
                }
                Some(false) => v.confirm = None,
                None => return false,
            }
            return false;
        }
        if tab {
            v.focus = (v.focus + 1) % 3;
        }
        if shift_tab {
            v.focus = (v.focus + 2) % 3;
        }
        let d: isize = if up || k { -1 } else if down || j { 1 } else { 0 };
        v.ti = v.ti.min(v.turns.len() - 1);
        let step = |i: &mut usize, n: usize| *i = (*i as isize + d).clamp(0, n.saturating_sub(1) as isize) as usize;
        if d != 0 {
            match v.focus {
                0 => {
                    step(&mut v.ti, v.turns.len());
                    (v.fi, v.hi) = (0, 0);
                }
                1 => {
                    step(&mut v.fi, v.turns[v.ti].files.len());
                    v.hi = 0;
                }
                _ => {
                    let n = v.turns[v.ti].files.get(v.fi).map_or(0, |f| f.hunks.len());
                    step(&mut v.hi, n);
                }
            }
        }
        v.fi = v.fi.min(v.turns[v.ti].files.len().saturating_sub(1));
        let mut open: Option<(PathBuf, usize)> = None;
        let h = (ui.ctx().content_rect().height() - 160.0).clamp(240.0, 640.0);
        let left_w = (width * 0.36).max(300.0);
        let sel_bg = |active: bool| if active { c(col::SELECTION_BG) } else { c(col::SEGMENT_BG) };
        let mut click: Option<(u8, usize, usize, bool)> = None; // (column, turn, file, double)
        ui.horizontal_top(|ui| {
            // Turns and, under them, the selected turn's files.
            ui.allocate_ui(vec2(left_w, h), |ui| {
                ui.set_width(left_w);
                let turns_h = h * 0.5;
                egui::ScrollArea::vertical().id_salt("turns-list").max_height(turns_h).auto_shrink([false, false]).show(ui, |ui| {
                    for (i, t) in v.turns.iter().enumerate() {
                        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::click());
                        if i == v.ti {
                            ui.painter().rect_filled(rect, 3.0, sel_bg(v.focus == 0));
                            if d != 0 && v.focus == 0 {
                                resp.scroll_to_me(None);
                            }
                        } else if resp.hovered() {
                            ui.painter().rect_filled(rect, 3.0, c(col::CURRENT_LINE_BG));
                        }
                        let p = ui.painter_at(rect);
                        p.text(rect.left_top() + vec2(6.0, 4.0), egui::Align2::LEFT_TOP, &t.prompt, FontId::proportional(13.0), c(col::TEXT));
                        let state = if t.running { " · running" } else { "" };
                        let n = t.files.len();
                        p.text(rect.left_bottom() + vec2(6.0, -4.0), egui::Align2::LEFT_BOTTOM, format!("{} · {n} file{}{state}", t.when, if n == 1 { "" } else { "s" }), FontId::proportional(11.0), c(col::DIM));
                        p.text(rect.right_bottom() - vec2(6.0, 4.0), egui::Align2::RIGHT_BOTTOM, format!("+{} −{}", t.added, t.removed), FontId::monospace(11.0), c(col::DIM));
                        if resp.clicked() {
                            click = Some((0, i, 0, false));
                        }
                    }
                });
                ui.separator();
                egui::ScrollArea::vertical().id_salt("turns-files").max_height(h - turns_h - 8.0).auto_shrink([false, false]).show(ui, |ui| {
                    for (i, f) in v.turns[v.ti].files.iter().enumerate() {
                        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::click());
                        if i == v.fi {
                            ui.painter().rect_filled(rect, 3.0, sel_bg(v.focus == 1));
                            if d != 0 && v.focus == 1 {
                                resp.scroll_to_me(None);
                            }
                        } else if resp.hovered() {
                            ui.painter().rect_filled(rect, 3.0, c(col::CURRENT_LINE_BG));
                        }
                        let p = ui.painter_at(rect);
                        p.text(rect.left_center() + vec2(8.0, 0.0), egui::Align2::LEFT_CENTER, &f.label, FontId::proportional(13.0), c(col::TEXT));
                        let counts = if f.known { format!("+{} −{}", f.added, f.removed) } else { "can't undo".into() };
                        p.text(rect.right_center() - vec2(6.0, 0.0), egui::Align2::RIGHT_CENTER, counts, FontId::monospace(11.0), c(col::DIM));
                        if resp.clicked() || resp.double_clicked() {
                            click = Some((1, v.ti, i, resp.double_clicked()));
                        }
                    }
                });
            });
            ui.separator();
            // The selected file's changes.
            ui.allocate_ui(vec2(ui.available_width(), h), |ui| {
                egui::ScrollArea::both().id_salt("turns-changes").max_height(h).auto_shrink([false, false]).show(ui, |ui| {
                    let Some(f) = v.turns[v.ti].files.get(v.fi) else { return };
                    if !f.known {
                        ui.label(RichText::new("Its content before the turn isn't known (too large, or not text).").color(c(col::DIM)));
                        return;
                    }
                    if f.hunks.is_empty() {
                        ui.label(RichText::new("No changes left from this turn (undone, or changed back).").color(c(col::DIM)));
                    }
                    for (i, hk) in f.hunks.iter().enumerate() {
                        let active = i == v.hi;
                        let fr = Frame::new()
                            .stroke(egui::Stroke::new(1.0, if active { if v.focus == 2 { c(col::ACCENT) } else { c(col::BORDER) } } else { egui::Color32::TRANSPARENT }))
                            .corner_radius(3.0)
                            .inner_margin(Margin::same(4))
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.label(RichText::new(format!("@@ line {}", hk.new_start + 1)).monospace().size(11.5).color(c(col::ACCENT)));
                                for (tag, lines) in [('-', &hk.removed), ('+', &hk.added)] {
                                    let bg = if tag == '+' { c(col::DIFF_ADDED_BG) } else { c(col::DIFF_REMOVED_BG) };
                                    for l in lines {
                                        Frame::new().fill(bg).show(ui, |ui| {
                                            ui.set_min_width(ui.available_width());
                                            ui.label(RichText::new(format!("{tag} {l}")).monospace().size(12.0).color(c(col::TEXT)));
                                        });
                                    }
                                }
                            });
                        let resp = ui.interact(fr.response.rect, ui.scope_id().with(("turn-hunk", i)), Sense::click());
                        if active && d != 0 && v.focus == 2 {
                            resp.scroll_to_me(None);
                        }
                        if resp.clicked() || resp.double_clicked() {
                            click = Some((2, v.ti, i, resp.double_clicked()));
                        }
                        ui.add_space(4.0);
                    }
                });
            });
        });
        if let Some((col_, t, i, double)) = click {
            v.focus = col_;
            match col_ {
                0 => (v.ti, v.fi, v.hi) = (t, 0, 0),
                1 => (v.fi, v.hi) = (i, 0),
                _ => v.hi = i,
            }
            if double && let Some(f) = v.turns[v.ti].files.get(v.fi) {
                let line = if col_ == 2 { f.hunks.get(i) } else { f.hunks.first() }.map_or(0, |h| h.new_start);
                open = Some((f.path.clone(), line));
            }
        }
        let turn = &v.turns[v.ti];
        let file = turn.files.get(v.fi);
        if enter && let Some(f) = file {
            let h = if v.focus == 2 { f.hunks.get(v.hi) } else { f.hunks.first() };
            open = Some((f.path.clone(), h.map_or(0, |h| h.new_start)));
        }
        if (u || x || r) && turn.running {
            // Undoing while the AI still writes would race its next edit (and lose it, or ours).
            self.notify("The AI is still working on this turn: undo once it has finished", NoticeKind::Warn);
        } else if u || x {
            let only = if x { file.map(|f| vec![f.path.clone()]) } else { None };
            if x && file.is_some_and(|f| !f.known) {
                self.notify("Can't undo this file: its content before the turn isn't known", NoticeKind::Warn);
            } else if !x || only.is_some() {
                let id = turn.id;
                let full = self.rv.turns.turns.iter().find(|t| t.id == id).cloned();
                let edited: Vec<PathBuf> = full.map(|t| self.rv.turns.edited_since(&t)).unwrap_or_default().into_iter().filter(|p| only.as_ref().is_none_or(|o| o.contains(p))).collect();
                if edited.is_empty() {
                    self.turns_undo(v, id, only.as_deref());
                } else {
                    v.confirm = Some((format!("{} file(s) changed since this turn; undo anyway and lose those edits?", edited.len()), id, only));
                }
            }
        } else if r && let Some(f) = file {
            let (id, path, i) = (turn.id, f.path.clone(), v.hi);
            self.save_all_buffers();
            let rel = f.label.clone();
            if !f.hunks.is_empty() && self.rv.turns.undo_hunk(id, &path, i) {
                self.notify(format!("Undid change {} in {rel}", i + 1), NoticeKind::Info);
                self.turns_reload(v);
            } else {
                self.notify("Can't undo this change", NoticeKind::Warn);
            }
        }
        if let Some((path, line)) = open {
            self.record_jump();
            self.open_file(&path);
            self.caret_to_line(line);
            return true;
        }
        false
    }

    fn turns_undo(&mut self, v: &mut TurnsView, turn: u64, only: Option<&[PathBuf]>) {
        // Unsaved edits in those files would hide the undo: save them first.
        self.save_all_buffers();
        let n = self.rv.turns.undo(turn, only);
        let what = match only {
            Some([p]) => p.strip_prefix(&self.root).unwrap_or(p).to_string_lossy().into_owned(),
            _ => format!("{n} file{}", if n == 1 { "" } else { "s" }),
        };
        let when = v.turns.iter().find(|t| t.id == turn).map(|t| format!(" from {}", t.when)).unwrap_or_default();
        self.notify(format!("Undid {what}{when}"), NoticeKind::Info);
        self.turns_reload(v);
    }

    fn turns_reload(&mut self, v: &mut TurnsView) {
        v.turns = self.turn_views();
        v.ti = v.ti.min(v.turns.len().saturating_sub(1));
    }

    pub(super) fn open_turns(&mut self) {
        let turns = self.turn_views();
        self.modal = Some(Modal::Turns(Box::new(TurnsView { turns, ti: 0, fi: 0, hi: 0, focus: 0, confirm: None })));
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
