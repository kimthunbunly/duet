//! Worktree agents (copane's `MergeAgentModal.tsx` and `closeSession`): closing a worktree tab
//! asks what happens to its worktree, and the merge dialog lists every file the agent changed
//! with its diff, then merges it into your branch (m), throws it away (d), or commits your own
//! blocking changes first (c).

use super::{ConfirmAction, CopaneApp, Modal, NoticeKind};
use crate::style::c;
use duet_core::theme::ui as col;
use duet_core::worktree::{self, ChangeStatus, MergeError, Merged, Review, msg};
use egui::{Align2, Color32, Frame, Key, Margin, Modifiers, RichText, Sense, Stroke, vec2};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};

enum Job {
    Review(Result<Review, String>),
    Diff(String, String),
    Merged(Result<Merged, MergeError>),
    Discarded(Result<(), String>),
}

#[derive(Clone, Copy, PartialEq)]
enum Tone {
    Busy,
    Error,
}

#[derive(Clone, Copy)]
enum Ask {
    Discard,
    CommitMine,
}

pub(super) struct MergeView {
    session: u64,
    name: String,
    branch: String,
    worktree: PathBuf,
    repo: duet_core::git::GitRepo,
    review: Option<Result<Review, String>>,
    sel: usize,
    /// The selected file's diff: (its path, the diff).
    diff: Option<(String, String)>,
    status: Option<(String, Tone)>,
    ask: Option<(String, Ask)>,
    /// Your uncommitted files the merge would overwrite: c commits them and merges.
    blocked: bool,
    busy: bool,
    tx: Sender<Job>,
    rx: Receiver<Job>,
}

impl MergeView {
    fn spawn(&self, ctx: &egui::Context, f: impl FnOnce() -> Job + Send + 'static) {
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(f());
            ctx.request_repaint();
        });
    }

    fn changes(&self) -> &[worktree::WorktreeChange] {
        match &self.review {
            Some(Ok(r)) => &r.changes,
            _ => &[],
        }
    }

    fn load_diff(&mut self, ctx: &egui::Context) {
        let Some(Ok(r)) = &self.review else { return };
        let Some(ch) = r.changes.get(self.sel).cloned() else { return };
        if self.diff.as_ref().is_some_and(|(rel, _)| *rel == ch.rel) {
            return;
        }
        self.diff = Some((ch.rel.clone(), String::new()));
        let (repo, dir, base) = (self.repo.clone(), self.worktree.clone(), r.base.clone());
        self.spawn(ctx, move || Job::Diff(ch.rel.clone(), worktree::diff_since(&repo, &dir, &base, &ch)));
    }
}

impl CopaneApp {
    /// A tab's close (×): a worktree agent asks first (as copane's closeSession).
    pub(super) fn close_worktree_tab(&mut self, id: u64) {
        if self.ai.sessions.len() < 2 {
            return self.notify(msg::ONLY_AGENT, NoticeKind::Info);
        }
        let Some(s) = self.ai.sessions.iter().find(|s| s.id == id) else { return };
        let (Some(branch), Some(dir)) = (s.branch.clone(), s.worktree_dir()) else {
            return self.ai.close_session(id);
        };
        self.modal = Some(Modal::Confirm {
            title: msg::close_title(&s.label()),
            body: msg::close_body(&dir, &branch),
            options: vec![
                (format!("{} (m)", msg::CLOSE_MERGE), ConfirmAction::WorktreeMerge(id)),
                (format!("{} (r)", msg::CLOSE_REMOVE), ConfirmAction::WorktreeRemove(id)),
                (format!("{} (k)", msg::CLOSE_KEEP), ConfirmAction::WorktreeKeep(id)),
                (msg::CANCEL.into(), ConfirmAction::Cancel),
            ],
        });
    }

    /// The close question's answers, and the after-merge question's.
    pub(super) fn worktree_confirm(&mut self, action: ConfirmAction, ctx: &egui::Context) {
        let repo = self.ai.repo().cloned();
        match action {
            ConfirmAction::WorktreeMerge(id) => self.open_merge(id, ctx),
            ConfirmAction::WorktreeKeep(id) => self.ai.close_session(id),
            ConfirmAction::WorktreeRemove(id) => {
                let Some(s) = self.ai.sessions.iter().find(|s| s.id == id) else { return };
                let (branch, dir) = (s.branch.clone().unwrap_or_default(), s.worktree_dir().unwrap_or_default());
                self.ai.close_session(id);
                match repo.map(|r| worktree::remove_on_close(&r, &dir)) {
                    Some(Ok(())) => self.notify(msg::close_removed(&dir, &branch), NoticeKind::Info),
                    Some(Err(e)) => self.notify(msg::close_kept(&e), NoticeKind::Warn),
                    None => {}
                }
            }
            ConfirmAction::MergedRemove(id, dir, branch) => {
                self.ai.close_session(id);
                match repo.map(|r| worktree::remove_after_merge(&r, &dir, &branch)) {
                    Some(Ok(())) => self.notify(msg::merged_removed(&branch), NoticeKind::Info),
                    Some(Err(e)) => self.notify(msg::merged_worktree_kept(&e), NoticeKind::Warn),
                    None => {}
                }
            }
            ConfirmAction::MergedKeep(id, branch) => {
                self.ai.recount_session(id);
                self.notify(msg::merged_kept(&branch), NoticeKind::Info);
            }
            _ => {}
        }
    }

