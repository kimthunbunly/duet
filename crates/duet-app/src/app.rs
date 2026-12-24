//! The application: layout (file tree | editor | AI pane, status bar), focus, key routing to
//! commands, modals (picker, palette, go to line, confirm). Port of copane's `app/App.tsx`,
//! `app/workspace.ts`, `keymap/appKeymap.ts` and the matching parts of `keymap/commands.ts`.

mod chrome;
mod editing;
mod git;
mod lsp;
mod review;
mod projects;
mod tree_ops;
mod preview;
mod nav;
mod formatting;
mod workspace;
mod agents;
mod search;
mod link;
mod drop;
pub use projects::{ProjectReq, ProjectTab};
pub use workspace::Leave;

use crate::ai_pane::AiPane;
use crate::editor_view::{self, EditorView};
use crate::keys::key_string;
use crate::style::c;
use crate::watcher::FileWatcher;
use duet_core::buffers::{BufferId, BufferStore, DiskChange};
use duet_core::config::{Config, config_path, config_read_path, load_config};
use duet_core::files::{WalkResult, walk_files};
use duet_core::fuzzy::{FuzzyMatch, fuzzy_filter};
use duet_core::pfs::Fs;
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
    /// The sidebar's SEARCH tab.
    Search,
}

impl Focus {
    fn layer(self) -> Layer {
        match self {
            Focus::Tree => Layer::Tree,
            Focus::Editor | Focus::Find | Focus::Scm | Focus::Search => Layer::Editor,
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
    SaveAllLeave(Leave),
    /// Save even though the file changed on disk / loses control characters.
    ForceSave(BufferId),
    CompareDisk(BufferId),
    Delete(PathBuf),
    Move(PathBuf, PathBuf),
    Leave(Leave),
    Cancel,
    Publish(String),
    ForceDeleteBranch(String),
    /// Closing a worktree agent's tab: review & merge first, remove its worktree, or keep it.
    WorktreeMerge(u64),
    WorktreeRemove(u64),
    WorktreeKeep(u64),
    /// After a merge: remove the worktree and branch and close the tab, or keep them.
    MergedRemove(u64, PathBuf, String),
    MergedKeep(u64, String),
    /// The SEARCH tab's Replace all.
    SearchReplaceAll,
    /// Source control: nothing staged, stage everything and commit.
    StageAllCommit,
    DiscardAll,
    DiscardFile(PathBuf, bool),
    DeleteBranch(String),
    /// Switch to (or create: .1) a branch, saving all first (.2).
    SwitchBranch(String, bool, bool),
}

enum Modal {
    Picker { query: String, selected: usize, results: Vec<FuzzyMatch>, for_query: Option<String> },
    Palette { query: String, selected: usize },
    GotoLine { text: String },
    Confirm { title: String, body: String, options: Vec<(String, ConfirmAction)> },
    /// Review & merge a worktree agent's work.
    Merge(Box<agents::MergeView>),
    Turns(Box<review::TurnsView>),
    Compare { title: String, rows: Vec<(char, String)> },
    History { title: String, path: Option<PathBuf>, entries: Vec<duet_core::git::LogEntry>, selected: usize, diff: Option<(usize, String)> },
    Branches { query: String, selected: usize, list: Vec<duet_core::git::Branch>, delete: bool },
    /// Problems, references, symbols in a file.
    Locations { title: String, query: String, selected: usize, rows: Vec<lsp::LocRow> },
    WsSymbols { query: String, sent: Option<String>, selected: usize, rows: Vec<lsp::LocRow> },
    /// Quick fixes; `ask_ai`: the caret's line has a problem, offer "Ask AI to fix" for it.
    Actions { path: PathBuf, actions: Vec<duet_lsp::CodeAction>, selected: usize, ask_ai: Option<u32> },
    Rename { text: String, path: PathBuf, at: duet_lsp::Position },
    Help,
    /// A right-click menu.
    Menu { at: egui::Pos2, items: Vec<tree_ops::MenuItem>, selected: Option<usize> },
    /// One line of text (new file, rename); an error keeps it open.
    Prompt { title: String, label: String, text: String, action: tree_ops::PromptAction, error: Option<String>, fresh: bool },
    /// A popup of plain text (the resource breakdown).
    Info { text: String },
}

/// The project file list for Ctrl+P, built on a background thread.
#[derive(Default)]
struct FileList {
    result: Arc<Mutex<Option<WalkResult>>>,
    loading: bool,
}

pub struct CopaneApp {
    root: PathBuf,
    /// Where the project's files are: this machine, or a server over SSH.
    fs: Fs,
    /// The connection of a server's project (the same as `fs`), to reconnect it.
    remote: Option<std::sync::Arc<duet_core::remote::RemoteFs>>,
    /// The connection to the server is lost: trying to get it back.
    lost: Option<link::Lost>,
    /// Files dropped on the window, being copied into the project.
    import_job: Option<drop::ImportJob>,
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
    ed: editing::EditorState,
    pv: preview::Previews,
    /// Back / forward through jumps.
    nav: duet_core::nav::NavHistory,
    /// Format Document / format on save in progress.
    fmt_job: Option<formatting::FormatJob>,
    ctx: egui::Context,
    git: git::GitState,
    /// Commands run from the palette, most recent first.
    recent_cmds: Vec<&'static str>,
    lsp: lsp::LspState,
    /// The primary caret on screen last frame (popups anchor to it).
    caret_rect: Option<egui::Rect>,
    /// Open Recent Folder: the welcome page over the editor.
    recent_page: Option<crate::welcome::Welcome>,
    /// Pane widths the user dragged (layout.json).
    layout: duet_core::state::Layout,
    layout_seen: bool,
    /// CPU / memory in the status bar, toggled for this session; None follows the config.
    resources_override: Option<bool>,
    resources: Option<workspace::Resources>,
    /// The window's project tabs (set by the shell each frame) and which one this is.
    pub project_tabs: Vec<ProjectTab>,
    pub active_project: usize,
    /// What this project asks of the shell (switch, open, close a tab).
    pub project_req: Option<ProjectReq>,
    /// A dialog of the window's (Open Remote) is on top: keys are its, not this project's.
    pub input_blocked: bool,
    /// This project's tab was closed (after the unsaved-work question).
    pub closed: bool,
    /// The welcome page over the editor opens its folder in a new project tab.
    recent_new_tab: bool,
    /// A tree row being dragged (to move it into a folder).
    tree_drag: Option<PathBuf>,
    search: search::SearchPanel,
    /// How many of the picker's rows are recent files.
    picker_recent: usize,
    /// Wheel movement over the tab row not yet turned into a tab switch.
    tab_wheel: f32,
    /// The editor tab last scrolled into view (again when another becomes active).
    tab_shown: Option<u64>,
    /// A CLI asks a question at start: focus goes to it once no dialog is open.
    pending_question: Option<String>,
}

impl CopaneApp {
    pub fn new(ctx: &egui::Context, root: PathBuf, open: Option<PathBuf>, restored: Option<duet_core::state::RestoreState>) -> Self {
        Self::with_fs(ctx, duet_core::pfs::local(), root, open, restored)
    }

    /// A project in a folder on a server, over a connection made by Open Remote.
    pub fn new_remote(ctx: &egui::Context, remote: std::sync::Arc<duet_core::remote::RemoteFs>, root: PathBuf) -> Self {
        let mut app = Self::with_fs(ctx, remote.clone(), root, None, None);
        app.remote = Some(remote);
        app
    }

    fn with_fs(ctx: &egui::Context, fs: Fs, root: PathBuf, open: Option<PathBuf>, restored: Option<duet_core::state::RestoreState>) -> Self {
        crate::style::install(ctx);
        let (config, warning) = load_config(&config_read_path());
        let (keymap, unknown) = Keymap::build(&config.keys, config.key_style.is_mac());
        let wrap = config.editor.word_wrap;
        let local = fs.is_local();
        let tree = TreeModel::new(fs.clone(), &root, config.tree.show_ignored);
        // Found once for the git panel, the AI pane and the AI's turns (a round trip on a server).
        let repo = duet_core::git::GitRepo::discover(&fs, &root);
        let ai = AiPane::new(fs.clone(), root.clone(), repo.clone(), config.ai.clone(), ctx.clone());
        let mut app = Self {
            ai,
            rv: review::ReviewState::new(fs.clone(), &state_key(&fs, &root), repo.clone()),
            ed: editing::EditorState::new(ctx, wrap),
            pv: preview::Previews::default(),
            nav: duet_core::nav::NavHistory::new(),
            fmt_job: None,
            ctx: ctx.clone(),
            git: git::GitState::new(&fs, &root, repo, ctx, config.git.scan_depth, config.git.detect_submodules),
            recent_cmds: vec![],
            lsp: lsp::LspState::new(&fs, &root, &config, ctx),
            caret_rect: None,
            recent_page: None,
            layout: duet_core::state::load_layout(),
            layout_seen: false,
            resources_override: None,
            resources: None,
            project_tabs: vec![],
            active_project: 0,
            project_req: None,
            input_blocked: false,
            closed: false,
            recent_new_tab: false,
            tree_drag: None,
            search: search::SearchPanel::default(),
            picker_recent: 0,
            tab_wheel: 0.0,
            tab_shown: None,
            pending_question: None,
            buffers: BufferStore::new(fs.clone(), &root),
            fs,
            remote: None,
            lost: None,
            import_job: None,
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
            watcher: None,
            allow_close: false,
            title: String::new(),
            root,
        };
        app.watcher = match FileWatcher::start(&app.fs, &app.root, ctx.clone()) {
            Ok(w) => Some(w),
            Err(e) if !local => {
                app.notify(format!("Changes on the server won't show by themselves: {e}"), NoticeKind::Warn);
                None
            }
            Err(_) => None,
        };
        duet_core::state::record_recent(app.fs.host(), &app.root);
        if let Some(w) = warning {
            app.notify(w, NoticeKind::Warn);
        } else if !unknown.is_empty() {
            app.notify(format!("Unknown commands in config keys: {}", unknown.join(", ")), NoticeKind::Warn);
        } else if let Some(problem) = duet_core::state::state_dir_problem() {
            app.notify(problem, NoticeKind::Error);
        }
        // A file given: the editor. Otherwise the AI (the tree when the AI starts hidden).
        app.focus = if open.is_some() { Focus::Editor } else if app.config.ai.start_hidden { Focus::Tree } else { Focus::Ai };
        app.restore_recovery();
        match restored {
            Some(st) if !st.files.is_empty() || st.ai.is_some() => app.restore_tabs(&st),
            _ => {
                if let Some(p) = open {
                    app.open_file(&p);
                }
            }
        }
        app.sync_resources(ctx);
        app
    }

    fn notify(&mut self, text: impl Into<String>, kind: NoticeKind) {
        self.notice = Some(Notice { text: text.into(), kind, at: Instant::now() });
    }

    fn open_file(&mut self, path: &Path) {
        match self.buffers.open(path) {
            Ok(_) => {
                self.focus = Focus::Editor;
                self.git.panel.show_diff = false;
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
            let fs = self.fs.clone();
            std::thread::spawn(move || {
                let r = walk_files(&fs, &root, 50_000);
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
        if self.lsp_intercept(id) || self.project_command(id, ctx) {
            return;
        }
        match id {
            "app.quit" => self.leave(Leave::Quit, ctx),
            "app.restart" => self.leave(Leave::Restart, ctx),
            "app.installUpdate" => {
                self.notify("Checking for a new release…", NoticeKind::Info);
                crate::updates::check_now(ctx);
            }
            "view.toggleResources" => self.toggle_resources(ctx),
            "file.save" => self.save_active(),
            "file.saveAll" => {
                self.save_all_buffers();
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
                if !self.tree_visible && matches!(self.focus, Focus::Tree | Focus::Scm | Focus::Search) {
                    self.focus = Focus::Editor;
                }
            }
            "search.files" => self.open_search(false),
            "search.replace" => self.open_search(true),
            "focus.tree" => {
                // From the SEARCH tab: back to FILES.
                self.git.sidebar = git::Sidebar::Files;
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
                if self.focus != Focus::Ai {
                    self.save_before_ai();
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
            "buffer.reopenClosed" => match self.buffers.reopen_closed() {
                None => self.notify("No closed tabs to reopen", NoticeKind::Info),
                Some(Err(e)) => self.notify(format!("Could not reopen: {e}"), NoticeKind::Error),
                Some(Ok(_)) => self.focus = Focus::Editor,
            },
            "buffer.reloadFromDisk" => {
                if let Some(id) = self.buffers.active_id() {
                    let gone = self.buffers.active().is_some_and(|b| !self.fs.exists(&b.path));
                    if gone {
                        let key = self.keymap.shortcut_for("file.save").unwrap_or_default();
                        self.notify(format!("The file is no longer on disk; your version is kept ({key} saves it)"), NoticeKind::Warn);
                    } else {
                        self.buffers.reload_from_disk(id);
                        let undo = self.keymap.shortcut_for("edit.undo").unwrap_or_default();
                        self.notify(format!("Using the version on disk ({undo} brings yours back)"), NoticeKind::Info);
                    }
                }
            }
            "buffer.keepLocal" => {
                if let Some(id) = self.buffers.active_id() {
                    self.buffers.keep_mine(id);
                    self.notify("Keeping your version; saving will overwrite the file", NoticeKind::Info);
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
            "file.openRecent" => self.open_recent_page(false),
            "file.revealInOS" if !self.fs.is_local() => self.notify("These files are on the server, not on this Mac", NoticeKind::Info),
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
            "markdown.openPreview" => self.open_preview(),
            "nav.back" => self.nav_back(),
            "nav.forward" => self.nav_forward(),
            "markdown.togglePreviewSide" => self.toggle_preview_side(),
            "app.help" => self.modal = Some(Modal::Help),
            "ai.newAgent" => {
                self.ai_visible = true;
                self.ai.open_menu();
            }
            "ai.run" => match self.ai.open_run() {
                Ok(()) => self.ai_visible = true,
                Err(e) => self.notify(e, NoticeKind::Warn),
            },
            "app.reportProblem" => {
                let home = std::env::var("HOME").unwrap_or_default();
                let facts = duet_core::ai::report_context(env!("CARGO_PKG_VERSION"), &self.config.ai.command, &self.root.to_string_lossy(), &home);
                self.ask_ai("", &duet_core::ai::report_prompt(&facts));
                if self.focus == Focus::Ai {
                    self.notify("Add what went wrong, then Enter: the AI drafts the issue and asks before posting", NoticeKind::Info);
                }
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
            "ai.closeAgent" => {
                if let Some(id) = self.ai.sessions.get(self.ai.active).map(|s| s.id) {
                    self.close_worktree_tab(id);
                }
            }
            "ai.mergeAgent" => self.merge_command(ctx),
            "ai.copySelection" => match self.ai.selection_text() {
                Some(t) => ctx.copy_text(t),
                None => self.notify("Nothing selected: drag in the AI pane to select", NoticeKind::Info),
            },
            "ai.sendContext" => self.send_context(None),
            "ai.explain" => self.send_context(Some("Explain what this code does and anything surprising about it.")),
            "ai.fix" => self.send_context(Some("Find bugs in this code and fix them. Keep the change minimal and explain it.")),
            "ai.tests" => self.send_context(Some("Write tests for this code next to the existing tests, then run them.")),
            "ai.fixTerminalError" => match self.ai.terminal_error() {
                Some((tab, run, err)) => {
                    let (typed, pasted) = duet_core::ai::format_terminal_error(&err, &self.root, &tab, run.as_deref());
                    self.ask_ai(&typed, &pasted);
                }
                None => self.notify("No terminal errors right now", NoticeKind::Info),
            },
            other if self.lsp_command(other, self.caret_rect) => {}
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
            "edit.copy" => {
                let text = editor_view::copy_text(t);
                if text.is_empty() {
                    return;
                }
                let what = if t.selections.iter().all(|s| s.is_empty()) { "line".to_string() } else { format!("{} chars", text.chars().count()) };
                ctx.copy_text(text);
                self.notify(format!("Copied {what}"), NoticeKind::Info);
            }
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

    /// "Ask the AI" actions with a ready-made prompt (fix these problems, review these changes):
    /// typed into the agent's prompt, left for you to submit, as Ctrl+L.
    fn ask_ai(&mut self, typed: &str, pasted: &str) {
        self.ai_visible = true;
        if self.ai.send_to_agent(typed, Some(pasted), false) {
            self.modal = None;
            let ctx = self.ctx.clone();
            self.run("focus.ai", &ctx);
        } else {
            self.notify("AI terminal is not running", NoticeKind::Warn);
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
        self.save_before_ai();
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
        // Format on save: the save follows the server's edits.
        if self.config.editor.format_on_save && self.start_format(true, true) {
            return;
        }
        // Our own write: the watcher's event finds the same hash and does nothing.
        self.save_asking(id);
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

    fn confirm(&mut self, action: ConfirmAction, ctx: &egui::Context) {
        self.modal = None;
        match action {
            ConfirmAction::SaveClose(id) => {
                if self.save_asking(id) {
                    self.buffers.close(id);
                }
            }
            ConfirmAction::ForceSave(id) => {
                let rel = self.buffers.by_id(id).map(|b| b.rel_path.clone()).unwrap_or_default();
                match self.save_buffer(id, true) {
                    Ok(()) => self.notify(format!("Saved {rel}"), NoticeKind::Info),
                    Err(e) => self.notify(format!("Save failed: {e}"), NoticeKind::Error),
                }
            }
            ConfirmAction::Delete(p) => self.do_delete(&p),
            ConfirmAction::Move(from, to) => self.do_move(&from, &to),
            ConfirmAction::CompareDisk(id) => {
                self.buffers.activate(id);
                self.compare_disk();
            }
            ConfirmAction::DiscardClose(id) => self.buffers.close(id),
            ConfirmAction::SaveAllLeave(how) => {
                if self.save_all_buffers() {
                    self.leave_now(how, ctx);
                }
            }
            ConfirmAction::Leave(how) => self.leave_now(how, ctx),
            ConfirmAction::Cancel => {}
            a @ (ConfirmAction::WorktreeMerge(_)
            | ConfirmAction::WorktreeRemove(_)
            | ConfirmAction::WorktreeKeep(_)
            | ConfirmAction::MergedRemove(..)
            | ConfirmAction::MergedKeep(..)) => self.worktree_confirm(a, ctx),
            ConfirmAction::Publish(b) => self.publish(b),
            ConfirmAction::ForceDeleteBranch(b) => self.force_delete_branch(b),
            ConfirmAction::SearchReplaceAll => self.search_replace_all(),
            ConfirmAction::StageAllCommit => self.finish_commit(true),
            ConfirmAction::DiscardAll => self.discard_all(),
            ConfirmAction::DiscardFile(p, untracked) => self.discard_file(p, untracked),
            ConfirmAction::DeleteBranch(name) => self.delete_branch(name),
            ConfirmAction::SwitchBranch(name, create, save) => {
                if !save || self.save_all_buffers() {
                    self.switch_branch(name, create);
                }
            }
        }
    }


    fn switch_root(&mut self, root: PathBuf, ctx: &egui::Context) {
        self.fs = duet_core::pfs::local();
        self.remote = None;
        self.lost = None;
        self.tree = TreeModel::new(self.fs.clone(), &root, self.config.tree.show_ignored);
        self.buffers = BufferStore::new(self.fs.clone(), &root);
        self.watcher = FileWatcher::start(&self.fs, &root, ctx.clone()).ok();
        self.forget_file_list();
        self.ai.shutdown();
        let repo = duet_core::git::GitRepo::discover(&self.fs, &root);
        self.ai = AiPane::new(self.fs.clone(), root.clone(), repo.clone(), self.config.ai.clone(), ctx.clone());
        let old = self.root.clone();
        self.rv.save_now(&old);
        self.rv = review::ReviewState::new(self.fs.clone(), &root, repo.clone());
        self.git = git::GitState::new(&self.fs, &root, repo, ctx, self.config.git.scan_depth, self.config.git.detect_submodules);
        self.lsp.mgr.shutdown();
        self.lsp = lsp::LspState::new(&self.fs, &root, &self.config, ctx);
        self.root = root;
        duet_core::state::record_recent(None, &self.root);
        self.focus = if self.config.ai.start_hidden { Focus::Tree } else { Focus::Ai };
        self.restore_recovery();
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
                    if self.focus == Focus::Search && search::panel_owns(*key, *modifiers) {
                        rest.push(ev);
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
            let sel = self.tree.selected.clone();
            let row = sel.as_ref().and_then(|p| self.tree.rows().iter().find(|r| &r.entry.path == p).cloned());
            // Shift+Alt+R, as in VS Code's explorer: show the selected row in the file manager.
            if *key == Key::R && modifiers.alt && modifiers.shift && !modifiers.command {
                if self.fs.is_local() {
                    reveal_in_os(row.as_ref().map_or(&self.root, |r| &r.entry.path));
                } else {
                    self.notify("These files are on the server, not on this Mac", NoticeKind::Info);
                }
                continue;
            }
            // Cmd+Backspace deletes on a Mac (its Delete key is Backspace), as in Finder.
            if *key == Key::Backspace && modifiers.mac_cmd && !modifiers.shift && !modifiers.alt {
                if let Some(r) = &row {
                    self.tree_delete(r.entry.path.clone());
                }
                continue;
            }
            if modifiers.ctrl || modifiers.command || modifiers.alt {
                continue;
            }
            let row_path = row.as_ref().map(|r| r.entry.path.clone());
            match key {
                Key::A => {
                    self.tree_new(row_path, modifiers.shift);
                    return;
                }
                _ if modifiers.shift => {}
                Key::R | Key::F2 => {
                    if let Some(p) = row_path {
                        self.tree_rename(p);
                    }
                    return;
                }
                Key::Delete => {
                    if let Some(p) = row_path {
                        self.tree_delete(p);
                    }
                    return;
                }
                Key::Escape => self.focus = Focus::Editor,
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
                            self.open_row(&r.entry.path, *key == Key::Enter);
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
        self.preview_fs_changes(&paths);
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
                    let rel = self.buffers.by_path(p).map(|b| b.rel_path.clone()).unwrap_or_default();
                    self.notify(format!("{rel} changed on disk; you have unsaved edits"), NoticeKind::Warn);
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

    fn tree_rows(&mut self, ui: &mut egui::Ui) {
        let focused = self.focus == Focus::Tree;
        let row_h = crate::style::ROW_H;
        let style = self.config.tree.icons;
        let selected = self.tree.selected.clone();
        let rows = self.tree.rows().to_vec();
        let editing = self.rv.turns.editing();
        let mut clicked: Option<(usize, bool)> = None;
        let mut menu: Option<(Option<PathBuf>, egui::Pos2)> = None;
        // Drag and drop: the folder a drop at the pointer would go into.
        let dragging = self.tree_drag.clone();
        let pointer = ui.ctx().pointer_latest_pos();
        let mut drop_dir: Option<PathBuf> = None;
        let area = ui.available_rect_before_wrap();
        // Below the rows: the project root (right-click menu, drop target). Registered before
        // the rows so they sit on top of it and get their own clicks.
        let rest = ui.interact(area, ui.scope_id().with("tree-empty"), Sense::click());
        egui::ScrollArea::vertical().auto_shrink([false, false]).show_rows(ui, row_h, rows.len(), |ui, range| {
            for i in range {
                let r = &rows[i];
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click_and_drag());
                let is_sel = selected.as_ref() == Some(&r.entry.path);
                if resp.drag_started() {
                    self.tree_drag = Some(r.entry.path.clone());
                }
                if let (Some(from), Some(pt)) = (&dragging, pointer)
                    && rect.contains(pt)
                {
                    let dir = if r.entry.is_dir { r.entry.path.clone() } else { r.entry.path.parent().map_or(self.root.clone(), Path::to_path_buf) };
                    if dir != *from && !dir.starts_with(from) && Some(dir.as_path()) != from.parent() {
                        drop_dir = Some(dir);
                    }
                }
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
                if drop_dir.as_ref().is_some_and(|d| *d == r.entry.path || (!r.entry.is_dir && r.entry.path.parent() == Some(d.as_path()))) {
                    ui.painter().rect_stroke(rect, 2.0, egui::Stroke::new(1.0, c(col::ACCENT)), egui::StrokeKind::Inside);
                }
                if resp.clicked() {
                    clicked = Some((i, false));
                }
                if resp.double_clicked() {
                    clicked = Some((i, true));
                }
                if resp.secondary_clicked() {
                    menu = Some((Some(r.entry.path.clone()), resp.interact_pointer_pos().unwrap_or(rect.left_bottom())));
                }
            }
        });
        if rest.secondary_clicked() && menu.is_none() {
            menu = Some((None, rest.interact_pointer_pos().unwrap_or(area.center())));
        }
        // Files dragged in from outside: where a drop goes (see drop.rs).
        if self.files_hovering(ui.ctx()) {
            let dest = self.drop_target();
            let p = ui.painter();
            p.rect_filled(area, 0.0, c(col::ACCENT).gamma_multiply(0.08));
            p.rect_stroke(area.shrink(1.0), 4.0, egui::Stroke::new(1.5, c(col::ACCENT)), egui::StrokeKind::Inside);
            let text = format!("Drop to copy into {}", self.rel_or_top(&dest));
            let hint = "Select another folder in the tree to drop there";
            let at = pos2(area.center().x, area.bottom() - 40.0);
            let g = p.layout(text, FontId::proportional(13.0), c(col::TEXT), area.width() - 24.0);
            let box_ = egui::Rect::from_center_size(at, vec2(g.size().x + 20.0, g.size().y + 30.0)).intersect(area.shrink(6.0));
            p.rect_filled(box_, 6.0, c(col::RAISED_BG));
            p.rect_stroke(box_, 6.0, egui::Stroke::new(1.0, c(col::ACCENT)), egui::StrokeKind::Inside);
            p.galley(pos2(box_.center().x - g.size().x / 2.0, box_.top() + 6.0), g, c(col::TEXT));
            p.text(pos2(box_.center().x, box_.bottom() - 7.0), Align2::CENTER_BOTTOM, hint, FontId::proportional(11.0), c(col::DIM));
            ui.ctx().request_repaint();
        }
        if let (Some(from), Some(pt)) = (&dragging, pointer)
            && drop_dir.is_none()
            && area.contains(pt)
        {
            let over_row = self.tree_drag_over_row(&rows, area, pt, row_h);
            if !over_row && from.parent() != Some(self.root.as_path()) {
                drop_dir = Some(self.root.clone());
            }
        }
        if dragging.is_some() && !ui.input(|i| i.pointer.any_down()) {
            let from = self.tree_drag.take();
            if let (Some(from), Some(dir)) = (from, drop_dir) {
                self.tree_move(from, dir);
            }
        } else if dragging.is_some() {
            ui.ctx().set_cursor_icon(if drop_dir.is_some() { egui::CursorIcon::Grabbing } else { egui::CursorIcon::NoDrop });
        }
        if let Some((row, at)) = menu {
            self.focus = Focus::Tree;
            if let Some(p) = &row {
                self.tree.select(Some(p.clone()));
            }
            self.open_tree_menu(row, at);
        }
        if let Some((i, double)) = clicked {
            let r = rows[i].clone();
            self.tree.select(Some(r.entry.path.clone()));
            if r.entry.is_dir {
                self.focus = Focus::Tree;
                self.tree.toggle(&r.entry.path);
            } else if double {
                // A double-click moves to the editor.
                self.focus = Focus::Editor;
            } else {
                // A click opens the file and keeps focus here (the keys still work on the tree).
                self.open_row(&r.entry.path, false);
            }
        }
    }

    /// Whether the pointer is over a row (rather than the empty space below them).
    fn tree_drag_over_row(&self, rows: &[duet_core::tree::TreeRow], area: egui::Rect, pt: egui::Pos2, row_h: f32) -> bool {
        // The rows start at the top of the area; scrolled lists fill it.
        let shown = (rows.len() as f32 * row_h).min(area.height());
        pt.y < area.top() + shown
    }

    /// Open a tree row's file: one with unreviewed AI changes that isn't open yet goes straight
    /// to its first change. Focus goes to the editor or stays in the tree.
    fn open_row(&mut self, path: &Path, focus_editor: bool) {
        let fresh_review = self.rv.review.has(path) && self.buffers.by_path(path).is_none();
        if !(fresh_review && self.open_at_first_ai_change(path, false)) {
            self.open_file(path);
        }
        self.focus = if focus_editor { Focus::Editor } else { Focus::Tree };
    }

    fn editor_area(&mut self, ui: &mut egui::Ui, events: &[Event]) {
        // Source Control shows the selected file's diff here, in place of the editor.
        if self.scm_diff_shown() {
            self.scm_diff_view(ui);
            return;
        }
        if self.buffers.list().is_empty() {
            self.welcome(ui);
            return;
        }
        self.tabs(ui);
        self.breadcrumbs(ui);
        let focused = self.focus == Focus::Editor && self.modal.is_none();
        self.preview_gc();
        if self.preview_area(ui, focused) {
            return;
        }
        if let Some(b) = self.buffers.active()
            && b.conflict
        {
            Frame::new().fill(c(col::WARN_BAR_BG)).inner_margin(Margin::symmetric(10, 4)).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("⚠ Changed on disk").color(c(col::WARN)));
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
        if let Some(b) = self.buffers.active()
            && b.deleted
            && !b.conflict
        {
            let key = self.keymap.shortcut_for("file.save").unwrap_or_default();
            Frame::new().fill(c(col::WARN_BAR_BG)).inner_margin(Margin::symmetric(10, 4)).show(ui, |ui| {
                ui.label(RichText::new(format!("⚠ Not on disk. {key} creates it.")).color(c(col::WARN)));
            });
        }
        self.find_bar(ui);
        self.conflict_bar(ui);
        self.review_bar(ui);
        let cfg = self.config.editor.clone();
        let mut decor = self.decorations();
        self.editing_decorations(&mut decor);
        self.git_decorations(&mut decor);
        self.lsp_decorations(&mut decor);
        let reveal = std::mem::take(&mut self.rv.reveal);
        let wrap = self.ed.wrap;
        let def_click = self.buffers.active().is_some_and(|b| self.lsp.mgr.has_server(&b.path));
        let side = self.side_preview(ui);
        let Some(b) = self.buffers.active_mut() else { return };
        let view = self.ed.views.entry(b.id).or_default();
        let out = match side {
            Some(r) => ui.scope_builder(egui::UiBuilder::new().max_rect(r), |ui| EditorView { cfg: &cfg, focused, decor: &decor, reveal, wrap, def_click }.show(ui, b, view, events)).inner,
            None => EditorView { cfg: &cfg, focused, decor: &decor, reveal, wrap, def_click }.show(ui, b, view, events),
        };
        self.caret_rect = out.caret;
        self.lsp_hover_dwell(out.hover, ui.ctx());
        if out.definition.is_some() {
            self.focus = Focus::Editor;
            self.run("lsp.definition", &ui.ctx().clone());
        }
        if let Some(text) = out.copy {
            ui.ctx().copy_text(text);
        }
        if out.clicked {
            self.focus = Focus::Editor;
        }
        if let Some(at) = out.context_menu {
            self.open_editor_menu(at);
        }
        match out.gutter_peek {
            Some((line, true)) => self.peek_ai_at(line),
            Some((line, false)) => {
                self.caret_to_line(line);
                self.peek_hunk();
            }
            None => {}
        }
    }

    fn ai_panel(&mut self, ui: &mut egui::Ui, events: &[Event]) {
        let focused = self.focus == Focus::Ai && self.modal.is_none();
        self.review_strip(ui);
        let turns = &mut self.rv.turns;
        let out = self.ai.show(ui, focused, events, &mut |prompt| turns.begin(&prompt));
        if out.clicked {
            // Entering the AI pane saves your edits so the AI sees them.
            if self.focus != Focus::Ai {
                self.save_before_ai();
            }
            self.focus = Focus::Ai;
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
            if self.fs.is_file(&path) {
                self.record_jump();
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
        if let Some(id) = out.close_worktree {
            self.close_worktree_tab(id);
        }
        if let Some(name) = out.question {
            self.pending_question = Some(name);
        }
        if let Some(id) = out.run_command {
            self.run(id, ui.ctx());
        }
    }

    fn modal_ui(&mut self, ctx: &egui::Context) {
        if let Some(Modal::Menu { at, items, selected }) = &mut self.modal {
            let (close, chosen) = Self::menu_ui(ctx, *at, items, selected);
            if close {
                self.modal = None;
            }
            if let Some(a) = chosen {
                self.run_menu(a, ctx);
            }
            return;
        }
        if matches!(self.modal, Some(Modal::Merge(_))) {
            let Some(Modal::Merge(mut v)) = self.modal.take() else { return };
            if self.merge_ui(ctx, &mut v) && self.modal.is_none() {
                self.modal = Some(Modal::Merge(v));
            }
            return;
        }
        let Some(mut modal) = self.modal.take() else { return };
        let mut close = false;
        let mut run_cmd: Option<String> = None;
        let mut open: Option<PathBuf> = None;
        let mut confirm: Option<ConfirmAction> = None;
        let mut picker_mode: Option<(char, String)> = None;
        let esc = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
        let up = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowUp));
        let down = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowDown));
        let enter = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
        if esc {
            close = true;
        }
        let file_list = if matches!(modal, Modal::Picker { .. }) { self.file_list() } else { None };
        let width = 600.0f32.min(ctx.content_rect().width() - 40.0);
        egui::Area::new(egui::Id::unique("duet-modal")).order(egui::Order::Foreground).anchor(Align2::CENTER_TOP, vec2(0.0, crate::style::TITLE_H + 12.0)).show(ctx, |ui| {
            Frame::popup(ui.style()).fill(c(col::RAISED_BG)).stroke(Stroke::new(1.0, c(col::BORDER))).corner_radius(crate::style::RADIUS_POPUP).inner_margin(Margin::same(10)).show(ui, |ui| {
                ui.set_width(width);
                match &mut modal {
                    Modal::Picker { query, selected, results, for_query } => {
                        let r = ui.add(egui::TextEdit::singleline(query).hint_text("File name · @symbol · :line · #project symbol").desired_width(f32::INFINITY));
                        r.request_focus();
                        // copane's modes: @ symbols in this file, : go to line, # project symbols.
                        if let Some(c) = query.chars().next().filter(|c| matches!(c, '@' | ':' | '#')) {
                            picker_mode = Some((c, query[1..].to_string()));
                        } else {
                            match &file_list {
                                None => {
                                    ui.label(RichText::new("Indexing…").color(c(col::DIM)));
                                    ui.ctx().request_repaint_after(Duration::from_millis(50));
                                }
                                Some(list) => {
                                    if for_query.as_deref() != Some(query.as_str()) {
                                        if query.is_empty() {
                                            // Recently opened files first (not the current one), then the rest.
                                            let active = self.buffers.active().map(|b| b.path.clone());
                                            let index: std::collections::HashMap<&str, usize> = list.files.iter().enumerate().map(|(i, f)| (f.as_str(), i)).collect();
                                            let recent: Vec<usize> = self
                                                .buffers
                                                .recent()
                                                .iter()
                                                .filter(|p| Some(*p) != active.as_ref())
                                                .filter_map(|p| p.strip_prefix(&self.root).ok())
                                                .filter_map(|r| index.get(r.to_string_lossy().replace('\\', "/").as_str()).copied())
                                                .collect();
                                            let rest = (0..list.files.len()).filter(|i| !recent.contains(i));
                                            *results = recent.iter().copied().chain(rest).take(200).map(|index| FuzzyMatch { index, score: 0.0, positions: vec![] }).collect();
                                            self.picker_recent = recent.len();
                                        } else {
                                            *results = fuzzy_filter(query, &list.files, 200);
                                            self.picker_recent = 0;
                                        }
                                        *for_query = Some(query.clone());
                                        *selected = 0;
                                    }
                                    let n_recent = self.picker_recent;
                                    step(selected, results.len(), up, down);
                                    list_rows(ui, results.len(), *selected, |i| {
                                        let m = &results[i];
                                        let path = &list.files[m.index];
                                        (highlighted(path, &m.positions), if i < n_recent { "recent".to_string() } else { String::new() })
                                    })
                                    .inspect(|&i| {
                                        *selected = i;
                                        open = Some(self.root.join(&list.files[results[i].index]));
                                    });
                                    if enter && let Some(m) = results.get(*selected) {
                                        open = Some(self.root.join(&list.files[m.index]));
                                    }
                                    let shown = if query.is_empty() { list.files.len() } else { results.len() };
                                    let trunc = if list.truncated { " (index truncated)" } else { "" };
                                    ui.label(RichText::new(format!("{shown} of {} files{trunc}   @ symbols · : line · # project symbols", list.files.len())).size(11.5).color(c(col::DIM)));
                                }
                            }
                        }
                    }
                    Modal::Palette { query, selected } => {
                        let r = ui.add(egui::TextEdit::singleline(query).hint_text("Type a command").font(FontId::proportional(14.5)).margin(Margin::symmetric(10, 7)).desired_width(f32::INFINITY));
                        r.request_focus();
                        ui.add_space(4.0);
                        // "Category: title", the AI loop first and quit last; recent commands lead.
                        let labels: Vec<String> = commands::COMMANDS
                            .iter()
                            .map(|(id, t)| {
                                let (cat, title) = chrome::command_label(id, t);
                                let mut ch = title.chars();
                                let title: String = ch.next().map(|f| f.to_uppercase().chain(ch).collect()).unwrap_or_default();
                                if cat.is_empty() { title } else { format!("{cat}: {title}") }
                            })
                            .collect();
                        let ordered: Vec<(usize, Vec<usize>)> = if query.is_empty() {
                            let mut idx: Vec<usize> = (0..labels.len()).collect();
                            idx.sort_by_key(|&i| {
                                let id = commands::COMMANDS[i].0;
                                let recent = self.recent_cmds.iter().position(|r| *r == id).unwrap_or(usize::MAX);
                                (recent, chrome::category_rank(chrome::command_label(id, commands::COMMANDS[i].1).0), i)
                            });
                            idx.into_iter().map(|i| (i, vec![])).collect()
                        } else {
                            let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
                            let mut m: Vec<(usize, Vec<usize>)> = fuzzy_filter(query, &refs, 300).into_iter().map(|m| (m.index, m.positions)).collect();
                            // Destructive commands never lead a search (stable: the rest keep their score order).
                            m.sort_by_key(|(i, _)| chrome::is_destructive(commands::COMMANDS[*i].0));
                            m
                        };
                        step(selected, ordered.len(), up, down);
                        let km = &self.keymap;
                        list_rows(ui, ordered.len(), *selected, |i| {
                            let (ci, pos) = &ordered[i];
                            let (id, t) = commands::COMMANDS[*ci];
                            let cat_len = { let (cat, _) = chrome::command_label(id, t); if cat.is_empty() { 0 } else { cat.chars().count() + 2 } };
                            (palette_label(&labels[*ci], cat_len, pos), km.shortcut_for(id).unwrap_or_default())
                        })
                        .inspect(|&i| run_cmd = Some(commands::COMMANDS[ordered[i].0].0.to_string()));
                        if enter && let Some((i, _)) = ordered.get(*selected) {
                            run_cmd = Some(commands::COMMANDS[*i].0.to_string());
                        }
                        if ordered.is_empty() {
                            ui.label(RichText::new("No matching command").color(c(col::DIM)));
                        }
                    }
                    Modal::GotoLine { text } => {
                        let r = ui.add(egui::TextEdit::singleline(text).hint_text("Go to line[:column]").desired_width(f32::INFINITY));
                        r.request_focus();
                        if enter {
                            let mut it = text.split([':', ',']).map(|s| s.trim().parse::<usize>().ok());
                            if let Some(Some(line)) = it.next() {
                                let colx = it.next().flatten().unwrap_or(1);
                                self.record_jump();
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
                    Modal::History { title, path, entries, selected, diff } => self.history_ui(ui, title, path, entries, selected, diff, up, down, enter),
                    Modal::Locations { title, query, selected, rows } => {
                        if self.locations_ui(ui, title, query, selected, rows, up, down, enter) {
                            close = true;
                        }
                    }
                    Modal::WsSymbols { query, sent, selected, rows } => {
                        if self.ws_symbols_ui(ui, query, sent, selected, rows, up, down, enter) {
                            close = true;
                        }
                    }
                    Modal::Actions { path, actions, selected, ask_ai } => {
                        if self.actions_ui(ui, path, actions, *ask_ai, selected, up, down, enter) {
                            close = true;
                        }
                    }
                    Modal::Menu { .. } => {}
                    Modal::Prompt { title, label, text, action, error, fresh } => {
                        if *fresh {
                            // The key that opened it (a, r) is not part of the name.
                            ui.input_mut(|i| i.events.retain(|e| !matches!(e, Event::Text(_))));
                        }
                        if self.prompt_ui(ui, title, label, text, action, error, fresh, enter) {
                            close = true;
                        }
                    }
                    Modal::Help => {
                        ui.set_width((ctx.content_rect().width() - 80.0).min(1100.0));
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Keyboard shortcuts").strong().size(15.0));
                            ui.label(RichText::new("Esc to close").size(11.5).color(c(col::DIM)));
                        });
                        ui.add_space(6.0);
                        self.help_ui(ui);
                        if enter {
                            close = true;
                        }
                    }
                    Modal::Info { text } => {
                        ui.label(RichText::new(text.as_str()).font(egui::FontId::monospace(12.5)));
                        if enter {
                            close = true;
                        }
                    }
                    Modal::Rename { text, path, at } => {
                        if self.rename_ui(ui, text, path, *at, enter) {
                            close = true;
                        }
                    }
                    Modal::Branches { query, selected, list, delete } => {
                        if self.branches_ui(ui, query, selected, list, *delete, up, down, enter) {
                            close = true;
                        }
                    }
                    Modal::Turns(v) => {
                        if self.turns_ui(ui, v, up, down, enter) {
                            close = true;
                        }
                    }
                    Modal::Merge(_) => {}
                    Modal::Confirm { title, body, options } => {
                        ui.label(RichText::new(title.as_str()).strong().size(15.0));
                        ui.label(RichText::new(body.as_str()).color(c(col::DIM)));
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            for (i, (label, action)) in options.iter().enumerate() {
                                let b = egui::Button::new(label.as_str()).fill(if i == 0 { c(col::ACCENT_DIM) } else { c(col::SEGMENT_BG) });
                                // "Remove worktree (r)": its letter picks it.
                                let letter = label.strip_suffix(')').and_then(|l| l.rsplit_once('(')).map(|(_, k)| k).filter(|k| k.len() == 1).and_then(Key::from_name);
                                let by_key = letter.is_some_and(|k| ui.input_mut(|inp| inp.consume_key(Modifiers::NONE, k)));
                                if ui.add(b).clicked() || (i == 0 && enter) || by_key {
                                    confirm = Some(action.clone());
                                }
                            }
                        });
                    }
                }
            });
        });
        if let Some((mode, rest)) = picker_mode {
            self.modal = None;
            match mode {
                ':' => {
                    if self.buffers.active().is_some() {
                        self.modal = Some(Modal::GotoLine { text: rest });
                    }
                }
                '@' => {
                    self.run("file.symbolInFile", ctx);
                    if let Some(Modal::Locations { query, .. }) = &mut self.modal {
                        *query = rest;
                    }
                }
                _ => {
                    self.run("file.symbolInProject", ctx);
                    if let Some(Modal::WsSymbols { query, .. }) = &mut self.modal {
                        *query = rest;
                    }
                }
            }
            return;
        }
        if let Some(p) = open {
            if matches!(modal, Modal::Picker { .. }) {
                self.record_jump();
            }
            self.open_file(&p);
            close = true;
        }
        if let Some(a) = confirm {
            self.confirm(a, ctx);
            return;
        }
        if let Some(id) = run_cmd {
            if matches!(modal, Modal::Palette { .. })
                && let Some((cid, _)) = commands::COMMANDS.iter().find(|(c, _)| *c == id)
            {
                self.recent_cmds.retain(|r| r != cid);
                self.recent_cmds.insert(0, cid);
                self.recent_cmds.truncate(6);
            }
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
    let row_h = 28.0;
    egui::ScrollArea::vertical().max_height(440.0).auto_shrink([false, true]).show_rows(ui, row_h, len, |ui, range| {
        for i in range {
            let (job, hint) = row(i);
            let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
            if i == selected {
                ui.painter().rect_filled(rect, crate::style::RADIUS_CHIP, c(col::SELECTION_BG));
                resp.scroll_to_me(None);
            } else if resp.hovered() {
                ui.painter().rect_filled(rect, 3.0, c(col::CURRENT_LINE_BG));
            }
            let galley = ui.painter().layout_job(job);
            ui.painter().galley(pos2(rect.left() + 8.0, rect.center().y - galley.size().y / 2.0), galley, c(col::TEXT));
            if !hint.is_empty() {
                crate::style::keycaps(ui.painter(), rect.right() - 8.0, rect.center().y, &hint);
            }
            if resp.clicked() {
                clicked = Some(i);
            }
        }
    });
    clicked
}

/// A palette row: the "Category: " prefix dim, matched chars in the accent colour.
fn palette_label(text: &str, cat_len: usize, positions: &[usize]) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    for (i, ch) in text.chars().enumerate() {
        let color = if positions.contains(&i) {
            c(col::ACCENT)
        } else if i < cat_len {
            c(col::DIM)
        } else {
            c(col::TEXT)
        };
        job.append(&ch.to_string(), 0.0, egui::TextFormat { font_id: FontId::proportional(13.5), color, ..Default::default() });
    }
    job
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

/// What a project's saved state (review, unsaved-work backups) is filed under: the folder, or
/// for a server's folder `ssh://host/path`, so it can't mix with a local folder of that name.
pub fn state_key(fs: &Fs, root: &Path) -> PathBuf {
    match fs.host() {
        Some(h) => PathBuf::from(format!("ssh://{h}{}", root.display())),
        None => root.to_path_buf(),
    }
}

/// A project folder for people: `~/src/app`, or `host:/srv/app` on a server.
pub fn project_label(fs: &Fs, root: &Path) -> String {
    match fs.host() {
        Some(h) => format!("{h}:{}", root.display()),
        None => crate::short_root(root),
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

impl CopaneApp {
    /// Open Recent Folder: the welcome page over everything; picking a folder switches to it.
    fn recent_page_ui(&mut self, ctx: &egui::Context) {
        let Some(mut page) = self.recent_page.take() else { return };
        let keys = self.modal.is_none() && !self.input_blocked;
        let mut act = None;
        egui::Area::new(egui::Id::unique("duet-recent-page")).order(egui::Order::Foreground).fixed_pos(egui::Pos2::ZERO).show(ctx, |ui| {
            let r = ctx.content_rect();
            ui.set_min_size(r.size());
            ui.scope_builder(egui::UiBuilder::new().max_rect(r), |ui| {
                act = page.ui(ui, env!("CARGO_PKG_VERSION"), keys);
            });
        });
        match act {
            Some(crate::welcome::WelcomeAction::Open(p)) if self.recent_new_tab => self.project_req = Some(ProjectReq::Open(p)),
            Some(crate::welcome::WelcomeAction::Open(p)) => self.leave(Leave::Folder(p), ctx),
            Some(crate::welcome::WelcomeAction::OpenRemote) => self.project_req = Some(ProjectReq::OpenRemote),
            Some(crate::welcome::WelcomeAction::OpenRemoteAt { host, root }) => self.project_req = Some(ProjectReq::OpenRemoteAt(host, root)),
            Some(crate::welcome::WelcomeAction::Quit) => {}
            None => self.recent_page = Some(page),
        }
    }
}

impl eframe::App for CopaneApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        // Closing the window with unsaved files asks first.
        if ctx.input(|i| i.viewport().close_requested()) && !self.allow_close && self.buffers.has_dirty() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.leave(Leave::Quit, &ctx);
        }
        self.link_tick(&ctx);
        self.drop_tick(&ctx);
        self.handle_fs_changes();
        self.review_tick(&ctx);
        self.syntax_tick();
        self.git_tick();
        self.lsp_tick();
        self.format_tick();
        if let Some(msg) = crate::updates::take_message() {
            self.notify(msg, NoticeKind::Info);
        }
        if ctx.input(|i| i.viewport().close_requested()) && (self.allow_close || !self.buffers.has_dirty()) {
            let root = self.root.clone();
            self.rv.save_now(&root);
            self.ai.shutdown();
            self.lsp.mgr.shutdown();
        }
        if let Some(n) = &self.notice
            && n.at.elapsed() > Duration::from_secs(if n.kind == NoticeKind::Info { 4 } else { 10 })
        {
            self.notice = None;
        }
        let title = match self.buffers.active() {
            Some(b) => format!("{}{} — {} — Duet", if b.maybe_dirty() && b.dirty() { "● " } else { "" }, b.name, project_label(&self.fs, &self.root)),
            None => format!("{} — Duet", project_label(&self.fs, &self.root)),
        };
        if title != self.title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title = title;
        }

        // Before anything is drawn: keys typed in a pane must not press a button or project tab.
        if self.modal.is_none() && !self.input_blocked {
            crate::keys::drop_widget_focus(&ctx);
        }
        let events = if self.modal.is_none() && self.recent_page.is_none() && !self.input_blocked { self.route_keys(&ctx) } else { vec![] };
        if self.focus == Focus::Tree && self.modal.is_none() {
            self.tree_keys(&events);
        }
        let (editor_events, ai_events) = match self.focus {
            Focus::Editor => {
                let ev = self.lsp_keys(events);
                let ev = self.peek_keys(ev, &ctx);
                (self.git_peek_keys(ev, &ctx), vec![])
            }
            Focus::Ai => (vec![], events),
            Focus::Tree | Focus::Find | Focus::Scm | Focus::Search => (vec![], vec![]),
        };

        let chrome = Frame::new().fill(c(col::CHROME_BG));
        egui::Panel::top("titlebar").exact_size(crate::style::TITLE_H).frame(chrome).show(ui, |ui| self.title_bar(ui));
        egui::Panel::bottom("status").exact_size(crate::style::STATUS_H).frame(chrome).show(ui, |ui| self.status_bar(ui));
        if self.maximized.is_none() {
            egui::Panel::left("rail").exact_size(crate::style::RAIL_W).resizable(false).frame(chrome).show(ui, |ui| self.rail(ui));
        }

        let show_tree = self.tree_visible && self.maximized.is_none();
        let show_ai = self.ai_visible && self.maximized != Some(Focus::Editor);
        // editor.startHidden (as copane): no editor while no file is open; the AI pane takes its
        // room and the editor shows when a file opens.
        // A Source Control diff is content too: it shows there.
        let empty_hidden = show_ai && self.config.editor.start_hidden && self.buffers.list().is_empty() && !self.scm_diff_shown();
        let show_editor = self.maximized != Some(Focus::Ai) && !empty_hidden;
        if empty_hidden && self.focus == Focus::Editor && self.modal.is_none() {
            // The hidden editor can't hold the keyboard: the AI takes it.
            self.focus = Focus::Ai;
        }
        let panel = Frame::new().fill(c(col::PANEL_BG));
        let mut tree_w = None;
        let mut ai_w = None;
        if show_tree {
            let w = self.layout.tree_width.unwrap_or(260.0);
            let r = egui::Panel::left("tree").resizable(true).default_size(w).size_range(180.0..=600.0).frame(panel).show(ui, |ui| self.sidebar(ui));
            tree_w = Some(r.response.rect.width());
        }
        if show_ai {
            let w = ui.available_width();
            // Full width uses its own id: a panel remembers its size, and the normal one must come
            // back at its own width when the editor shows again.
            let p = egui::Panel::right(if show_editor { "ai" } else { "ai-full" }).resizable(show_editor).frame(panel);
            let p = if show_editor { p.default_size(self.layout.ai_width.unwrap_or(w * 0.42)) } else { p.exact_size(w) };
            let r = p.show(ui, |ui| self.ai_panel(ui, &ai_events));
            if show_editor {
                ai_w = Some(r.response.rect.width());
            }
        }
        self.note_widths(&ctx, tree_w, ai_w);
        if show_editor {
            egui::CentralPanel::default().frame(Frame::new().fill(c(col::BG))).show(ui, |ui| self.editor_area(ui, &editor_events));
        }
        // Typing may open completion or signature help.
        if self.focus == Focus::Editor && self.modal.is_none() {
            let typed: String = editor_events.iter().filter_map(|e| if let Event::Text(t) = e { Some(t.as_str()) } else { None }).collect();
            if !typed.is_empty() {
                self.lsp_typed(&typed);
            }
        }
        if self.modal.is_none() && show_editor {
            let caret = self.caret_rect;
            self.lsp_popups(&ctx, caret);
        }
        if self.modal.is_none()
            && self.recent_page.is_none()
            && let Some(name) = self.pending_question.take()
            && self.focus != Focus::Ai
        {
            self.ai_visible = true;
            self.focus = Focus::Ai;
            self.notify(format!("{name} is asking a question in the AI pane"), NoticeKind::Info);
        }
        self.toasts(&ctx);
        self.recent_page_ui(&ctx);
        self.modal_ui(&ctx);
    }
}
