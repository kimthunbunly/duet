//! File-tree actions behind the tree keys, its right-click menu and drag and drop (port of
//! copane's `files/treeActions.ts`): new file / folder, rename, delete, move, reveal, copy path,
//! send to AI, and the AI-review items. Also the two small dialogs they use: a context menu
//! (`Modal::Menu`) and a one-line prompt (`Modal::Prompt`) that stays open on an error.

use super::{ConfirmAction, CopaneApp, Focus, Modal, NoticeKind};
use crate::style::{self, c};
use duet_core::fileops;
use duet_core::theme::ui as col;
use egui::{Align2, FontId, Key, Modifiers, Pos2, Rect, Sense, pos2, vec2};
use std::path::{Path, PathBuf};

/// What a menu row does.
#[derive(Clone, Debug)]
pub enum MenuAction {
    NewFile(Option<PathBuf>),
    NewFolder(Option<PathBuf>),
    Rename(PathBuf),
    Delete(PathBuf),
    Reveal(PathBuf),
    Copy(String),
    SendToAi(PathBuf),
    ReviewAi(PathBuf),
    AcceptAi(PathBuf),
    AcceptAiFolder(PathBuf),
    OpenPreview(PathBuf),
    /// Run a command (the editor's menu).
    Run(&'static str),
    /// Source control rows: open, stage / unstage (.1: staged now), discard (.1: untracked), history.
    ScmOpen(PathBuf),
    ScmStage(PathBuf, bool),
    ScmDiscard(PathBuf, bool),
    ScmHistory(PathBuf),
    /// Source control: show this repository.
    ScmRepo(PathBuf),
}

#[derive(Clone, Debug)]
pub struct MenuItem {
    pub label: String,
    pub hint: String,
    pub enabled: bool,
    pub action: MenuAction,
}

fn item(label: impl Into<String>, hint: &str, action: MenuAction) -> MenuItem {
    MenuItem { label: label.into(), hint: hint.into(), enabled: true, action }
}

/// What a prompt's text is for.
#[derive(Clone, Debug)]
pub enum PromptAction {
    NewFile(PathBuf),
    NewFolder(PathBuf),
    Rename(PathBuf),
}

/// "Reveal in Finder" and its kin.
pub fn reveal_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "Reveal in Finder"
    } else if cfg!(windows) {
        "Reveal in File Explorer"
    } else {
        "Open Containing Folder"
    }
}

impl CopaneApp {
    fn rel(&self, p: &Path) -> String {
        let r = p.strip_prefix(&self.root).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_else(|_| p.display().to_string());
        if r.is_empty() { ".".into() } else { r }
    }

    /// The folder new items go into: the row itself when it is a folder, else its parent.
    fn target_dir(&self, row: Option<&Path>) -> PathBuf {
        match row {
            None => self.root.clone(),
            Some(p) if self.fs.is_dir(p) => p.to_path_buf(),
            Some(p) => p.parent().map_or(self.root.clone(), Path::to_path_buf),
        }
    }

    pub(super) fn tree_new(&mut self, row: Option<PathBuf>, folder: bool) {
        let dir = self.target_dir(row.as_deref());
        if row.as_deref().is_some_and(Path::is_dir) {
            self.tree.expand(&dir);
        }
        let where_ = if dir == self.root { "the project root".to_string() } else { format!("{}/", self.rel(&dir)) };
        self.modal = Some(Modal::Prompt {
            title: if folder { "New folder" } else { "New file" }.into(),
            label: format!("Name in {where_} (use / for subfolders)"),
            text: String::new(),
            action: if folder { PromptAction::NewFolder(dir) } else { PromptAction::NewFile(dir) },
            error: None,
            fresh: true,
        });
    }

    pub(super) fn tree_rename(&mut self, path: PathBuf) {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        self.modal = Some(Modal::Prompt {
            title: if self.fs.is_dir(&path) { "Rename folder" } else { "Rename file" }.into(),
            label: format!("New name for {}", self.rel(&path)),
            text: name,
            action: PromptAction::Rename(path),
            error: None,
            fresh: true,
        });
    }