    /// AI: review & merge this agent's worktree (the visible agent, or `id`).
    pub(super) fn open_merge(&mut self, id: u64, ctx: &egui::Context) {
        let Some(s) = self.ai.sessions.iter().find(|s| s.id == id) else { return };
        let (Some(branch), Some(dir), Some(repo)) = (s.branch.clone(), s.worktree_dir(), self.ai.repo().cloned()) else {
            return self.notify(msg::NOT_A_WORKTREE_AGENT, NoticeKind::Info);
        };
        let (tx, rx) = channel();
        let view = MergeView {
            session: id,
            name: s.name.clone(),
            branch: branch.clone(),
            worktree: dir.clone(),
            repo: repo.clone(),
            review: None,
            sel: 0,
            diff: None,
            status: None,
            ask: None,
            blocked: false,
            busy: false,
            tx,
            rx,
        };
        view.spawn(ctx, move || Job::Review(worktree::review(&repo, &dir, &branch)));
        self.modal = Some(Modal::Merge(Box::new(view)));
    }

    pub(super) fn merge_command(&mut self, ctx: &egui::Context) {
        match self.ai.sessions.get(self.ai.active) {
            Some(s) if s.branch.is_some() => self.open_merge(s.id, ctx),
            _ => self.notify(msg::NOT_A_WORKTREE_AGENT, NoticeKind::Info),
        }
    }

    fn start_merge(&mut self, v: &mut MergeView, ctx: &egui::Context, mine: bool) {
        let Some(repo) = self.ai.repo().cloned() else { return };
        // The agent must not write while its work is committed and merged: stop it first.
        self.ai.stop_session(v.session);
        v.busy = true;
        v.status = Some((if mine { msg::COMMITTING_MINE.into() } else { msg::MERGING.into() }, Tone::Busy));
        let (dir, name, branch) = (v.worktree.clone(), v.name.clone(), v.branch.clone());
        v.spawn(ctx, move || {
            Job::Merged(if mine { worktree::commit_mine_and_merge(&repo, &dir, &name, &branch) } else { worktree::merge_agent(&repo, &dir, &name, &branch) })
        });
    }

