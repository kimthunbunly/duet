//! The application: layout (file tree | editor | AI pane, status bar), focus, key routing to
//! commands, modals (picker, palette, go to line, confirm). Port of copane's `app/App.tsx`,
//! `app/workspace.ts`, `keymap/appKeymap.ts` and the matching parts of `keymap/commands.ts`.

mod editing;
mod git;
mod review;

use crate::ai_pane::AiPane;
use crate::editor_view::{self, EditorView};
use crate::keys::key_string;
use crate::style::c;
use crate::watcher::FileWatcher;
use duet_core::buffers::{BufferId, BufferStore, DiskChange};
use duet_core::config::{Config, config_path, config_read_path, load_config};
use duet_core::files::{WalkResult, walk_files};
use duet_core::fuzzy::{FuzzyMatch, fuzzy_filter};
use duet_core::icons::icon_for;
use duet_core::keymap::{Keymap, Layer, pretty_keys};
use duet_core::theme::ui as col;
use duet_core::tree::TreeModel;
use duet_core::commands;
use egui::{Align2, Event, FontId, Frame, Key, Margin, Modifiers, RichText, Sense, Stroke, pos2, vec2};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Tree,
    Editor,
    Ai,
    /// The find bar's fields.
    Find,
    /// The source control panel (its commit message).
    Scm,
}