    pub(super) fn tree_delete(&mut self, path: PathBuf) {
        let mut body = format!("Permanently delete {}?", self.rel(&path));
        if self.fs.is_dir(&path) {
            let n = fileops::count_entries(self.fs.as_ref(), &path, 10_000);
            let inside = if n == 0 { "nothing inside (empty)".to_string() } else { format!("{n} item{} inside", if n == 1 { "" } else { "s" }) };
            body = format!("Permanently delete folder {} and {inside}?", self.rel(&path));
        }
        let unsaved = self.buffers.list().iter().filter(|b| b.dirty() && b.path.starts_with(&path)).count();
        if unsaved > 0 {
            body.push_str(&format!(" {unsaved} open file{} unsaved changes.", if unsaved == 1 { " has" } else { "s have" }));
        }
        self.modal = Some(Modal::Confirm { title: "Delete".into(), body, options: vec![("Delete".into(), ConfirmAction::Delete(path)), ("Cancel".into(), ConfirmAction::Cancel)] });
    }

    /// Drag and drop: move `from` into `to_dir`, after asking (as VS Code does by default).
    pub(super) fn tree_move(&mut self, from: PathBuf, to_dir: PathBuf) {
        if from.parent() == Some(to_dir.as_path()) || to_dir.starts_with(&from) {
            return;
        }
        let where_ = if to_dir == self.root { "the project root".to_string() } else { format!("{}/", self.rel(&to_dir)) };
        self.modal = Some(Modal::Confirm {
            title: "Move".into(),
            body: format!("Move {} into {where_}?", self.rel(&from)),
            options: vec![("Move".into(), ConfirmAction::Move(from, to_dir)), ("Cancel".into(), ConfirmAction::Cancel)],
        });
    }

    pub(super) fn do_delete(&mut self, path: &Path) {
        self.focus = Focus::Tree;
        let rows: Vec<PathBuf> = self.tree.rows().iter().map(|r| r.entry.path.clone()).collect();
        let i = rows.iter().position(|p| p == path).unwrap_or(0);
        if let Err(e) = fileops::delete_path(self.fs.as_ref(), path) {
            return self.notify(e, NoticeKind::Error);
        }
        self.buffers.path_deleted(path);
        self.tree.on_fs_changes(&[path.to_path_buf()]);
        let after: Vec<PathBuf> = self.tree.rows().iter().map(|r| r.entry.path.clone()).collect();
        self.tree.select(after.get(i.min(after.len().saturating_sub(1))).cloned());
        self.forget_file_list();
        let rel = self.rel(path);
        self.notify(format!("Deleted {rel}"), NoticeKind::Info);
    }

    pub(super) fn do_move(&mut self, from: &Path, to_dir: &Path) {
        self.focus = Focus::Tree;
        let planned = to_dir.join(from.file_name().unwrap_or_default());
        // The tabs move first so the watcher's echo doesn't report them deleted.
        self.buffers.rename_path(from, &planned);
        match fileops::move_path(self.fs.as_ref(), from, to_dir) {
            Ok(to) => {
                self.tree.renamed(from, &to);
                self.nav.rename_path(from, &to);
                self.tree.reveal(&to);
                self.forget_file_list();
                let rel = self.rel(&to);
                self.notify(format!("Moved to {rel}"), NoticeKind::Info);
            }
            Err(e) => {
                self.buffers.rename_path(&planned, from);
                self.notify(e, NoticeKind::Error);
            }
        }
    }