    /// Draw the merge dialog; `false` when it closed.
    pub(super) fn merge_ui(&mut self, ctx: &egui::Context, v: &mut MergeView) -> bool {
        // Finished work.
        while let Ok(job) = v.rx.try_recv() {
            match job {
                Job::Review(r) => {
                    if let Err(e) = &r {
                        v.status = Some((e.clone(), Tone::Error));
                    }
                    v.review = Some(r);
                }
                Job::Diff(rel, d) => {
                    if v.diff.as_ref().is_some_and(|(r, _)| *r == rel) {
                        v.diff = Some((rel, d));
                    }
                }
                Job::Merged(r) => {
                    v.busy = false;
                    self.git.refresh();
                    match r {
                        Ok(Merged::Clean) => {
                            let n = v.changes().len();
                            self.modal = Some(Modal::Confirm {
                                title: msg::MERGED_TITLE.into(),
                                body: msg::merged_body(n, &v.branch),
                                options: vec![
                                    (format!("{} (r)", msg::MERGED_REMOVE), ConfirmAction::MergedRemove(v.session, v.worktree.clone(), v.branch.clone())),
                                    (format!("{} (k)", msg::MERGED_KEEP), ConfirmAction::MergedKeep(v.session, v.branch.clone())),
                                ],
                            });
                            return false;
                        }
                        Ok(Merged::Conflicts(n)) => {
                            self.notify(msg::merge_conflicts(n), NoticeKind::Warn);
                            return false;
                        }
                        Err(e) => {
                            v.blocked = matches!(e, MergeError::Blocked { .. });
                            v.status = Some((e.message(), Tone::Error));
                        }
                    }
                }
                Job::Discarded(r) => match r {
                    Ok(()) => {
                        self.ai.close_session(v.session);
                        self.notify(msg::discarded(&v.name, &v.branch), NoticeKind::Info);
                        return false;
                    }
                    Err(e) => {
                        v.busy = false;
                        v.status = Some((msg::remove_failed(&e), Tone::Error));
                    }
                },
            }
        }
        v.load_diff(ctx);

        // Keys.
        let n = v.changes().len();
        let pressed = |k: Key| ctx.input_mut(|i| i.consume_key(Modifiers::NONE, k));
        if let Some((_, ask)) = v.ask {
            let yes = pressed(Key::Y);
            if yes || pressed(Key::N) || pressed(Key::Escape) {
                v.ask = None;
            }
            if yes {
                match ask {
                    Ask::CommitMine => self.start_merge(v, ctx, true),
                    Ask::Discard => {
                        let Some(repo) = self.ai.repo().cloned() else { return true };
                        self.ai.stop_session(v.session);
                        v.busy = true;
                        let (dir, branch) = (v.worktree.clone(), v.branch.clone());
                        v.spawn(ctx, move || Job::Discarded(worktree::discard(&repo, &dir, &branch)));
                    }
                }
            }
        } else if !v.busy {
            if pressed(Key::Escape) {
                return false;
            }
            if pressed(Key::ArrowDown) || pressed(Key::J) {
                v.sel = (v.sel + 1).min(n.saturating_sub(1));
            }
            if pressed(Key::ArrowUp) || pressed(Key::K) {
                v.sel = v.sel.saturating_sub(1);
            }
            if pressed(Key::Enter) && self.merge_open_file(v) {
                return false;
            }
            if pressed(Key::M) && n > 0 {
                self.start_merge(v, ctx, false);
            }
            if pressed(Key::D) {
                v.ask = Some((msg::discard_confirm(n, &v.branch), Ask::Discard));
            }
            if v.blocked && pressed(Key::C) {
                let mine = self.ai.repo().map_or(0, |r| worktree::uncommitted_count(r, &r.top));
                v.ask = Some((msg::commit_mine_confirm(mine, &v.branch), Ask::CommitMine));
            }
            if v.blocked && pressed(Key::S) {
                self.run("git.changes", ctx);
                return false;
            }
        }

        // Drawing: a large dialog, files on the left and the diff on the right.
        let screen = ctx.content_rect();
        let size = vec2((screen.width() - 40.0).min(1100.0), screen.height() - crate::style::TITLE_H - 40.0);
        let into = self.git.branch.as_ref().map(|b| b.name.clone());
        let mut keep = true;
        let mut clicked: Option<char> = None;
        let mut open = false;
        egui::Area::new(egui::Id::unique("duet-merge")).order(egui::Order::Foreground).anchor(Align2::CENTER_TOP, vec2(0.0, crate::style::TITLE_H + 12.0)).show(ctx, |ui| {
            Frame::popup(ui.style()).fill(c(col::RAISED_BG)).stroke(Stroke::new(1.0, c(col::BORDER))).corner_radius(crate::style::RADIUS_POPUP).inner_margin(Margin::same(12)).show(ui, |ui| {
                ui.set_width(size.x);
                ui.set_height(size.y);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(msg::merge_title(&v.name, &v.branch, into.as_deref())).strong().size(15.0));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(egui::Button::new(crate::style::icon::CLOSE).frame(false)).clicked() {
                            keep = false;
                        }
                    });
                });
                ui.add_space(6.0);
                let body_h = size.y - 64.0;
                ui.horizontal_top(|ui| {
                    let left_w = (size.x * 0.3).max(220.0);
                    ui.vertical(|ui| {
                        ui.set_width(left_w);
                        ui.horizontal(|ui| {
                            let btn = |ui: &mut egui::Ui, label: &str| ui.add_enabled(!v.busy, egui::Button::new(label).fill(c(col::SEGMENT_BG))).clicked();
                            if btn(ui, msg::MERGE_BUTTON) {
                                clicked = Some('m');
                            }
                            if btn(ui, msg::DISCARD_BUTTON) {
                                clicked = Some('d');
                            }
                        });
                        if v.blocked {
                            ui.horizontal(|ui| {
                                if ui.add(egui::Button::new(msg::COMMIT_MINE_BUTTON).fill(c(col::SEGMENT_BG))).clicked() {
                                    clicked = Some('c');
                                }
                                if ui.add(egui::Button::new(msg::SOURCE_CONTROL_BUTTON).fill(c(col::SEGMENT_BG))).clicked() {
                                    clicked = Some('s');
                                }
                            });
                        }
                        ui.add_space(6.0);
                        match &v.review {
                            None => {
                                ui.label(RichText::new(msg::READING).color(c(col::DIM)));
                            }
                            Some(Ok(r)) if r.changes.is_empty() => {
                                ui.label(RichText::new(msg::NO_CHANGES).color(c(col::DIM)));
                            }
                            Some(Ok(r)) => {
                                egui::ScrollArea::vertical().id_salt("merge-files").max_height(body_h - 40.0).show(ui, |ui| {
                                    for (i, ch) in r.changes.iter().enumerate() {
                                        let letter_col = match ch.status {
                                            ChangeStatus::Added => col::OK,
                                            ChangeStatus::Modified => col::WARN,
                                            ChangeStatus::Deleted => col::ERROR,
                                        };
                                        let (rect, resp) = ui.allocate_exact_size(vec2(left_w, 22.0), Sense::click());
                                        if i == v.sel {
                                            ui.painter().rect_filled(rect, 4.0, c(col::SELECTION_BG));
                                        } else if resp.hovered() {
                                            ui.painter().rect_filled(rect, 4.0, c(col::CURRENT_LINE_BG));
                                        }
                                        let y = rect.center().y;
                                        ui.painter().text(egui::pos2(rect.left() + 6.0, y), Align2::LEFT_CENTER, ch.status.letter(), egui::FontId::monospace(12.0), c(letter_col));
                                        ui.painter().text(egui::pos2(rect.left() + 22.0, y), Align2::LEFT_CENTER, &ch.rel, egui::FontId::proportional(12.5), c(col::TEXT));
                                        if resp.clicked() {
                                            v.sel = i;
                                        }
                                        if resp.double_clicked() {
                                            open = true;
                                        }
                                        if i == v.sel && (pressed_any(ui)) {
                                            resp.scroll_to_me(None);
                                        }
                                    }
                                });
                            }
                            Some(Err(_)) => {}
                        }
                    });
                    ui.separator();
                    ui.vertical(|ui| {
                        egui::ScrollArea::both().id_salt(("merge-diff", v.sel)).max_height(body_h).auto_shrink([false, false]).show(ui, |ui| {
                            match &v.diff {
                                Some((_, d)) if !d.is_empty() => {
                                    for l in d.lines() {
                                        let (bg, fg) = match l.chars().next() {
                                            Some('+') => (c(col::DIFF_ADDED_BG), c(col::TEXT)),
                                            Some('-') => (c(col::DIFF_REMOVED_BG), c(col::TEXT)),
                                            Some('@') => (Color32::TRANSPARENT, c(col::ACCENT)),
                                            _ => (Color32::TRANSPARENT, c(col::DIM)),
                                        };
                                        Frame::new().fill(bg).show(ui, |ui| {
                                            ui.set_min_width(ui.available_width());
                                            ui.add(egui::Label::new(RichText::new(l).monospace().size(12.0).color(fg)).extend());
                                        });
                                    }
                                }
                                Some(_) if v.changes().get(v.sel).is_some_and(|c| c.status == ChangeStatus::Deleted) => {
                                    ui.label(RichText::new("Deleted").color(c(col::DIM)));
                                }
                                _ => {}
                            }
                        });
                    });
                });
                ui.add_space(4.0);
                let (text, color) = match (&v.ask, &v.status) {
                    (Some((t, _)), _) => (t.clone(), col::WARN),
                    (None, Some((t, Tone::Error))) => (t.clone(), col::ERROR),
                    (None, Some((t, Tone::Busy))) => (t.clone(), col::WARN),
                    (None, None) => (msg::HINT.to_string(), col::DIM),
                };
                ui.label(RichText::new(text).color(c(color)).size(12.0));
            });
        });
        match clicked {
            Some('m') if n > 0 => self.start_merge(v, ctx, false),
            Some('d') => v.ask = Some((msg::discard_confirm(n, &v.branch), Ask::Discard)),
            Some('c') => {
                let mine = self.ai.repo().map_or(0, |r| worktree::uncommitted_count(r, &r.top));
                v.ask = Some((msg::commit_mine_confirm(mine, &v.branch), Ask::CommitMine));
            }
            Some('s') => {
                self.run("git.changes", ctx);
                return false;
            }
            _ => {}
        }
        if open && self.merge_open_file(v) {
            return false;
        }
        keep
    }

    /// Enter: open the selected file from the agent's worktree (not a deleted one).
    fn merge_open_file(&mut self, v: &MergeView) -> bool {
        let Some(ch) = v.changes().get(v.sel) else { return false };
        if ch.status == ChangeStatus::Deleted {
            return false;
        }
        let p = v.worktree.join(&ch.rel);
        self.open_file(&p);
        true
    }
}

/// Did the selection move by key this frame (keep the selected row in view)?
fn pressed_any(ui: &egui::Ui) -> bool {
    ui.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Key { key: Key::ArrowDown | Key::ArrowUp | Key::J | Key::K, pressed: true, .. })))
}