impl Focus {
    fn layer(self) -> Layer {
        match self {
            Focus::Tree => Layer::Tree,
            Focus::Editor | Focus::Find | Focus::Scm => Layer::Editor,
            Focus::Ai => Layer::Ai,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeKind {
    Info,
    Warn,
    Error,
}

struct Notice {
    text: String,
    kind: NoticeKind,
    at: Instant,
}

#[derive(Clone)]
enum ConfirmAction {
    SaveClose(BufferId),
    DiscardClose(BufferId),
    SaveAllQuit,
    Quit,
    Cancel,
    Publish(String),
    ForceDeleteBranch(String),
}

enum Modal {
    Picker { query: String, selected: usize, results: Vec<FuzzyMatch>, for_query: Option<String> },
    Palette { query: String, selected: usize },
    GotoLine { text: String },
    Confirm { title: String, body: String, options: Vec<(String, ConfirmAction)> },
    Turns { selected: usize, rows: Vec<review::TurnRow> },
    Compare { title: String, rows: Vec<(char, String)> },
    History { title: String, path: Option<PathBuf>, entries: Vec<duet_core::git::LogEntry>, selected: usize },
    Branches { query: String, selected: usize, list: Vec<duet_core::git::Branch>, delete: bool },
}

/// The project file list for Ctrl+P, built on a background thread.
#[derive(Default)]
struct FileList {
    result: Arc<Mutex<Option<WalkResult>>>,
    loading: bool,
}

pub struct CopaneApp {
    root: PathBuf,
    config: Config,
    keymap: Keymap,
    tree: TreeModel,
    buffers: BufferStore,
    focus: Focus,
    tree_visible: bool,
    ai_visible: bool,
    /// Ctrl+Alt+M / Ctrl+Alt+X: one pane fills the window.
    maximized: Option<Focus>,
    modal: Option<Modal>,
    notice: Option<Notice>,
    pending_chord: Option<(String, Instant)>,
    files: FileList,
    watcher: Option<FileWatcher>,
    /// Closing for real (after the unsaved-changes question).
    allow_close: bool,
    title: String,
    ai: AiPane,
    rv: review::ReviewState,
    /// The turns dialog asked once about files edited since: the next undo goes ahead.
    confirm_turn_undo: bool,
    ed: editing::EditorState,
    git: git::GitState,
}

impl CopaneApp {
    pub fn new(cc: &eframe::CreationContext<'_>, root: PathBuf, open: Option<PathBuf>) -> Self {
        crate::style::install(&cc.egui_ctx);
        let (config, warning) = load_config(&config_read_path());
        let (keymap, unknown) = Keymap::build(&config.keys, config.key_style.is_mac());
        let wrap = config.editor.word_wrap;
        let tree = TreeModel::new(&root, config.tree.show_ignored);
        let ai = AiPane::new(root.clone(), config.ai.clone(), cc.egui_ctx.clone());
        let mut app = Self {
            ai,
            rv: review::ReviewState::new(&root),
            confirm_turn_undo: false,
            ed: editing::EditorState::new(&cc.egui_ctx, wrap),
            git: git::GitState::new(&root, &cc.egui_ctx),
            buffers: BufferStore::new(&root),
            tree,
            ai_visible: !config.ai.start_hidden,
            config,
            keymap,
            focus: Focus::Tree,
            tree_visible: true,
            maximized: None,
            modal: None,
            notice: None,
            pending_chord: None,
            files: FileList::default(),
            watcher: FileWatcher::start(&root, cc.egui_ctx.clone()).ok(),
            allow_close: false,
            title: String::new(),
            root,
        };
        if let Some(w) = warning {
            app.notify(w, NoticeKind::Warn);
        } else if !unknown.is_empty() {
            app.notify(format!("Unknown commands in config keys: {}", unknown.join(", ")), NoticeKind::Warn);
        }
        if let Some(p) = open {
            app.open_file(&p);
        }
        app
    }

    fn notify(&mut self, text: impl Into<String>, kind: NoticeKind) {
        self.notice = Some(Notice { text: text.into(), kind, at: Instant::now() });
    }

    fn open_file(&mut self, path: &Path) {
        match self.buffers.open(path) {
            Ok(_) => {
                self.focus = Focus::Editor;
                let abs = self.buffers.active().map(|b| b.path.clone());
                if let Some(abs) = abs {
                    self.tree.reveal(&abs);
                    if let Some(b) = self.buffers.active()
                        && b.sanitized
                    {
                        let msg = format!("{} has control characters the editor can't keep; saving removes them", b.rel_path);
                        self.notify(msg, NoticeKind::Warn);
                    }
                }
            }
            Err(e) => self.notify(e.to_string(), NoticeKind::Error),
        }
    }

    fn file_list(&mut self) -> Option<WalkResult> {
        if let Some(r) = self.files.result.lock().unwrap().clone() {
            return Some(r);
        }
        if !self.files.loading {
            self.files.loading = true;
            let slot = Arc::clone(&self.files.result);
            let root = self.root.clone();
            std::thread::spawn(move || {
                let r = walk_files(&root, 50_000);
                *slot.lock().unwrap() = Some(r);
            });
        }
        None
    }

    fn forget_file_list(&mut self) {
        self.files = FileList::default();
    }

    // ---- commands ----

    fn run(&mut self, id: &str, ctx: &egui::Context) {
        match id {
            "app.quit" => self.request_quit(ctx),
            "file.save" => self.save_active(),
            "file.saveAll" => {
                for (p, e) in self.save_all_buffers() {
                    self.notify(format!("{p}: {e}"), NoticeKind::Error);
                }
            }
            "file.picker" => self.modal = Some(Modal::Picker { query: String::new(), selected: 0, results: vec![], for_query: None }),
            "app.palette" => self.modal = Some(Modal::Palette { query: String::new(), selected: 0 }),
            "edit.gotoLine" => {
                if self.buffers.active().is_some() {
                    self.modal = Some(Modal::GotoLine { text: String::new() })
                }
            }
            "view.toggleSidebar" => {
                self.tree_visible = !self.tree_visible;
                if !self.tree_visible && self.focus == Focus::Tree {
                    self.focus = Focus::Editor;
                }
            }
            "focus.tree" => {
                self.tree_visible = true;
                self.maximized = None;
                self.focus = Focus::Tree;
            }
            "focus.editor" => {
                if self.maximized == Some(Focus::Ai) {
                    self.maximized = None;
                }
                self.focus = Focus::Editor;
            }
            "focus.ai" => {
                self.ai_visible = true;
                if self.config.editor.save_before_ai {
                    self.save_all_buffers();
                }
                self.focus = Focus::Ai;
            }
            "view.toggleAi" => {
                self.ai_visible = !self.ai_visible;
                if !self.ai_visible && self.focus == Focus::Ai {
                    self.focus = Focus::Editor;
                }
            }
            "view.maximizeEditor" => self.maximized = if self.maximized == Some(Focus::Editor) { None } else { Some(Focus::Editor) },
            "view.maximizeAi" => {
                self.maximized = if self.maximized == Some(Focus::Ai) { None } else { Some(Focus::Ai) };
                if self.maximized.is_some() {
                    self.ai_visible = true;
                    self.focus = Focus::Ai;
                }
            }
            "buffer.close" => {
                if let Some(id) = self.buffers.active_id() {
                    self.close_buffer(id);
                }
            }
            "buffer.next" => self.buffers.cycle(1),
            "buffer.prev" => self.buffers.cycle(-1),
            "buffer.reopenClosed" => {
                if let Some(Err(e)) = self.buffers.reopen_closed() {
                    self.notify(e.to_string(), NoticeKind::Error);
                }
            }
            "buffer.reloadFromDisk" => {
                if let Some(id) = self.buffers.active_id() {
                    self.buffers.reload_from_disk(id);
                }
            }
            "buffer.keepLocal" => {
                if let Some(id) = self.buffers.active_id() {
                    self.buffers.keep_mine(id);
                }
            }
            s if s.starts_with("buffer.goto") => {
                let n: usize = s["buffer.goto".len()..].parse().unwrap_or(1);
                if n == 9 {
                    let last = self.buffers.list().len().saturating_sub(1);
                    self.buffers.goto_index(last);
                } else {
                    self.buffers.goto_index(n - 1);
                }
            }
            "app.openConfig" => {
                let p = config_path();
                if !p.exists() {
                    let _ = std::fs::create_dir_all(p.parent().unwrap());
                    let _ = std::fs::write(&p, "{\n  // See the README for every setting.\n}\n");
                }
                self.open_file(&p);
            }
            "file.openRecent" => self.open_folder_dialog(ctx),
            "file.revealInOS" => {
                let target = if self.focus == Focus::Tree { self.tree.selected.clone() } else { self.buffers.active().map(|b| b.path.clone()) };
                if let Some(p) = target {
                    reveal_in_os(&p);
                }
            }
            "edit.undo" | "edit.redo" | "edit.selectAll" | "edit.copy" | "edit.cut" | "edit.paste" | "edit.lineStart" | "edit.lineEnd"
            | "edit.indent" | "edit.outdent" | "edit.indentLine" | "edit.deleteLine" | "edit.moveLineUp" | "edit.moveLineDown"
            | "edit.duplicateLineUp" | "edit.duplicateLineDown" | "edit.toggleComment" | "edit.addComment" | "edit.removeComment"
            | "edit.trimWhitespace" => self.run_edit(id, ctx),
            "app.help" => self.modal = Some(Modal::Palette { query: String::new(), selected: 0 }),
            "ai.newAgent" | "ai.run" => {
                self.ai_visible = true;
                self.ai.open_menu();
            }
            "ai.newTerminal" => {
                self.ai_visible = true;
                self.ai.new_terminal();
                self.focus = Focus::Ai;
            }
            "find.open" => self.open_find(false),
            "find.replace" => self.open_find(true),
            "edit.addOccurrence" => self.add_occurrence(),
            "edit.allOccurrences" => self.all_occurrences(),
            "view.wordWrap" => self.toggle_wrap(),
            "conflict.acceptCurrent" => self.accept_conflict(duet_core::conflicts::Side::Current),
            "conflict.acceptIncoming" => self.accept_conflict(duet_core::conflicts::Side::Incoming),
            "conflict.acceptBoth" => self.accept_conflict(duet_core::conflicts::Side::Both),
            "ai.nextChange" => self.goto_ai_change(1),
            "ai.prevChange" => self.goto_ai_change(-1),
            "ai.acceptChange" => self.accept_change(),
            "ai.undoChange" => self.undo_change(),
            "ai.acceptFile" => self.accept_file(),
            "ai.undoFile" => self.undo_file(),
            "ai.acceptAll" => {
                self.rv.review.accept_all();
                self.rv.peek = None;
            }
            "ai.turns" => self.open_turns(),
            "ai.reviewChanges" => self.review_changes(),
            "ai.nextAgent" => self.ai.cycle(1),
            "ai.prevAgent" => self.ai.cycle(-1),
            "ai.closeAgent" => self.ai.close_active(),
            "ai.copySelection" => match self.ai.selection_text() {
                Some(t) => ctx.copy_text(t),
                None => self.notify("Nothing selected: drag in the AI pane to select", NoticeKind::Info),
            },
            "ai.sendContext" => self.send_context(None),
            "ai.explain" => self.send_context(Some("Explain what this code does and anything surprising about it.")),
            "ai.fix" => self.send_context(Some("Find bugs in this code and fix them. Keep the change minimal and explain it.")),
            "ai.tests" => self.send_context(Some("Write tests for this code next to the existing tests, then run them.")),
            "ai.fixTerminalError" => match self.ai.terminal_error() {
                Some((tab, err)) => {
                    let prompt = duet_core::ai::format_terminal_error(&err, &self.root, &tab);
                    self.ai_visible = true;
                    if self.ai.send_to_agent("", Some(&prompt), false) {
                        self.focus = Focus::Ai;
                    } else {
                        self.notify("The AI terminal is not running", NoticeKind::Warn);
                    }
                }
                None => self.notify("No terminal shows an error", NoticeKind::Info),
            },
            other if self.git_command(other) => {}
            other => {
                let title = commands::title(other).unwrap_or(other);
                self.notify(format!("\"{title}\" is not ported yet (see PLAN.md)"), NoticeKind::Info);
            }
        }
    }

    fn run_edit(&mut self, id: &str, ctx: &egui::Context) {
        let Some(b) = self.buffers.active_mut() else { return };
        let t = &mut b.text;
        match id {
            "edit.undo" => {
                t.undo();
            }
            "edit.redo" => {
                t.redo();
            }
            "edit.selectAll" => {
                let n = t.len_chars();
                t.selections = vec![duet_core::text::Selection { anchor: 0, head: n }];
            }
            "edit.copy" => ctx.copy_text(editor_view::copy_text(t)),
            "edit.cut" => {
                ctx.copy_text(editor_view::copy_text(t));
                editor_view::cut(t);
            }
            "edit.paste" => {
                if let Ok(s) = arboard::Clipboard::new().and_then(|mut cb| cb.get_text()) {
                    editor_view::paste(t, &s);
                }
            }
            "edit.lineStart" => t.move_carets(false, |t, s| t.rope().line_to_char(t.pos_to_line_col(s.head).0)),
            "edit.lineEnd" => t.move_carets(false, |t, s| t.line_col_to_pos(t.pos_to_line_col(s.head).0, usize::MAX)),
            _ => {
                let comment = line_comment_for(b.extension());
                crate::line_ops::run(&mut b.text, id, comment);
            }
        }
    }

    /// Ctrl+L: the file (or selected lines) as an @-mention plus the snippet, typed into the agent.
    /// With an instruction it is submitted too.
    fn send_context(&mut self, instruction: Option<&str>) {
        let Some(b) = self.buffers.active() else {
            self.notify("No file open", NoticeKind::Warn);
            return;
        };
        let sel = b.text.primary();
        let range = (!sel.is_empty()).then(|| {
            let text = b.text.slice(sel.start(), sel.end());
            let start = b.text.pos_to_line_col(sel.start()).0 + 1;
            let body = text.strip_suffix('\n').unwrap_or(&text);
            (start, start + body.matches('\n').count(), text)
        });
        let ctx = duet_core::ai::format_context(&b.rel_path, range.as_ref().map(|(a, z, t)| (*a, *z, t.as_str())));
        if self.config.editor.save_before_ai {
            self.save_all_buffers();
        }
        self.ai_visible = true;
        let mut typed = ctx.reference;
        let mut pasted = ctx.snippet;
        if let Some(i) = instruction {
            match pasted.as_mut() {
                Some(p) => p.push_str(i),
                None => typed.push_str(i),
            }
        }
        if self.ai.send_to_agent(&typed, pasted.as_deref(), instruction.is_some()) {
            if let Some(i) = instruction {
                self.rv.turns.begin(i);
            }
            self.focus = Focus::Ai;
        } else {
            self.notify("The AI terminal is not running", NoticeKind::Warn);
        }
    }

    fn save_active(&mut self) {
        let Some(id) = self.buffers.active_id() else { return };
        match self.save_buffer(id) {
            Ok(()) => {
                // Our own write: the watcher's event finds the same hash and does nothing.
            }
            Err(e) => self.notify(e.to_string(), NoticeKind::Error),
        }
    }

    fn close_buffer(&mut self, id: BufferId) {
        let Some(b) = self.buffers.by_id(id) else { return };
        if b.dirty() {
            self.modal = Some(Modal::Confirm {
                title: format!("Save changes to {}?", b.name),
                body: "Your changes will be lost if you don't save them.".into(),
                options: vec![
                    ("Save".into(), ConfirmAction::SaveClose(id)),
                    ("Don't save".into(), ConfirmAction::DiscardClose(id)),
                    ("Cancel".into(), ConfirmAction::Cancel),
                ],
            });
        } else {
            self.buffers.close(id);
        }
    }

    fn request_quit(&mut self, ctx: &egui::Context) {
        if self.buffers.has_dirty() {
            let n = self.buffers.list().iter().filter(|b| b.dirty()).count();
            self.modal = Some(Modal::Confirm {
                title: format!("{n} file{} with unsaved changes", if n == 1 { "" } else { "s" }),
                body: "Save them before quitting?".into(),
                options: vec![
                    ("Save all and quit".into(), ConfirmAction::SaveAllQuit),
                    ("Quit without saving".into(), ConfirmAction::Quit),
                    ("Cancel".into(), ConfirmAction::Cancel),
                ],
            });
        } else {
            self.allow_close = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn confirm(&mut self, action: ConfirmAction, ctx: &egui::Context) {
        self.modal = None;
        match action {
            ConfirmAction::SaveClose(id) => match self.save_buffer(id) {
                Ok(()) => self.buffers.close(id),
                Err(e) => self.notify(e.to_string(), NoticeKind::Error),
            },
            ConfirmAction::DiscardClose(id) => self.buffers.close(id),
            ConfirmAction::SaveAllQuit => {
                let errs = self.save_all_buffers();
                if let Some((p, e)) = errs.into_iter().next() {
                    self.notify(format!("{p}: {e}"), NoticeKind::Error);
                } else {
                    self.allow_close = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
            ConfirmAction::Quit => {
                self.allow_close = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            ConfirmAction::Cancel => {}
            ConfirmAction::Publish(b) => self.publish(b),
            ConfirmAction::ForceDeleteBranch(b) => self.force_delete_branch(b),
        }
    }

    fn open_folder_dialog(&mut self, ctx: &egui::Context) {
        if self.buffers.has_dirty() {
            self.notify("Save or close unsaved files before switching folders", NoticeKind::Warn);
            return;
        }
        if let Some(dir) = rfd::FileDialog::new().set_directory(&self.root).pick_folder() {
            self.switch_root(dir, ctx);
        }
    }

    fn switch_root(&mut self, root: PathBuf, ctx: &egui::Context) {
        self.tree = TreeModel::new(&root, self.config.tree.show_ignored);
        self.buffers = BufferStore::new(&root);
        self.watcher = FileWatcher::start(&root, ctx.clone()).ok();
        self.forget_file_list();
        self.ai.shutdown();
        self.ai = AiPane::new(root.clone(), self.config.ai.clone(), ctx.clone());
        let old = self.root.clone();
        self.rv.save_now(&old);
        self.rv = review::ReviewState::new(&root);
        self.git = git::GitState::new(&root, ctx);
        self.root = root;
        self.focus = Focus::Tree;
    }

    // ---- input routing ----

    /// Keys go to commands first (focused layer, then global; chords), the rest to the focused
    /// pane. Returns the events the editor should see.
    fn route_keys(&mut self, ctx: &egui::Context) -> Vec<Event> {
        let events = ctx.input(|i| i.events.clone());
        let mut rest = Vec::new();
        let mut skip_text = false;
        if let Some((_, at)) = &self.pending_chord
            && at.elapsed() > Duration::from_secs(3)
        {
            self.pending_chord = None;
        }
        for ev in events {
            match &ev {
                Event::Key { key, pressed: true, modifiers, .. } => {
                    skip_text = false;
                    if is_modifier_only(*key) {
                        continue;
                    }
                    let ks = key_string(*key, *modifiers);
                    let layer = self.focus.layer();
                    if let Some((first, _)) = self.pending_chord.take() {
                        let full = format!("{first} {ks}");
                        if let Some(id) = self.keymap.resolve(layer, &full).map(str::to_owned) {
                            self.run(&id, ctx);
                        } else {
                            self.notify(format!("{} is not a command", pretty_keys(&full, self.keymap.mac)), NoticeKind::Info);
                        }
                        skip_text = true;
                        continue;
                    }
                    if let Some(id) = self.keymap.resolve(layer, &ks).map(str::to_owned) {
                        // Plain keys that the focused pane needs stay with it (Tab in the tree).
                        if !(self.focus != Focus::Editor && id.starts_with("edit.")) {
                            self.run(&id, ctx);
                            skip_text = true;
                            continue;
                        }
                    }
                    if self.keymap.resolve_starts_chord(layer, &ks) {
                        self.pending_chord = Some((ks, Instant::now()));
                        skip_text = true;
                        continue;
                    }
                    rest.push(ev);
                }
                // Option+letter on a Mac types a character after a command ran: drop it.
                Event::Text(_) if skip_text => skip_text = false,
                _ => rest.push(ev),
            }
        }
        rest
    }

    fn tree_keys(&mut self, events: &[Event]) {
        for ev in events {
            let Event::Key { key, pressed: true, modifiers, .. } = ev else { continue };
            if *modifiers != Modifiers::NONE {
                continue;
            }
            let sel = self.tree.selected.clone();
            let row = sel.as_ref().and_then(|p| self.tree.rows().iter().find(|r| &r.entry.path == p).cloned());
            match key {
                Key::ArrowUp => {
                    self.tree.move_selection(-1);
                }
                Key::ArrowDown => {
                    self.tree.move_selection(1);
                }
                Key::PageUp => {
                    self.tree.move_selection(-20);
                }
                Key::PageDown => {
                    self.tree.move_selection(20);
                }
                Key::Home => {
                    self.tree.move_selection(-1_000_000);
                }
                Key::End => {
                    self.tree.move_selection(1_000_000);
                }
                Key::Enter | Key::Space | Key::ArrowRight => {
                    if let Some(r) = row {
                        if r.entry.is_dir {
                            if *key == Key::ArrowRight && r.expanded {
                                self.tree.move_selection(1);
                            } else {
                                self.tree.toggle(&r.entry.path);
                            }
                        } else if *key != Key::ArrowRight {
                            self.open_file(&r.entry.path);
                            if *key == Key::Space {
                                self.focus = Focus::Tree;
                            }
                        }
                    }
                }
                Key::ArrowLeft => {
                    if let Some(r) = row {
                        if r.entry.is_dir && r.expanded {
                            self.tree.collapse(&r.entry.path);
                        } else if let Some(parent) = r.entry.path.parent()
                            && parent != self.root
                        {
                            self.tree.select(Some(parent.to_path_buf()));
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn handle_fs_changes(&mut self) {
        let Some(w) = &self.watcher else { return };
        let paths = w.drain();
        if paths.is_empty() {
            return;
        }
        if self.tree.on_fs_changes(&paths) {
            self.forget_file_list();
        }
        self.git.refresh();
        self.record_turn_changes(&paths);
        let mut reloaded = vec![];
        for p in &paths {
            let before = self.buffers.by_path(p).map(|b| (b.id, b.text.text()));
            match self.buffers.handle_disk_change(p) {
                DiskChange::Reloaded => {
                    if let Some((id, old)) = before {
                        self.flash_reload(id, &old);
                    }
                    reloaded.push(p.file_name().unwrap_or_default().to_string_lossy().into_owned())
                }
                DiskChange::Conflict => {
                    let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    self.notify(format!("{name} changed on disk while you were editing it: Ctrl+R takes the disk version, saving keeps yours"), NoticeKind::Warn);
                }
                DiskChange::Deleted => {
                    let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    self.notify(format!("{name} was deleted on disk"), NoticeKind::Warn);
                }
                DiskChange::None => {}
            }
        }
        if !reloaded.is_empty() {
            self.notify(format!("Reloaded {}", reloaded.join(", ")), NoticeKind::Info);
        }
        self.update_review(&paths);
    }

    // ---- drawing ----

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        let mut review_clicked = false;
        let mut branch_clicked = false;
        ui.horizontal_centered(|ui| {
            ui.add_space(6.0);
            if let Some((k, _)) = &self.pending_chord {
                ui.label(RichText::new(format!("({}) was pressed. Waiting for the second key of the chord…", pretty_keys(k, self.keymap.mac))).color(c(col::DIM)));
            } else if let Some(n) = &self.notice {
                let color = match n.kind {
                    NoticeKind::Info => col::TEXT,
                    NoticeKind::Warn => col::WARN,
                    NoticeKind::Error => col::ERROR,
                };
                ui.label(RichText::new(&n.text).color(c(color)));
            } else if let Some(bl) = self.blame_status() {
                ui.label(RichText::new(bl).color(c(col::DIM)));
            } else {
                ui.label(RichText::new(crate::short_root(&self.root)).color(c(col::DIM)));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_space(6.0);
                let n = self.rv.review.len();
                if n > 0 {
                    let label = format!("{}  {n} file{} to review", review::AI_MARK, if n == 1 { "" } else { "s" });
                    if ui.add(egui::Label::new(RichText::new(label).color(c(col::AI_EDIT))).sense(Sense::click())).clicked() {
                        review_clicked = true;
                    }
                }
                if let Some(br) = &self.git.branch {
                    let mut label = format!("\u{e725} {}", br.name);
                    if br.ahead > 0 {
                        label.push_str(&format!(" ↑{}", br.ahead));
                    }
                    if br.behind > 0 {
                        label.push_str(&format!(" ↓{}", br.behind));
                    }
                    if ui.add(egui::Label::new(RichText::new(label).color(c(col::DIM))).sense(Sense::click())).on_hover_text("Switch branch").clicked() {
                        branch_clicked = true;
                    }
                }
                if let Some(b) = self.buffers.active() {
                    let (line, colx) = b.text.pos_to_line_col(b.text.primary().head);
                    let sel: usize = b.text.selections.iter().map(|s| s.end() - s.start()).sum();
                    ui.label(RichText::new(b.eol.label()).color(c(col::DIM)));
                    ui.label(RichText::new("UTF-8").color(c(col::DIM)));
                    let mut pos = format!("Ln {}, Col {}", line + 1, colx + 1);
                    if sel > 0 {
                        pos.push_str(&format!(" ({sel} selected)"));
                    }
                    if b.text.selections.len() > 1 {
                        pos.push_str(&format!(" · {} cursors", b.text.selections.len()));
                    }
                    ui.label(RichText::new(pos).color(c(col::DIM)));
                }
            });
        });
        if review_clicked {
            self.run("ai.nextChange", ui.ctx());
        }
        if branch_clicked {
            self.run("git.branches", ui.ctx());
        }
    }

    fn tree_panel(&mut self, ui: &mut egui::Ui) {
        let focused = self.focus == Focus::Tree;
        header(ui, &self.root.file_name().map(|n| n.to_string_lossy().to_uppercase()).unwrap_or_default(), focused);
        self.sidebar_tabs(ui);
        if self.git.repo.is_some() && self.git.sidebar == git::Sidebar::Changes {
            self.scm_panel(ui);
            return;
        }
        let row_h = 22.0;
        let style = self.config.tree.icons;
        let selected = self.tree.selected.clone();
        let rows = self.tree.rows().to_vec();
        let editing = self.rv.turns.editing();
        let mut clicked: Option<(usize, bool)> = None;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show_rows(ui, row_h, rows.len(), |ui, range| {
            for i in range {
                let r = &rows[i];
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
                let is_sel = selected.as_ref() == Some(&r.entry.path);
                let is_open = self.buffers.active().is_some_and(|b| b.path == r.entry.path);
                if is_sel {
                    ui.painter().rect_filled(rect, 0.0, if focused { c(col::SELECTION_BG) } else { c(col::TAB_ACTIVE_BG) });
                } else if resp.hovered() {
                    ui.painter().rect_filled(rect, 0.0, c(col::CURRENT_LINE_BG));
                }
                let mut x = rect.left() + 8.0 + r.depth as f32 * 14.0;
                let font = FontId::proportional(13.5);
                let dim = if r.entry.ignored { c(col::IGNORED_FG) } else { c(col::DIM) };
                if r.entry.is_dir {
                    let arrow = if r.expanded { "▾" } else { "▸" };
                    ui.painter().text(pos2(x, rect.center().y), Align2::LEFT_CENTER, arrow, font.clone(), dim);
                }
                x += 14.0;
                if let Some(icon) = icon_for(&r.entry.name, r.entry.is_dir, r.expanded, style) {
                    let color = if r.entry.ignored { c(col::IGNORED_FG) } else { c(icon.color) };
                    ui.painter().text(pos2(x, rect.center().y), Align2::LEFT_CENTER, icon.glyph, FontId::monospace(14.0), color);
                    x += 20.0;
                }
                let gm = self.git.mark(&r.entry.path, r.entry.is_dir);
                let color = if r.entry.ignored {
                    c(col::IGNORED_FG)
                } else if let Some(m) = gm {
                    git::mark_color(m)
                } else if is_open {
                    c(col::ACCENT)
                } else {
                    c(col::TEXT)
                };
                ui.painter().text(pos2(x, rect.center().y), Align2::LEFT_CENTER, &r.entry.name, font, color);
                let mut right = rect.right() - 12.0;
                if let Some((mark, mc)) = self.tree_mark(&r.entry.path, r.entry.is_dir, &editing) {
                    ui.painter().text(pos2(right, rect.center().y), Align2::RIGHT_CENTER, mark, FontId::proportional(12.0), mc);
                    right -= 16.0;
                }
                if let Some(m) = gm {
                    let label = if r.entry.is_dir { "•".to_string() } else { m.to_string() };
                    ui.painter().text(pos2(right, rect.center().y), Align2::RIGHT_CENTER, label, FontId::monospace(12.0), git::mark_color(m));
                }
                if resp.clicked() {
                    clicked = Some((i, false));
                }
                if resp.double_clicked() {
                    clicked = Some((i, true));
                }
            }
        });
        if let Some((i, _double)) = clicked {
            let r = &rows[i];
            self.focus = Focus::Tree;
            self.tree.select(Some(r.entry.path.clone()));
            if r.entry.is_dir {
                self.tree.toggle(&r.entry.path);
            } else {
                self.open_file(&r.entry.path);
            }
        }
    }

    fn tabs(&mut self, ui: &mut egui::Ui) {
        let mut activate = None;
        let mut close = None;
        egui::ScrollArea::horizontal().id_salt("tabs").scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 1.0;
                let active = self.buffers.active_id();
                for b in self.buffers.list() {
                    let is_active = Some(b.id) == active;
                    let dirty = b.maybe_dirty() && b.dirty();
                    let label = format!("{}{}", b.name, if b.conflict { " ⚠" } else { "" });
                    let galley = ui.painter().layout_no_wrap(label, FontId::proportional(13.0), c(col::TEXT));
                    let w = galley.size().x + 44.0;
                    let (rect, resp) = ui.allocate_exact_size(vec2(w, 30.0), Sense::click());
                    let bg = if is_active { col::TAB_ACTIVE_BG } else { col::TAB_INACTIVE_BG };
                    ui.painter().rect_filled(rect, 0.0, c(bg));
                    if is_active {
                        ui.painter().hline(rect.x_range(), rect.top() + 1.0, Stroke::new(2.0, c(col::ACCENT)));
                    }
                    let text_color = if is_active { c(col::TEXT) } else { c(col::DIM) };
                    ui.painter().galley(pos2(rect.left() + 12.0, rect.center().y - galley.size().y / 2.0), galley, text_color);
                    let close_rect = egui::Rect::from_center_size(pos2(rect.right() - 16.0, rect.center().y), vec2(16.0, 16.0));
                    let hover_close = ui.input(|i| i.pointer.hover_pos()).is_some_and(|p| close_rect.contains(p));
                    let mark = if dirty && !hover_close { "●" } else if resp.hovered() || is_active { "×" } else { "" };
                    ui.painter().text(close_rect.center(), Align2::CENTER_CENTER, mark, FontId::proportional(13.0), c(col::DIM));
                    if resp.clicked() {
                        if hover_close {
                            close = Some(b.id);
                        } else {
                            activate = Some(b.id);
                        }
                    }
                    if resp.middle_clicked() {
                        close = Some(b.id);
                    }
                    resp.on_hover_text(&b.rel_path);
                }
            });
        });
        if let Some(id) = activate {
            self.buffers.activate(id);
            self.focus = Focus::Editor;
        }
        if let Some(id) = close {
            self.close_buffer(id);
        }
    }

    fn editor_area(&mut self, ui: &mut egui::Ui, events: &[Event]) {
        if self.buffers.list().is_empty() {
            let rect = ui.available_rect_before_wrap();
            ui.painter().rect_filled(rect, 0.0, c(col::BG));
            let lines = [
                ("Go to file", "file.picker"),
                ("Command palette", "app.palette"),
                ("Show / hide the file tree", "view.toggleSidebar"),
                ("Focus the AI pane", "focus.ai"),
            ];
            let mut y = rect.center().y - 50.0;
            for (label, id) in lines {
                let keys = self.keymap.shortcut_for(id).unwrap_or_default();
                ui.painter().text(pos2(rect.center().x - 8.0, y), Align2::RIGHT_CENTER, label, FontId::proportional(14.0), c(col::DIM));
                ui.painter().text(pos2(rect.center().x + 8.0, y), Align2::LEFT_CENTER, keys, FontId::monospace(13.0), c(col::TEXT));
                y += 26.0;
            }
            return;
        }
        self.tabs(ui);
        let focused = self.focus == Focus::Editor && self.modal.is_none();
        if let Some(b) = self.buffers.active()
            && b.conflict
        {
            Frame::new().fill(c(col::WARN_BAR_BG)).inner_margin(Margin::symmetric(10, 4)).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("The file changed on disk while you had unsaved edits.").color(c(col::WARN)));
                    if ui.button("Use disk").clicked() {
                        self.run("buffer.reloadFromDisk", ui.ctx());
                    }
                    if ui.button("Keep mine").clicked() {
                        self.run("buffer.keepLocal", ui.ctx());
                    }
                    if ui.button("Merge both").on_hover_text("Apply the disk's change on top of yours").clicked() {
                        self.merge_disk();
                    }
                    if ui.button("Compare").clicked() {
                        self.compare_disk();
                    }
                });
            });
        }
        self.find_bar(ui);
        self.conflict_bar(ui);
        self.review_bar(ui);
        let cfg = self.config.editor.clone();
        let mut decor = self.decorations();
        self.editing_decorations(&mut decor);
        self.git_decorations(&mut decor);
        let reveal = std::mem::take(&mut self.rv.reveal);
        let wrap = self.ed.wrap;
        let Some(b) = self.buffers.active_mut() else { return };
        let view = self.ed.views.entry(b.id).or_default();
        let out = EditorView { cfg: &cfg, focused, decor: &decor, reveal, wrap }.show(ui, b, view, events);
        if let Some(text) = out.copy {
            ui.ctx().copy_text(text);
        }
        if out.clicked {
            self.focus = Focus::Editor;
        }
    }

    fn ai_panel(&mut self, ui: &mut egui::Ui, events: &[Event]) {
        let focused = self.focus == Focus::Ai && self.modal.is_none();
        let turns = &mut self.rv.turns;
        let out = self.ai.show(ui, focused, events, &mut |prompt| turns.begin(&prompt));
        if out.clicked {
            self.focus = Focus::Ai;
            if self.config.editor.save_before_ai {
                self.save_all_buffers();
            }
        }
        if let Some(text) = out.copy {
            ui.ctx().copy_text(text);
        }
        if out.turn_end {
            self.rv.turns.end();
            self.rv.review.take(&self.rv.turns);
        }
        if let Some((mut msg, warn)) = out.notice {
            // Changes waiting for review: say so, with the key that starts it from anywhere.
            let n = self.rv.review.len();
            if msg.ends_with(" finished") && n > 0 {
                msg.push_str(&format!(" · {n} file{} to review ({})", if n == 1 { "" } else { "s" }, self.keymap.shortcut_for("ai.nextChange").unwrap_or_default()));
            }
            self.notify(msg, if warn { NoticeKind::Warn } else { NoticeKind::Info });
        }
        if let Some((path, line, col)) = out.open_file {
            if path.is_file() {
                self.open_file(&path);
                if let Some(b) = self.buffers.active_mut() {
                    let pos = b.text.line_col_to_pos(line.saturating_sub(1), col.saturating_sub(1));
                    b.text.set_caret(pos);
                    let lh = (self.config.editor.font_size * 1.45).round();
                    b.scroll.1 = (line as f32 - 10.0).max(0.0) * lh;
                }
            } else {
                self.notify(format!("No such file: {}", path.display()), NoticeKind::Warn);
            }
        }
        if let Some(id) = out.run_command {
            self.run(id, ui.ctx());
        }
    }

    fn modal_ui(&mut self, ctx: &egui::Context) {
        let Some(mut modal) = self.modal.take() else { return };
        let mut close = false;
        let mut run_cmd: Option<String> = None;
        let mut open: Option<PathBuf> = None;
        let mut confirm: Option<ConfirmAction> = None;
        let esc = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
        let up = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowUp));
        let down = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowDown));
        let enter = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
        if esc {
            close = true;
        }
        let file_list = if matches!(modal, Modal::Picker { .. }) { self.file_list() } else { None };
        let width = 560.0f32.min(ctx.content_rect().width() - 40.0);
        egui::Area::new(egui::Id::unique("duet-modal")).order(egui::Order::Foreground).anchor(Align2::CENTER_TOP, vec2(0.0, 60.0)).show(ctx, |ui| {
            Frame::popup(ui.style()).fill(c(col::PANEL_BG)).stroke(Stroke::new(1.0, c(col::BORDER))).inner_margin(Margin::same(8)).show(ui, |ui| {
                ui.set_width(width);
                match &mut modal {
                    Modal::Picker { query, selected, results, for_query } => {
                        let r = ui.add(egui::TextEdit::singleline(query).hint_text("Go to file").desired_width(f32::INFINITY));
                        r.request_focus();
                        match &file_list {
                            None => {
                                ui.label(RichText::new("Listing files…").color(c(col::DIM)));
                                ui.ctx().request_repaint_after(Duration::from_millis(50));
                            }
                            Some(list) => {
                                if for_query.as_deref() != Some(query.as_str()) {
                                    *results = fuzzy_filter(query, &list.files, 200);
                                    *for_query = Some(query.clone());
                                    *selected = 0;
                                }
                                step(selected, results.len(), up, down);
                                list_rows(ui, results.len(), *selected, |i| {
                                    let m = &results[i];
                                    let path = &list.files[m.index];
                                    (highlighted(path, &m.positions), String::new())
                                })
                                .inspect(|&i| {
                                    *selected = i;
                                    open = Some(self.root.join(&list.files[results[i].index]));
                                });
                                if enter && let Some(m) = results.get(*selected) {
                                    open = Some(self.root.join(&list.files[m.index]));
                                }
                                if list.truncated {
                                    ui.label(RichText::new("Only the first 50,000 files are listed").color(c(col::DIM)));
                                }
                            }
                        }
                    }
                    Modal::Palette { query, selected } => {
                        let r = ui.add(egui::TextEdit::singleline(query).hint_text("Type a command").desired_width(f32::INFINITY));
                        r.request_focus();
                        let titles: Vec<&str> = commands::COMMANDS.iter().map(|(_, t)| *t).collect();
                        let matches = fuzzy_filter(query, &titles, 300);
                        let ordered: Vec<usize> = if query.is_empty() { (0..titles.len()).collect() } else { matches.iter().map(|m| m.index).collect() };
                        step(selected, ordered.len(), up, down);
                        let km = &self.keymap;
                        list_rows(ui, ordered.len(), *selected, |i| {
                            let (id, title) = commands::COMMANDS[ordered[i]];
                            let pos = matches.iter().find(|m| m.index == ordered[i]).map(|m| m.positions.clone()).unwrap_or_default();
                            (highlighted(title, &pos), km.shortcut_for(id).unwrap_or_default())
                        })
                        .inspect(|&i| run_cmd = Some(commands::COMMANDS[ordered[i]].0.to_string()));
                        if enter && let Some(&i) = ordered.get(*selected) {
                            run_cmd = Some(commands::COMMANDS[i].0.to_string());
                        }
                    }
                    Modal::GotoLine { text } => {
                        let r = ui.add(egui::TextEdit::singleline(text).hint_text("Go to line[:column]").desired_width(f32::INFINITY));
                        r.request_focus();
                        if enter {
                            let mut it = text.split([':', ',']).map(|s| s.trim().parse::<usize>().ok());
                            if let Some(Some(line)) = it.next() {
                                let colx = it.next().flatten().unwrap_or(1);
                                if let Some(b) = self.buffers.active_mut() {
                                    let pos = b.text.line_col_to_pos(line.saturating_sub(1), colx.saturating_sub(1));
                                    b.text.set_caret(pos);
                                    let lh = (self.config.editor.font_size * 1.45).round();
                                    b.scroll.1 = (line as f32 - 10.0).max(0.0) * lh;
                                }
                            }
                            close = true;
                        }
                    }
                    Modal::Compare { title, rows } => editing::compare_ui(ui, title, rows),
                    Modal::History { title, path, entries, selected } => self.history_ui(ui, title, path, entries, selected, up, down, enter),
                    Modal::Branches { query, selected, list, delete } => {
                        if self.branches_ui(ui, query, selected, list, *delete, up, down, enter) {
                            close = true;
                        }
                    }
                    Modal::Turns { selected, rows } => {
                        if self.turns_ui(ui, selected, rows, up, down, enter) {
                            close = true;
                        }
                    }
                    Modal::Confirm { title, body, options } => {
                        ui.label(RichText::new(title.as_str()).strong().size(15.0));
                        ui.label(RichText::new(body.as_str()).color(c(col::DIM)));
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            for (i, (label, action)) in options.iter().enumerate() {
                                let b = egui::Button::new(label.as_str()).fill(if i == 0 { c(col::ACCENT_DIM) } else { c(col::SEGMENT_BG) });
                                if ui.add(b).clicked() || (i == 0 && enter) {
                                    confirm = Some(action.clone());
                                }
                            }
                        });
                    }
                }
            });
        });
        if let Some(p) = open {
            self.open_file(&p);
            close = true;
        }
        if let Some(a) = confirm {
            self.confirm(a, ctx);
            return;
        }
        if let Some(id) = run_cmd {
            self.modal = None;
            self.run(&id, ctx);
            return;
        }
        if !close {
            self.modal = Some(modal);
        }
    }
}