    /// The prompt's Enter. An error keeps it open with the message.
    fn submit_prompt(&mut self, action: &PromptAction, text: &str) -> Result<(), String> {
        match action {
            PromptAction::NewFile(dir) | PromptAction::NewFolder(dir) => {
                let folder = matches!(action, PromptAction::NewFolder(_));
                let path = if folder { fileops::create_folder(self.fs.as_ref(), dir, text)? } else { fileops::create_file(self.fs.as_ref(), dir, text)? };
                self.tree.on_fs_changes(std::slice::from_ref(&path));
                self.tree.reveal(&path);
                self.forget_file_list();
                if folder {
                    self.tree.expand(&path);
                    self.focus = Focus::Tree;
                } else {
                    self.open_file(&path);
                    self.focus = Focus::Editor;
                }
            }
            PromptAction::Rename(from) => {
                let name = from.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                if text.trim() == name {
                    return Ok(());
                }
                let planned = fileops::rename_target(from, text)?;
                self.buffers.rename_path(from, &planned);
                let to = match fileops::rename_path(self.fs.as_ref(), from, text) {
                    Ok(to) => to,
                    Err(e) => {
                        self.buffers.rename_path(&planned, from);
                        return Err(e);
                    }
                };
                self.focus = Focus::Tree;
                self.tree.renamed(from, &to);
                self.nav.rename_path(from, &to);
                self.tree.reveal(&to);
                self.forget_file_list();
                let rel = self.rel(&to);
                self.notify(format!("Renamed to {rel}"), NoticeKind::Info);
            }
        }
        Ok(())
    }