fn step(selected: &mut usize, len: usize, up: bool, down: bool) {
    if len == 0 {
        *selected = 0;
        return;
    }
    if up {
        *selected = selected.checked_sub(1).unwrap_or(len - 1);
    }
    if down {
        *selected = (*selected + 1) % len;
    }
    *selected = (*selected).min(len - 1);
}

/// A scrolling list of rows (label, right-hand hint); returns the clicked row.
fn list_rows(ui: &mut egui::Ui, len: usize, selected: usize, mut row: impl FnMut(usize) -> (egui::text::LayoutJob, String)) -> Option<usize> {
    let mut clicked = None;
    let row_h = 24.0;
    egui::ScrollArea::vertical().max_height(420.0).auto_shrink([false, true]).show_rows(ui, row_h, len, |ui, range| {
        for i in range {
            let (job, hint) = row(i);
            let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
            if i == selected {
                ui.painter().rect_filled(rect, 3.0, c(col::SELECTION_BG));
                resp.scroll_to_me(None);
            } else if resp.hovered() {
                ui.painter().rect_filled(rect, 3.0, c(col::CURRENT_LINE_BG));
            }
            let galley = ui.painter().layout_job(job);
            ui.painter().galley(pos2(rect.left() + 8.0, rect.center().y - galley.size().y / 2.0), galley, c(col::TEXT));
            if !hint.is_empty() {
                ui.painter().text(pos2(rect.right() - 8.0, rect.center().y), Align2::RIGHT_CENTER, hint, FontId::monospace(12.0), c(col::DIM));
            }
            if resp.clicked() {
                clicked = Some(i);
            }
        }
    });
    clicked
}

/// Text with the fuzzy-matched chars in the accent colour.
fn highlighted(text: &str, positions: &[usize]) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    for (i, ch) in text.chars().enumerate() {
        let hit = positions.contains(&i);
        job.append(
            &ch.to_string(),
            0.0,
            egui::TextFormat { font_id: FontId::proportional(13.5), color: if hit { c(col::ACCENT) } else { c(col::TEXT) }, ..Default::default() },
        );
    }
    job
}

fn header(ui: &mut egui::Ui, title: &str, focused: bool) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, c(col::HEADER_BG));
    let color = if focused { c(col::ACCENT) } else { c(col::HEADER_FG) };
    ui.painter().text(pos2(rect.left() + 10.0, rect.center().y), Align2::LEFT_CENTER, title, FontId::proportional(12.0), color);
    if focused {
        ui.painter().hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, c(col::BORDER_FOCUSED)));
    }
}

fn is_modifier_only(_k: Key) -> bool {
    false
}

fn line_comment_for(ext: &str) -> &'static str {
    match ext {
        "py" | "sh" | "bash" | "zsh" | "fish" | "rb" | "toml" | "yml" | "yaml" | "conf" | "dockerfile" | "r" | "pl" => "#",
        "sql" | "lua" | "hs" => "--",
        "lisp" | "clj" | "el" => ";",
        "vim" => "\"",
        _ => "//",
    }
}