    /// A one-line prompt. Returns whether it should close.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn prompt_ui(&mut self, ui: &mut egui::Ui, title: &str, label: &str, text: &mut String, action: &PromptAction, error: &mut Option<String>, fresh: &mut bool, enter: bool) -> bool {
        ui.label(egui::RichText::new(title).strong().size(15.0));
        ui.label(egui::RichText::new(label).color(c(col::DIM)).size(12.5));
        ui.add_space(4.0);
        let out = egui::TextEdit::singleline(text).desired_width(f32::INFINITY).margin(egui::Margin::symmetric(8, 6)).show(ui);
        out.response.request_focus();
        if *fresh {
            *fresh = false;
            // Renaming "a.ts" selects "a": the cursor goes before the extension.
            let n = text.chars().count();
            let end = match action {
                PromptAction::Rename(p) if !self.fs.is_dir(p) => text.rfind('.').filter(|i| *i > 0).map_or(n, |i| text[..i].chars().count()),
                _ => n,
            };
            let mut state = out.state;
            state.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(end))));
            state.store(ui.ctx(), out.response.id);
        }
        if out.response.changed() {
            *error = None;
        }
        if let Some(e) = error {
            ui.label(egui::RichText::new(e.as_str()).color(c(col::ERROR)).size(12.5));
        }
        if enter {
            match self.submit_prompt(action, text) {
                Ok(()) => return true,
                Err(e) => *error = Some(e),
            }
        }
        false
    }

    // ---- menus ----

    /// Right-click in the tree: on a row, or below them (the project folder).
    pub(super) fn open_tree_menu(&mut self, row: Option<PathBuf>, at: Pos2) {
        let mut items = vec![item("New File…", "a", MenuAction::NewFile(row.clone())), item("New Folder…", "⇧A", MenuAction::NewFolder(row.clone()))];
        match &row {
            Some(p) => {
                let is_dir = self.fs.is_dir(p);
                let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let reveal_keys = duet_core::keymap::pretty_keys("alt+shift+r", self.keymap.mac);
                items.push(item("Rename…", "r", MenuAction::Rename(p.clone())));
                items.push(item("Delete…", "Del", MenuAction::Delete(p.clone())));
                items.push(item(reveal_label(), &reveal_keys, MenuAction::Reveal(p.clone())));
                items.push(item("Copy Path", "", MenuAction::Copy(p.display().to_string())));
                items.push(item("Copy Relative Path", "", MenuAction::Copy(self.rel(p))));
                let mut send = item(format!("Send to AI (@{name})"), "", MenuAction::SendToAi(p.clone()));
                send.enabled = self.ai.has_agent();
                items.push(send);
                if !is_dir && self.rv.review.has(p) {
                    let keys = self.keymap.shortcut_for("ai.nextChange").unwrap_or_default();
                    items.push(item("Review AI Changes", &keys, MenuAction::ReviewAi(p.clone())));
                    items.push(item("Accept AI Changes", "", MenuAction::AcceptAi(p.clone())));
                }
                if !is_dir && super::preview::is_markdown(p) {
                    let keys = self.keymap.shortcut_for("markdown.openPreview").unwrap_or_default();
                    items.push(item("Open Preview", &keys, MenuAction::OpenPreview(p.clone())));
                }
                if is_dir && self.rv.review.files().iter().any(|f| f.starts_with(p)) {
                    items.push(item("Accept AI Changes in Folder", "", MenuAction::AcceptAiFolder(p.clone())));
                }
            }
            None => items.push(item(reveal_label(), "", MenuAction::Reveal(self.root.clone()))),
        }
        self.modal = Some(Modal::Menu { at, items, selected: None });
    }

    /// Right-click in the editor (copane's `openEditorMenu`).
    pub(super) fn open_editor_menu(&mut self, at: Pos2) {
        let Some(b) = self.buffers.active() else { return };
        let has_sel = b.text.selections.iter().any(|s| !s.is_empty());
        let lsp = self.lsp.mgr.has_server(&b.path);
        let md = super::preview::is_markdown(&b.path);
        let ai = self.ai.has_agent();
        let key = |a: &Self, id: &str| a.keymap.shortcut_for(id).unwrap_or_default();
        let cmd = |a: &Self, label: &str, id: &'static str, enabled: bool| MenuItem { label: label.into(), hint: key(a, id), enabled, action: MenuAction::Run(id) };
        let mut items = vec![
            cmd(self, "Go to Definition", "lsp.definition", lsp),
            cmd(self, "Find All References", "lsp.references", lsp),
            cmd(self, "Quick Fix…", "lsp.quickFix", lsp),
            cmd(self, "Cut", "edit.cut", true),
            cmd(self, "Copy", "edit.copy", true),
            cmd(self, "Paste", "edit.paste", true),
            cmd(self, "Select All", "edit.selectAll", true),
            cmd(self, if has_sel { "Send Selection to AI" } else { "Send File to AI" }, "ai.sendContext", ai),
            cmd(self, "AI: Explain This", "ai.explain", ai),
            cmd(self, "AI: Find and Fix Bugs", "ai.fix", ai),
            cmd(self, "AI: Write Tests", "ai.tests", ai),
        ];
        if md {
            items.push(cmd(self, "Open Preview", "markdown.openPreview", true));
            items.push(cmd(self, "Open Preview to the Side", "markdown.togglePreviewSide", true));
        }
        self.focus = Focus::Editor;
        self.modal = Some(Modal::Menu { at, items, selected: None });
    }

    pub(super) fn run_menu(&mut self, action: MenuAction, ctx: &egui::Context) {
        match action {
            MenuAction::NewFile(row) => self.tree_new(row, false),
            MenuAction::NewFolder(row) => self.tree_new(row, true),
            MenuAction::Rename(p) => self.tree_rename(p),
            MenuAction::Delete(p) => self.tree_delete(p),
            MenuAction::Reveal(_) if !self.fs.is_local() => self.notify("These files are on the server, not on this Mac", NoticeKind::Info),
            MenuAction::Reveal(p) => super::reveal_in_os(&p),
            MenuAction::Copy(text) => {
                ctx.copy_text(text.clone());
                self.notify(format!("Copied {text}"), NoticeKind::Info);
            }
            MenuAction::SendToAi(p) => {
                let slash = if self.fs.is_dir(&p) { "/" } else { "" };
                let typed = format!("@{}{slash} ", self.rel(&p));
                if self.ai.send_to_agent(&typed, None, false) {
                    self.run("focus.ai", ctx);
                } else {
                    self.notify("AI terminal is not running", NoticeKind::Warn);
                }
            }
            MenuAction::ReviewAi(p) => {
                self.open_at_first_ai_change(&p, true);
            }
            MenuAction::AcceptAi(p) => {
                self.rv.review.accept_file(&p);
                let rel = self.rel(&p);
                self.notify(format!("Accepted the AI changes in {rel}"), NoticeKind::Info);
            }
            MenuAction::AcceptAiFolder(p) => {
                let n = self.rv.review.accept_under(&p);
                self.notify(format!("Accepted the AI changes in {n} file{}", if n == 1 { "" } else { "s" }), NoticeKind::Info);
            }
            MenuAction::OpenPreview(p) => {
                self.buffers.open_preview(&p);
                self.focus = Focus::Editor;
            }
            MenuAction::Run(id) => self.run(id, ctx),
            MenuAction::ScmOpen(p) => self.open_file(&p),
            MenuAction::ScmStage(p, staged) => self.toggle_stage(p, staged),
            MenuAction::ScmDiscard(p, untracked) => self.discard_file_ask(p, untracked),
            MenuAction::ScmHistory(p) => self.file_history(p),
            MenuAction::ScmRepo(top) => self.show_repo(top),
        }
    }

    /// A context menu at `at`. Arrows and Enter work too; Escape or a click outside closes it.
    /// Returns (close, chosen action).
    pub(super) fn menu_ui(ctx: &egui::Context, at: Pos2, items: &[MenuItem], selected: &mut Option<usize>) -> (bool, Option<MenuAction>) {
        let (esc, up, down, enter) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::Escape),
                i.consume_key(Modifiers::NONE, Key::ArrowUp),
                i.consume_key(Modifiers::NONE, Key::ArrowDown),
                i.consume_key(Modifiers::NONE, Key::Enter),
            )
        });
        let enabled: Vec<usize> = (0..items.len()).filter(|i| items[*i].enabled).collect();
        if !enabled.is_empty() && (up || down) {
            let cur = selected.and_then(|s| enabled.iter().position(|e| *e == s));
            let next = match (cur, down) {
                (None, true) => 0,
                (None, false) => enabled.len() - 1,
                (Some(c), true) => (c + 1) % enabled.len(),
                (Some(c), false) => (c + enabled.len() - 1) % enabled.len(),
            };
            *selected = Some(enabled[next]);
        }
        let mut chosen = None;
        if enter && let Some(s) = *selected {
            chosen = Some(items[s].action.clone());
        }
        let row_h = 26.0;
        let w = 250.0;
        let h = items.len() as f32 * row_h + 10.0;
        let screen = ctx.content_rect();
        let pos = pos2(at.x.min(screen.right() - w - 6.0), if at.y + h > screen.bottom() - 6.0 { (at.y - h).max(screen.top()) } else { at.y });
        let area = egui::Area::new(egui::Id::unique("duet-context-menu")).order(egui::Order::Foreground).fixed_pos(pos).show(ctx, |ui| {
            egui::Frame::popup(ui.style()).fill(c(col::RAISED_BG)).stroke(egui::Stroke::new(1.0, c(col::BORDER))).corner_radius(style::RADIUS_POPUP).inner_margin(egui::Margin::same(5)).show(ui, |ui| {
                ui.set_width(w - 10.0);
                for (i, it) in items.iter().enumerate() {
                    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), if it.enabled { Sense::click() } else { Sense::hover() });
                    if it.enabled && resp.hovered() && ui.input(|inp| inp.pointer.delta() != egui::Vec2::ZERO) {
                        *selected = Some(i);
                    }
                    if it.enabled && *selected == Some(i) {
                        ui.painter().rect_filled(rect, style::RADIUS_CONTROL, c(col::SELECTION_BG));
                    }
                    let fg = if it.enabled { c(col::TEXT) } else { c(col::IGNORED_FG) };
                    let r = Rect::from_min_max(rect.min + vec2(10.0, 0.0), rect.max - vec2(10.0, 0.0));
                    ui.painter().text(r.left_center(), Align2::LEFT_CENTER, &it.label, FontId::proportional(13.0), fg);
                    if !it.hint.is_empty() {
                        ui.painter().text(r.right_center(), Align2::RIGHT_CENTER, &it.hint, FontId::proportional(12.0), c(col::DIM));
                    }
                    if resp.clicked() {
                        chosen = Some(it.action.clone());
                    }
                }
            });
        });
        let clicked_outside = ctx.input(|i| i.pointer.any_pressed()) && !area.response.contains_pointer();
        (esc || clicked_outside || chosen.is_some(), chosen)
    }
}