fn reveal_in_os(path: &Path) {
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg("-R").arg(path).spawn();
    #[cfg(target_os = "windows")]
    let _ = std::process::Command::new("explorer").arg(format!("/select,{}", path.display())).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = std::process::Command::new("xdg-open").arg(path.parent().unwrap_or(path)).spawn();
}

impl eframe::App for CopaneApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        // Closing the window with unsaved files asks first.
        if ctx.input(|i| i.viewport().close_requested()) && !self.allow_close && self.buffers.has_dirty() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.request_quit(&ctx);
        }
        self.handle_fs_changes();
        self.review_tick(&ctx);
        self.syntax_tick();
        self.git_tick();
        if ctx.input(|i| i.viewport().close_requested()) && (self.allow_close || !self.buffers.has_dirty()) {
            let root = self.root.clone();
            self.rv.save_now(&root);
            self.ai.shutdown();
        }
        if let Some(n) = &self.notice
            && n.at.elapsed() > Duration::from_secs(if n.kind == NoticeKind::Info { 4 } else { 10 })
        {
            self.notice = None;
        }
        let title = match self.buffers.active() {
            Some(b) => format!("{}{} — {} — Duet", if b.maybe_dirty() && b.dirty() { "● " } else { "" }, b.name, crate::short_root(&self.root)),
            None => format!("{} — Duet", crate::short_root(&self.root)),
        };
        if title != self.title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title = title;
        }

        let events = if self.modal.is_none() { self.route_keys(&ctx) } else { vec![] };
        if self.focus == Focus::Tree && self.modal.is_none() {
            self.tree_keys(&events);
        }
        let (editor_events, ai_events) = match self.focus {
            Focus::Editor => {
                let ev = self.peek_keys(events, &ctx);
                (self.git_peek_keys(ev, &ctx), vec![])
            }
            Focus::Ai => (vec![], events),
            Focus::Tree | Focus::Find | Focus::Scm => (vec![], vec![]),
        };

        let status = Frame::new().fill(c(col::STATUS_BG));
        egui::Panel::bottom("status").exact_size(24.0).frame(status).show(ui, |ui| self.status_bar(ui));

        let show_tree = self.tree_visible && self.maximized.is_none();
        let show_ai = self.ai_visible && self.maximized != Some(Focus::Editor);
        let show_editor = self.maximized != Some(Focus::Ai);
        let panel = Frame::new().fill(c(col::PANEL_BG));
        if show_tree {
            egui::Panel::left("tree").resizable(true).default_size(250.0).frame(panel).show(ui, |ui| self.tree_panel(ui));
        }
        if show_ai {
            let w = ui.available_width();
            let p = egui::Panel::right("ai").resizable(true).frame(panel);
            let p = if show_editor { p.default_size(w * 0.42) } else { p.exact_size(w) };
            p.show(ui, |ui| self.ai_panel(ui, &ai_events));
        }
        if show_editor {
            egui::CentralPanel::default().frame(Frame::new().fill(c(col::BG))).show(ui, |ui| self.editor_area(ui, &editor_events));
        }
        self.modal_ui(&ctx);
    }
}
