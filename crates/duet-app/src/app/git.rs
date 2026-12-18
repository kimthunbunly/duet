//! Git in the app (copane's `files/gitStatus.ts`, `git/SourceControlPanel.tsx`, `hunkActions.ts`,
//! `blame.ts`, `InlineBlame.tsx`, `BlameColumn.tsx`, `HistoryModal.tsx`, `BranchPicker.tsx`).
//! Every git command runs on a thread; results come back as [`Msg`]s drained each frame.

use super::{ConfirmAction, CopaneApp, Focus, Modal, NoticeKind};
use crate::editor_view::{Decorations, Peek};
use crate::style::{self, c};
use duet_core::buffers::BufferId;
use duet_core::pfs::Fs;
use duet_core::diff::{Hunk, apply_hunk, hunk_at, hunks, revert_hunk};
use duet_core::git::{
    BlameLine, Branch, BranchInfo, GitRepo, HunkMode, LineChange, LogEntry, NOT_COMMITTED, StatusEntry, ago, describe_blame, diff_hunks, line_changes, mark_for, mark_rank,
};
use duet_core::theme::ui as col;
use egui::{Color32, Frame, Key, Margin, Modifiers, RichText, Sense, vec2};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

type Blame = Arc<Vec<Option<Arc<BlameLine>>>>;
type Changes = Arc<HashMap<usize, LineChange>>;
/// A deferred panel action: the panel borrows the app while it draws.
type Action = Option<Box<dyn FnOnce(&mut CopaneApp)>>;

/// One repository's status: its top folder, and (branch, entries) when git answered.
type RepoStatus = (PathBuf, Option<(Option<BranchInfo>, Vec<StatusEntry>)>);

pub enum Msg {
    /// The status of every repository.
    Status(Vec<RepoStatus>),
    /// The project's own repository, when it had none before (`git init` since opening), and
    /// the repositories found in the project's folders (git.scanDepth).
    Repos(Option<GitRepo>, Vec<PathBuf>),
    Base(PathBuf, Option<String>),
    Blame(PathBuf, u64, Blame),
    Diff { path: PathBuf, staged: bool, text: String },
    Done { result: Result<String, String> },
    Numstat(HashMap<(PathBuf, bool), (usize, usize)>),
    Published(String),
    NeedsUpstream(String),
    CommitMessage(Result<String, String>),
    Committed(Result<String, String>),
    Log { title: String, path: Option<PathBuf>, entries: Vec<LogEntry> },
    Show { title: String, text: String },
    Branches { list: Vec<Branch>, delete: bool },
    DeleteFailed { name: String, error: String, unmerged: bool },
    /// The history dialog's diff of the commit at this row.
    HistoryDiff(usize, String, String),
    /// HEAD's text of the files with unreviewed AI changes (None: not in HEAD).
    HeadTexts(Vec<(PathBuf, Option<String>)>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sidebar {
    Files,
    Search,
    Changes,
}

/// The source control panel's own state.
#[derive(Default)]
pub struct Panel {
    pub message: String,
    pub amend: bool,
    /// The file whose diff shows: (path, staged side).
    pub selected: Option<(PathBuf, bool)>,
    pub diff: Option<(PathBuf, bool, String)>,
    pub busy: Option<String>,
    /// Put the keyboard in the message box on the next frame.
    pub focus_message: bool,
    /// The keyboard is in the file list (not the message box) while the panel has focus.
    pub list_focus: bool,
    /// The selected file's diff fills the content area (copane's diff pane) in place of the editor.
    pub show_diff: bool,
}

pub struct GitState {
    /// The repository Source Control, branches and history act on (copane's `current()`).
    pub repo: Option<GitRepo>,
    /// Every repository of the project: the one it is in, then those in its folders.
    pub repos: Vec<GitRepo>,
    /// Per repository (by top folder): changed files and branch, for its tab and the picker.
    pub repo_info: HashMap<PathBuf, (usize, Option<BranchInfo>)>,
    root: PathBuf,
    /// The repository the project folder is in.
    main: Option<GitRepo>,
    scan: (u8, bool),
    last_scan: Option<Instant>,
    /// The history row whose diff is being fetched.
    history_wanted: Option<usize>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    ctx: egui::Context,
    pub branch: Option<BranchInfo>,
    pub entries: Vec<StatusEntry>,
    marks: HashMap<PathBuf, char>,
    dir_marks: HashMap<PathBuf, char>,
    numstat: HashMap<(PathBuf, bool), (usize, usize)>,
    status_inflight: bool,
    last_status: Instant,
    refresh_at: Option<Instant>,
    /// Index text per path (None: not in the index), refetched after each status.
    bases: HashMap<PathBuf, Option<Arc<String>>>,
    base_wanted: Option<PathBuf>,
    base_gen: u64,
    /// Line changes per buffer, by (text version, base generation).
    changes: HashMap<BufferId, (u64, u64, Changes)>,
    blames: HashMap<PathBuf, (u64, Blame)>,
    blame_wanted: Option<(PathBuf, u64, Instant)>,
    blame_inflight: bool,
    pub file_blame: bool,
    pub sidebar: Sidebar,
    pub panel: Panel,
    /// The git change peek (Alt+H).
    pub peek: Option<BufferId>,
    /// The project's files, and the machine git runs on.
    fs: Fs,
}

impl GitState {
    /// Git runs where `fs` is: on this machine, or on the server.
    /// `repo`: the project's repository, found by the caller (once, for everything).
    pub fn new(fs: &Fs, root: &Path, repo: Option<GitRepo>, ctx: &egui::Context, scan_depth: u8, submodules: bool) -> Self {
        let (tx, rx) = channel();
        let mut g = Self {
            repos: repo.iter().cloned().collect(),
            main: repo.clone(),
            repo_info: HashMap::new(),
            root: root.to_path_buf(),
            fs: fs.clone(),
            scan: (scan_depth, submodules),
            last_scan: None,
            history_wanted: None,
            repo,
            tx,
            rx,
            ctx: ctx.clone(),
            branch: None,
            entries: vec![],
            marks: HashMap::new(),
            dir_marks: HashMap::new(),
            numstat: HashMap::new(),
            status_inflight: false,
            last_status: Instant::now() - Duration::from_secs(60),
            refresh_at: Some(Instant::now()),
            bases: HashMap::new(),
            base_wanted: None,
            base_gen: 0,
            changes: HashMap::new(),
            blames: HashMap::new(),
            blame_wanted: None,
            blame_inflight: false,
            file_blame: false,
            sidebar: Sidebar::Files,
            panel: Panel::default(),
            peek: None,
        };
        g.rescan();
        g
    }

    /// Look for repositories in the project's folders (at most every 5 s), and for the project's
    /// own one while it has none.
    fn rescan(&mut self) {
        let find_main = self.main.is_none();
        if (self.scan.0 == 0 && !find_main) || self.last_scan.is_some_and(|t| t.elapsed() < Duration::from_secs(5)) {
            return;
        }
        self.last_scan = Some(Instant::now());
        let (fs, root, (depth, sub), tx, ctx) = (self.fs.clone(), self.root.clone(), self.scan, self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let main = if find_main { GitRepo::discover(&fs, &root) } else { None };
            let _ = tx.send(Msg::Repos(main, fs.scan_repos(&root, depth, sub)));
            ctx.request_repaint();
        });
    }

    /// The repository holding `path` (the innermost), else the current one.
    pub fn repo_for(&self, path: &Path) -> Option<GitRepo> {
        self.repos.iter().filter(|r| path.starts_with(&r.top)).max_by_key(|r| r.top.as_os_str().len()).cloned().or_else(|| self.repo.clone())
    }

    /// `bg` with the repository that holds `path`.
    fn bg_for(&self, path: &Path, f: impl FnOnce(&GitRepo) -> Msg + Send + 'static) {
        let Some(repo) = self.repo_for(path) else { return };
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(f(&repo));
            ctx.request_repaint();
        });
    }

    /// A repository's short name: its folder, relative to the project when inside it.
    pub fn repo_name(&self, top: &Path) -> String {
        match top.strip_prefix(&self.root) {
            Ok(r) if !r.as_os_str().is_empty() => r.to_string_lossy().replace('\\', "/"),
            _ => top.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| top.display().to_string()),
        }
    }

    /// Show this repository in Source Control.
    pub fn switch_repo(&mut self, top: &Path) {
        if self.repo.as_ref().is_some_and(|r| r.top == top) {
            return;
        }
        let Some(r) = self.repos.iter().find(|r| r.top == top).cloned() else { return };
        self.repo = Some(r);
        self.branch = self.repo_info.get(top).and_then(|(_, b)| b.clone());
        self.entries.clear();
        self.numstat.clear();
        self.panel.selected = None;
        self.panel.diff = None;
        self.refresh_at = Some(Instant::now());
    }

    /// Run `f` with the repo on a thread; its message comes back through `tick`.
    fn bg(&self, f: impl FnOnce(&GitRepo) -> Msg + Send + 'static) {
        let Some(repo) = self.repo.clone() else { return };
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(f(&repo));
            ctx.request_repaint();
        });
    }

    /// Ask for a status soon (files changed, a git command ran).
    pub fn refresh(&mut self) {
        self.refresh_at.get_or_insert(Instant::now() + Duration::from_millis(300));
        self.rescan();
    }

    pub fn mark(&self, path: &Path, is_dir: bool) -> Option<char> {
        if is_dir { self.dir_marks.get(path).copied() } else { self.marks.get(path).copied() }
    }

    pub fn changed_count(&self) -> usize {
        self.entries.len()
    }

    fn base(&self, path: &Path) -> Option<Arc<String>> {
        self.bases.get(path).cloned().flatten()
    }
}

pub fn mark_color(m: char) -> Color32 {
    match m {
        'M' => c(col::GIT_MOD),
        'A' | 'U' => c(col::GIT_ADD),
        'D' | '!' => c(col::GIT_DEL),
        'R' => c(col::ICON_BLUE),
        _ => c(col::DIM),
    }
}

fn now_secs() -> i64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn short_ago(time: i64, now: i64) -> String {
    let s = (now - time).max(0);
    match s {
        0..3600 => format!("{}m", s / 60),
        3600..86_400 => format!("{}h", s / 3600),
        86_400..2_592_000 => format!("{}d", s / 86_400),
        2_592_000..31_536_000 => format!("{}mo", s / 2_592_000),
        _ => format!("{}y", s / 31_536_000),
    }
}

/// Rows of a diff or `git show` for the compare dialog.
pub fn diff_rows(text: &str) -> Vec<(char, String)> {
    text.lines()
        .map(|l| {
            let tag = if l.starts_with("+++") || l.starts_with("---") {
                ' '
            } else if let Some(r) = l.strip_prefix('+') {
                return ('+', r.to_string());
            } else if let Some(r) = l.strip_prefix('-') {
                return ('-', r.to_string());
            } else {
                ' '
            };
            (tag, l.to_string())
        })
        .collect()
}

impl CopaneApp {
    // ---- per frame ----

    pub(super) fn git_tick(&mut self) {
        let g = &mut self.git;
        if g.repo.is_none() {
            // Repositories may still turn up: `git init` in the project, or in one of its folders.
            g.rescan();
            let msgs: Vec<Msg> = g.rx.try_iter().collect();
            for m in msgs {
                self.git_msg(m);
            }
            return;
        }
        // Results.
        let msgs: Vec<Msg> = g.rx.try_iter().collect();
        for m in msgs {
            self.git_msg(m);
        }
        let g = &mut self.git;
        // Status: when asked, and every few seconds while the window has focus.
        let due = g.refresh_at.is_some_and(|t| Instant::now() >= t) || g.last_status.elapsed() > Duration::from_secs(4);
        if due && !g.status_inflight {
            g.status_inflight = true;
            g.refresh_at = None;
            let (repos, tx, ctx) = (g.repos.clone(), g.tx.clone(), g.ctx.clone());
            std::thread::spawn(move || {
                let all = repos.iter().map(|r| (r.top.clone(), r.status())).collect();
                let _ = tx.send(Msg::Status(all));
                ctx.request_repaint();
            });
        }
        if let Some(t) = g.refresh_at {
            g.ctx.request_repaint_after(t.saturating_duration_since(Instant::now()) + Duration::from_millis(10));
        } else {
            g.ctx.request_repaint_after(Duration::from_secs(4));
        }
        // The active file's index text, for the gutter.
        if let Some(b) = self.buffers.active() {
            let path = b.path.clone();
            let g = &mut self.git;
            if !g.bases.contains_key(&path) && g.base_wanted.as_ref() != Some(&path) {
                g.base_wanted = Some(path.clone());
                let p = path.clone();
                g.bg_for(&p, move |r| Msg::Base(path.clone(), r.index_text(&path)));
            }
        }
        // Blame of the active file's text, a moment after typing stops.
        let want_blame = self.config.git.blame || self.config.git.inline_blame || self.git.file_blame;
        if want_blame && let Some(b) = self.buffers.active() {
            let (path, version) = (b.path.clone(), b.text.version);
            let g = &mut self.git;
            let have = g.blames.get(&path).is_some_and(|(v, _)| *v == version);
            if !have && !g.blame_inflight {
                match &g.blame_wanted {
                    Some((p, v, at)) if *p == path && *v == version => {
                        if at.elapsed() > Duration::from_millis(400) && b.text.len_chars() < 2_000_000 {
                            g.blame_inflight = true;
                            g.blame_wanted = None;
                            let text = b.text.text();
                            let p = path.clone();
                            g.bg_for(&p, move |r| {
                                let lines = r.blame(&path, Some(&text));
                                Msg::Blame(path, version, Arc::new(lines))
                            });
                        } else {
                            g.ctx.request_repaint_after(Duration::from_millis(450));
                        }
                    }
                    _ => {
                        g.blame_wanted = Some((path, version, Instant::now()));
                        g.ctx.request_repaint_after(Duration::from_millis(450));
                    }
                }
            }
        }
    }

    fn git_msg(&mut self, m: Msg) {
        let g = &mut self.git;
        match m {
            Msg::Repos(main, found) => {
                if self.git.main.is_none() {
                    self.git.main = main;
                }
                let mut tops: Vec<PathBuf> = self.git.repos.iter().map(|r| r.top.clone()).collect();
                let mut repos: Vec<GitRepo> = self.git.main.iter().cloned().collect();
                for top in found {
                    if !repos.iter().any(|r| r.top == top) {
                        repos.push(GitRepo { top, fs: self.git.fs.clone() });
                    }
                }
                let mut new_tops: Vec<PathBuf> = repos.iter().map(|r| r.top.clone()).collect();
                tops.sort();
                new_tops.sort();
                if tops != new_tops {
                    let g = &mut self.git;
                    g.repos = repos;
                    if g.repo.as_ref().is_none_or(|r| !g.repos.iter().any(|x| x.top == r.top)) {
                        g.repo = g.repos.first().cloned();
                        g.entries.clear();
                    }
                    g.refresh_at = Some(Instant::now());
                }
            }
            Msg::Status(all) => {
                g.status_inflight = false;
                g.last_status = Instant::now();
                let cur = g.repo.as_ref().map(|r| r.top.clone()).unwrap_or_default();
                let mut info = HashMap::new();
                let mut current = None;
                let mut all_entries: Vec<(PathBuf, StatusEntry)> = vec![];
                for (top, st) in all {
                    let Some((branch, entries)) = st else { continue };
                    info.insert(top.clone(), (entries.len(), branch.clone()));
                    all_entries.extend(entries.iter().cloned().map(|e| (top.clone(), e)));
                    if top == cur {
                        current = Some((branch, entries));
                    }
                }
                let Some((branch, entries)) = current else { return };
                if entries == g.entries && branch == g.branch && info == g.repo_info {
                    return;
                }
                g.repo_info = info;
                g.branch = branch;
                g.marks.clear();
                g.dir_marks.clear();
                // The tree's marks merge every repository's (folders show the strongest mark up
                // to the project folder).
                let root = g.root.clone();
                for (top, e) in &all_entries {
                    let Some(mk) = mark_for(e.x, e.y) else { continue };
                    let stop = if top.starts_with(&root) { root.clone() } else { top.clone() };
                    let slot = g.marks.entry(e.path.clone()).or_insert(mk);
                    if mark_rank(mk) > mark_rank(*slot) {
                        *slot = mk;
                    }
                    let mut d = e.path.parent();
                    while let Some(dir) = d {
                        if !dir.starts_with(&stop) {
                            break;
                        }
                        let slot = g.dir_marks.entry(dir.to_path_buf()).or_insert(mk);
                        if mark_rank(mk) > mark_rank(*slot) {
                            *slot = mk;
                        }
                        if dir == stop {
                            break;
                        }
                        d = dir.parent();
                    }
                }
                g.entries = entries;
                // Committing accepts (copane's `followGit`): files now as HEAD has them have no
                // AI changes left to review.
                let files = self.rv.review.files();
                if !files.is_empty() {
                    let repos: Vec<(PathBuf, GitRepo)> = files.iter().filter_map(|p| self.git.repo_for(p).map(|r| (p.clone(), r))).collect();
                    let (tx, ctx) = (self.git.tx.clone(), self.git.ctx.clone());
                    std::thread::spawn(move || {
                        let _ = tx.send(Msg::HeadTexts(repos.iter().map(|(p, r)| (p.clone(), r.head_text(p))).collect()));
                        ctx.request_repaint();
                    });
                }
                let g = &mut self.git;
                // The index may have changed: fetch bases again, and the panel's stats and diff.
                g.bases.clear();
                g.base_wanted = None;
                g.base_gen += 1;
                let tx = g.tx.clone();
                if let Some(repo) = g.repo.clone() {
                    let ctx = g.ctx.clone();
                    std::thread::spawn(move || {
                        let mut all = HashMap::new();
                        for staged in [true, false] {
                            for (p, n) in repo.numstat(staged) {
                                all.insert((p, staged), n);
                            }
                        }
                        let _ = tx.send(Msg::Numstat(all));
                        ctx.request_repaint();
                    });
                }
                if let Some((p, staged)) = g.panel.selected.clone() {
                    let untracked = g.entries.iter().any(|e| e.path == p && e.untracked);
                    g.bg(move |r| Msg::Diff { text: r.diff(&p, staged, untracked), path: p, staged });
                }
            }
            Msg::Base(p, text) => {
                if g.base_wanted.as_ref() == Some(&p) {
                    g.base_wanted = None;
                }
                g.bases.insert(p, text.map(|t| Arc::new(t.replace("\r\n", "\n"))));
                g.base_gen += 1;
            }
            Msg::Blame(p, v, lines) => {
                g.blame_inflight = false;
                g.blames.insert(p, (v, lines));
            }
            Msg::Diff { path, staged, text } => {
                if g.panel.selected.as_ref() == Some(&(path.clone(), staged)) {
                    g.panel.diff = Some((path, staged, text));
                }
            }
            Msg::Numstat(n) => g.numstat = n,
            Msg::Done { result } => {
                g.panel.busy = None;
                g.refresh_at = Some(Instant::now());
                match result {
                    Ok(msg) if !msg.is_empty() => self.notify(msg, NoticeKind::Info),
                    Ok(_) => {}
                    Err(e) => self.notify(e, NoticeKind::Error),
                }
            }
            Msg::Published(b) => {
                g.panel.busy = None;
                g.refresh_at = Some(Instant::now());
                self.notify(format!("Published {b}"), NoticeKind::Info);
            }
            Msg::NeedsUpstream(branch) => {
                g.panel.busy = None;
                self.modal = Some(Modal::Confirm {
                    title: "Publish branch?".into(),
                    body: format!("{branch} has no upstream yet. Push it and set its upstream?"),
                    options: vec![("Publish".into(), ConfirmAction::Publish(branch)), ("Cancel".into(), ConfirmAction::Cancel)],
                });
            }
            Msg::CommitMessage(r) => {
                g.panel.busy = None;
                match r {
                    Ok(msg) => {
                        g.panel.message = msg;
                        self.notify("AI message ready: edit it, then Ctrl+Enter to commit", NoticeKind::Info);
                    }
                    Err(e) => self.notify(e, NoticeKind::Error),
                }
            }
            Msg::Committed(r) => {
                g.panel.busy = None;
                g.refresh_at = Some(Instant::now());
                match r {
                    Ok(sha) => {
                        g.panel.message.clear();
                        g.panel.amend = false;
                        self.notify(format!("Committed {sha}"), NoticeKind::Info);
                    }
                    Err(e) => self.notify(e, NoticeKind::Error),
                }
            }
            Msg::Log { title, path, entries } => {
                if entries.is_empty() {
                    self.notify("No history", NoticeKind::Info);
                } else {
                    self.git.history_wanted = None;
                    self.modal = Some(Modal::History { title, path, entries, selected: 0, diff: None });
                }
            }
            Msg::HistoryDiff(i, sha, text) => {
                self.git.history_wanted = None;
                if let Some(Modal::History { diff, entries, .. }) = &mut self.modal
                    && entries.get(i).is_some_and(|e| e.sha == sha)
                {
                    *diff = Some((i, text));
                }
            }
            Msg::Show { title, text } => self.modal = Some(Modal::Compare { title, rows: diff_rows(&text) }),
            Msg::Branches { list, delete } => self.modal = Some(Modal::Branches { query: String::new(), selected: 0, list, delete }),
            Msg::HeadTexts(list) => {
                let lf = |t: &str| t.replace("\r\n", "\n");
                for (path, head) in list {
                    let Some(head) = head else { continue };
                    let now = match self.buffers.by_path(&path) {
                        Some(b) => Some(b.text.text()),
                        None => self.fs.read_to_string(&path).ok(),
                    };
                    if now.is_some_and(|n| lf(&n) == lf(&head)) {
                        self.rv.review.accept_file(&path);
                    }
                }
            }
            Msg::DeleteFailed { name, error, unmerged } => {
                if unmerged {
                    self.modal = Some(Modal::Confirm {
                        title: "Delete unmerged branch?".into(),
                        body: format!("{name} has commits that are not merged anywhere. Delete it anyway?"),
                        options: vec![("Delete".into(), ConfirmAction::ForceDeleteBranch(name)), ("Cancel".into(), ConfirmAction::Cancel)],
                    });
                } else {
                    self.notify(error, NoticeKind::Error);
                }
            }
        }
    }

    // ---- editor decorations ----

    fn git_hunks(&mut self) -> Vec<Hunk> {
        let Some(b) = self.buffers.active() else { return vec![] };
        match self.git.base(&b.path) {
            Some(base) => hunks(&base, &b.text.text()),
            None => vec![],
        }
    }

    pub(super) fn git_decorations(&mut self, d: &mut Decorations) {
        if self.git.repo.is_none() {
            return;
        }
        let Some(b) = self.buffers.active() else { return };
        let (id, version, path) = (b.id, b.text.version, b.path.clone());
        // Gutter markers.
        if let Some(base) = self.git.base(&path) {
            let gen_ = self.git.base_gen;
            let cached = self.git.changes.get(&id).filter(|(v, g, _)| *v == version && *g == gen_).map(|(_, _, ch)| ch.clone());
            let ch = match cached {
                Some(ch) => ch,
                None => {
                    let ch = if b.text.len_lines() > 50_000 { Arc::new(HashMap::new()) } else { Arc::new(line_changes(&base, &b.text.text())) };
                    self.git.changes.insert(id, (version, gen_, ch.clone()));
                    ch
                }
            };
            if !ch.is_empty() {
                d.git = Some(ch);
            }
        }
        // Blame: inline after the caret line, and the column.
        let blame = self.git.blames.get(&path).map(|(_, bl)| bl.clone());
        if let Some(bl) = blame {
            let now = now_secs();
            let b = self.buffers.active().unwrap();
            let line = b.text.pos_to_line_col(b.text.primary().head).0;
            if self.config.git.inline_blame
                && self.focus == Focus::Editor
                && b.text.primary().is_empty()
                && let Some(Some(info)) = bl.get(line)
                && info.sha != NOT_COMMITTED
            {
                d.inline_blame = Some((line, format!("{}, {} · {}", info.author, ago(info.time, now), info.summary)));
            }
            if self.git.file_blame {
                let mut last_sha = "";
                let labels: Vec<String> = bl
                    .iter()
                    .map(|l| match l {
                        Some(info) if info.sha == NOT_COMMITTED => "Not committed".into(),
                        Some(info) if info.sha == last_sha => String::new(),
                        Some(info) => {
                            last_sha = &info.sha;
                            let who: String = info.author.chars().take(14).collect();
                            format!("{who:<14} {}", short_ago(info.time, now))
                        }
                        None => String::new(),
                    })
                    .collect();
                d.blame_column = Some(Arc::new(labels));
            }
        }
        // The change peek.
        if self.git.peek == Some(id) && d.peek.is_none() {
            let hs = self.git_hunks();
            let b = self.buffers.active().unwrap();
            let row = b.text.pos_to_line_col(b.text.primary().head).0;
            match hunk_at(&hs, row) {
                Some(i) => {
                    let h = &hs[i];
                    d.peek = Some(Peek {
                        after: h.last_row(),
                        removed: h.removed.clone(),
                        title: format!("Change {}/{} · was {} line{} · s stage · r revert · ↑↓ step · Esc", i + 1, hs.len(), h.removed.len(), if h.removed.len() == 1 { "" } else { "s" }),
                    });
                }
                None => self.git.peek = None,
            }
        }
    }

    /// The status bar's blame text for the caret line.
    pub(super) fn blame_status(&self) -> Option<String> {
        if !self.config.git.blame {
            return None;
        }
        let b = self.buffers.active()?;
        let (_, bl) = self.git.blames.get(&b.path)?;
        let line = b.text.pos_to_line_col(b.text.primary().head).0;
        let info = bl.get(line)?.as_ref()?;
        Some(describe_blame(info, now_secs()))
    }

    /// While the change peek shows: s / r / ↑ / ↓ / Esc.
    pub(super) fn git_peek_keys(&mut self, events: Vec<egui::Event>, ctx: &egui::Context) -> Vec<egui::Event> {
        if self.git.peek.is_none() || self.buffers.active_id() != self.git.peek {
            return events;
        }
        let mut rest = vec![];
        let mut drop_text = false;
        for ev in events {
            match &ev {
                egui::Event::Key { key, pressed: true, modifiers, .. } if *modifiers == Modifiers::NONE => {
                    drop_text = true;
                    match key {
                        Key::S => self.run("git.stageHunk", ctx),
                        Key::R => self.run("git.revertHunk", ctx),
                        Key::ArrowDown => self.goto_change(1, true),
                        Key::ArrowUp => self.goto_change(-1, true),
                        Key::Escape => self.git.peek = None,
                        _ => {
                            self.git.peek = None;
                            drop_text = false;
                            rest.push(ev);
                        }
                    }
                }
                egui::Event::Text(_) if drop_text => drop_text = false,
                _ => rest.push(ev),
            }
        }
        rest
    }

    // ---- commands at the cursor ----

    fn git_hunk_at_caret(&mut self) -> Option<(Hunk, PathBuf)> {
        let hs = self.git_hunks();
        let b = self.buffers.active()?;
        let row = b.text.pos_to_line_col(b.text.primary().head).0;
        hunk_at(&hs, row).map(|i| (hs[i].clone(), b.path.clone()))
    }

    pub(super) fn stage_hunk(&mut self) {
        let Some((h, path)) = self.git_hunk_at_caret() else {
            self.notify("No change on this line", NoticeKind::Info);
            return;
        };
        let Some(base) = self.git.base(&path) else { return };
        let next = apply_hunk(&base, &h);
        self.git.bases.insert(path.clone(), Some(Arc::new(next.clone())));
        self.git.base_gen += 1;
        let p = path.clone();
        self.git.bg_for(&p, move |r| Msg::Done { result: r.set_index_text(&path, &next).map(|_| "Staged the change".into()) });
        self.after_peek_action();
    }

    pub(super) fn revert_hunk(&mut self) {
        let Some((h, _)) = self.git_hunk_at_caret() else {
            self.notify("No change on this line", NoticeKind::Info);
            return;
        };
        if let Some(b) = self.buffers.active_mut() {
            b.text.set_text(&revert_hunk(&b.text.text(), &h)); // one undo step
            let pos = b.text.line_col_to_pos(h.new_start.min(b.text.len_lines().saturating_sub(1)), 0);
            b.text.set_caret(pos);
        }
        self.after_peek_action();
    }

    fn after_peek_action(&mut self) {
        if self.git.peek.is_some() {
            self.git.peek = None;
            let row = self.buffers.active().map_or(0, |b| b.text.pos_to_line_col(b.text.primary().head).0);
            if let Some(h) = self.git_hunks().iter().find(|h| h.new_start >= row).cloned() {
                self.caret_to_line(h.new_start);
                self.git.peek = self.buffers.active_id();
            }
        }
    }

    pub(super) fn peek_hunk(&mut self) {
        if self.git_hunk_at_caret().is_some() {
            self.git.peek = self.buffers.active_id();
        } else {
            self.goto_change(1, true);
        }
    }

    pub(super) fn caret_to_line(&mut self, line: usize) {
        if let Some(b) = self.buffers.active_mut() {
            let pos = b.text.line_col_to_pos(line.min(b.text.len_lines().saturating_sub(1)), 0);
            b.text.set_caret(pos);
            self.rv.reveal = true;
        }
    }

    /// Next / previous change against the index, or merge conflict (wrapping).
    pub(super) fn goto_change(&mut self, dir: isize, peek: bool) {
        let mut starts: Vec<usize> = self.git_hunks().iter().map(|h| h.new_start).collect();
        starts.extend(self.conflicts_of_active().iter().map(|c| c.start));
        starts.sort_unstable();
        starts.dedup();
        let Some(b) = self.buffers.active() else { return };
        let row = b.text.pos_to_line_col(b.text.primary().head).0;
        let target = if dir > 0 { starts.iter().find(|&&s| s > row).or(starts.first()) } else { starts.iter().rev().find(|&&s| s < row).or(starts.last()) };
        match target.copied() {
            Some(line) => {
                self.caret_to_line(line);
                if peek && self.git_hunk_at_caret().is_some() {
                    self.git.peek = self.buffers.active_id();
                }
            }
            None => self.notify("No changes or merge conflicts in this file", NoticeKind::Info),
        }
    }

    pub(super) fn blame_line(&mut self) {
        let Some(b) = self.buffers.active() else { return };
        let line = b.text.pos_to_line_col(b.text.primary().head).0;
        let info = self.git.blames.get(&b.path).and_then(|(_, bl)| bl.get(line).cloned().flatten());
        match info {
            Some(i) if i.sha != NOT_COMMITTED => {
                let (sha, title, path) = (i.sha.clone(), format!("{} · {}", &i.sha[..8], i.summary), b.path.clone());
                self.git.bg_for(&path, move |r| Msg::Show { title, text: r.show(&sha, None) });
            }
            Some(_) => self.notify("This line is not committed yet", NoticeKind::Info),
            None => self.notify("No blame for this line yet", NoticeKind::Info),
        }
    }

    pub(super) fn git_command(&mut self, id: &str) -> bool {
        if self.git.repo.is_none() && id.starts_with("git.") && id != "git.nextChange" && id != "git.prevChange" {
            self.notify("Not a git repository", NoticeKind::Warn);
            return true;
        }
        match id {
            "git.peekHunk" => self.peek_hunk(),
            "git.stageHunk" => self.stage_hunk(),
            "git.revertHunk" => self.revert_hunk(),
            "git.nextChange" => self.goto_change(1, false),
            "git.prevChange" => self.goto_change(-1, false),
            "git.blameLine" => self.blame_line(),
            "git.toggleFileBlame" => {
                self.git.file_blame = !self.git.file_blame;
            }
            "git.changes" => {
                // It opens on the open file's repository.
                if self.git.repos.len() > 1
                    && let Some(top) = self.buffers.active().and_then(|b| self.git.repo_for(&b.path)).map(|r| r.top)
                {
                    self.git.switch_repo(&top);
                }
                self.tree_visible = true;
                self.git.sidebar = Sidebar::Changes;
                self.focus = Focus::Scm;
                self.git.panel.focus_message = true;
                self.git.refresh();
            }
            "git.history" => self.git.bg(|r| Msg::Log { title: "Commit history".into(), path: None, entries: r.log(None, 300) }),
            "git.fileHistory" => {
                let Some(b) = self.buffers.active() else { return true };
                let (p, title) = (b.path.clone(), format!("History of {}", b.rel_path));
                let at = p.clone();
                self.git.bg_for(&at, move |r| Msg::Log { title, entries: r.log(Some(&p), 300), path: Some(p) });
            }
            "git.branches" => self.git.bg(|r| Msg::Branches { list: r.branches(), delete: false }),
            "git.deleteBranch" => self.git.bg(|r| Msg::Branches { list: r.branches().into_iter().filter(|b| !b.current).collect(), delete: true }),
            "git.pickRepo" => self.pick_repo(),
            _ => return false,
        }
        true
    }

    /// The repository dropdown: the shown one (its branch, changed files), and the list to
    /// choose from, the shown one checked. Returns the one chosen.
    fn repo_select(&self, ui: &mut egui::Ui, current: &Path) -> Option<PathBuf> {
        use egui::{Align2, FontId, Rect, pos2};
        let info = |top: &Path| self.git.repo_info.get(top).cloned().unwrap_or((0, None));
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::click());
        let resp = resp.on_hover_text(format!("{} repositories: choose one (n / Shift+N)", self.git.repos.len()));
        let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&resp));
        let p = ui.painter();
        p.rect_filled(rect, style::RADIUS_CONTROL, if resp.hovered() || open { c(col::SELECTION_BG) } else { c(col::SEGMENT_BG) });
        p.rect_stroke(rect, style::RADIUS_CONTROL, egui::Stroke::new(1.0, if open { c(col::BORDER_FOCUSED) } else { c(col::BORDER) }), egui::StrokeKind::Inside);
        let y = rect.center().y;
        p.text(pos2(rect.left() + 9.0, y), Align2::LEFT_CENTER, style::icon::REPO, FontId::monospace(13.0), c(col::DIM));
        let (n, branch) = info(current);
        let right = p.text(pos2(rect.right() - 8.0, y), Align2::RIGHT_CENTER, style::icon::CHEVRON_DOWN, FontId::monospace(13.0), c(col::DIM));
        let mut text_right = right.left() - 6.0;
        if n > 0 {
            let b = p.text(pos2(text_right, y), Align2::RIGHT_CENTER, n.to_string(), FontId::proportional(11.0), c(col::DIM));
            text_right = b.left() - 6.0;
        }
        let mut job = egui::text::LayoutJob::default();
        job.append(&self.git.repo_name(current), 0.0, egui::TextFormat::simple(FontId::proportional(13.0), c(col::TEXT)));
        if let Some(b) = &branch {
            job.append(&format!("{} {}", style::icon::BRANCH, b.name), 8.0, egui::TextFormat::simple(FontId::proportional(12.0), c(col::DIM)));
        }
        job.wrap = egui::text::TextWrapping::truncate_at_width(text_right - rect.left() - 28.0);
        let g = ui.painter().layout_job(job);
        ui.painter().galley(pos2(rect.left() + 28.0, y - g.size().y / 2.0), g, c(col::TEXT));
        let mut chosen = None;
        egui::Popup::from_toggle_button_response(&resp)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .width(rect.width())
            .gap(2.0)
            .show(|ui| {
                ui.set_width(rect.width() - 12.0);
                egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                    for r in &self.git.repos {
                        let (n, branch) = info(&r.top);
                        let on = r.top == current;
                        let (row, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::click());
                        let p = ui.painter();
                        if resp.hovered() {
                            p.rect_filled(row, style::RADIUS_CONTROL, c(col::SELECTION_BG));
                        }
                        let y = row.center().y;
                        if on {
                            p.text(pos2(row.left() + 8.0, y), Align2::LEFT_CENTER, style::icon::CHECK, FontId::monospace(13.0), c(col::ACCENT));
                        }
                        let mut right = row.right() - 8.0;
                        if n > 0 {
                            right = p.text(pos2(right, y), Align2::RIGHT_CENTER, n.to_string(), FontId::proportional(11.0), c(col::DIM)).left() - 8.0;
                        }
                        let mut job = egui::text::LayoutJob::default();
                        job.append(&self.git.repo_name(&r.top), 0.0, egui::TextFormat::simple(FontId::proportional(13.0), c(col::TEXT)));
                        if let Some(b) = &branch {
                            job.append(&format!("{} {}", style::icon::BRANCH, b.name), 8.0, egui::TextFormat::simple(FontId::proportional(12.0), c(col::DIM)));
                        }
                        job.wrap = egui::text::TextWrapping::truncate_at_width(right - row.left() - 28.0);
                        let g = ui.painter().layout_job(job);
                        let at = Rect::from_min_size(pos2(row.left() + 28.0, y - g.size().y / 2.0), g.size());
                        ui.painter().galley(at.min, g, c(col::TEXT));
                        if resp.on_hover_text(r.top.display().to_string()).clicked() {
                            if !on {
                                chosen = Some(r.top.clone());
                            }
                            ui.close();
                        }
                    }
                });
            });
        chosen
    }

    /// Source control: choose repository. Each with its branch and changed files.
    fn pick_repo(&mut self) {
        use super::tree_ops::{MenuAction, MenuItem};
        if self.git.repos.len() < 2 {
            self.notify("This project has one repository", NoticeKind::Info);
            return;
        }
        let items = self
            .git
            .repos
            .iter()
            .map(|r| {
                let (n, b) = self.git.repo_info.get(&r.top).cloned().unwrap_or((0, None));
                let branch = b.map(|b| format!("  {} {}", style::icon::BRANCH, b.name)).unwrap_or_default();
                let check = if self.git.repo.as_ref().is_some_and(|c| c.top == r.top) { style::icon::CHECK } else { " " };
                MenuItem { label: format!("{check}  {}{branch}", self.git.repo_name(&r.top)), hint: if n > 0 { format!("● {n}") } else { String::new() }, enabled: true, action: MenuAction::ScmRepo(r.top.clone()) }
            })
            .collect();
        let cur = self.git.repo.as_ref().and_then(|c| self.git.repos.iter().position(|r| r.top == c.top)).unwrap_or(0);
        let at = self.ctx.content_rect().center() - vec2(160.0, 80.0);
        self.modal = Some(Modal::Menu { at, items, selected: Some(cur) });
    }

    pub(super) fn show_repo(&mut self, top: PathBuf) {
        self.git.switch_repo(&top);
        self.tree_visible = true;
        self.git.sidebar = Sidebar::Changes;
        self.focus = Focus::Scm;
        self.git.panel.list_focus = true;
    }

    /// n / Shift+N in Source Control: the next or previous repository.
    fn cycle_repo(&mut self, d: isize) {
        let n = self.git.repos.len() as isize;
        if n < 2 {
            return;
        }
        let cur = self.git.repo.as_ref().and_then(|c| self.git.repos.iter().position(|r| r.top == c.top)).unwrap_or(0) as isize;
        let top = self.git.repos[((cur + d) % n + n) as usize % n as usize].top.clone();
        self.git.switch_repo(&top);
    }

    pub(super) fn publish(&mut self, branch: String) {
        self.git.panel.busy = Some(format!("Publishing {branch}…"));
        self.git.bg(move |r| match r.push_set_upstream(&branch) {
            Ok(()) => Msg::Published(branch),
            Err(e) => Msg::Done { result: Err(e) },
        });
    }

    pub(super) fn force_delete_branch(&mut self, name: String) {
        self.git.bg(move |r| Msg::Done { result: r.delete_branch(&name, true).map(|_| format!("Deleted {name}")).map_err(|e| e.0) });
    }

    // ---- dialogs ----

    /// Commit history: the commits, and beside them the selected one's diff. Enter or a
    /// double-click opens it full size; `y` copies its sha.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn history_ui(&mut self, ui: &mut egui::Ui, title: &str, path: &Option<PathBuf>, entries: &[LogEntry], selected: &mut usize, diff: &mut Option<(usize, String)>, up: bool, down: bool, enter: bool) {
        let width = (ui.ctx().content_rect().width() - 40.0).min(1200.0);
        ui.set_width(width);
        ui.horizontal(|ui| {
            ui.label(RichText::new(title).strong());
            ui.label(RichText::new("↑↓ select · Enter opens · y copies the sha · Esc closes").size(11.5).color(c(col::DIM)));
        });
        ui.add_space(4.0);
        if up {
            *selected = selected.saturating_sub(1);
        }
        if down {
            *selected = (*selected + 1).min(entries.len().saturating_sub(1));
        }
        if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Y))
            && let Some(e) = entries.get(*selected)
        {
            ui.ctx().copy_text(e.sha.clone());
            self.notify(format!("Copied {}", e.sha), NoticeKind::Info);
        }
        let mut open = enter.then_some(*selected);
        let list_w = (width * 0.42).max(320.0);
        let h = (ui.ctx().content_rect().height() - 160.0).clamp(240.0, 640.0);
        ui.horizontal_top(|ui| {
            ui.allocate_ui(vec2(list_w, h), |ui| {
                egui::ScrollArea::vertical().id_salt("history-list").max_height(h).auto_shrink([false, false]).show(ui, |ui| {
                    for (i, e) in entries.iter().enumerate() {
                        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::click());
                        if i == *selected {
                            ui.painter().rect_filled(rect, 3.0, c(col::SELECTION_BG));
                            if up || down {
                                resp.scroll_to_me(None);
                            }
                        } else if resp.hovered() {
                            ui.painter().rect_filled(rect, 3.0, c(col::CURRENT_LINE_BG));
                        }
                        let p = ui.painter_at(rect);
                        let subject: String = e.subject.chars().take(60).collect();
                        p.text(rect.left_top() + vec2(6.0, 4.0), egui::Align2::LEFT_TOP, subject, egui::FontId::proportional(13.0), c(col::TEXT));
                        p.text(rect.left_bottom() + vec2(6.0, -4.0), egui::Align2::LEFT_BOTTOM, &e.sha, egui::FontId::monospace(11.0), c(col::ACCENT));
                        p.text(rect.right_bottom() - vec2(6.0, 4.0), egui::Align2::RIGHT_BOTTOM, format!("{} · {}", e.author, e.when), egui::FontId::proportional(11.0), c(col::DIM));
                        if resp.clicked() {
                            *selected = i;
                        }
                        if resp.double_clicked() {
                            open = Some(i);
                        }
                    }
                });
            });
            ui.separator();
            ui.allocate_ui(vec2(ui.available_width(), h), |ui| {
                egui::ScrollArea::both().id_salt("history-diff").max_height(h).auto_shrink([false, false]).show(ui, |ui| match diff {
                    Some((i, text)) if *i == *selected => {
                        for (tag, line) in diff_rows(text) {
                            let (bg, fg) = match tag {
                                '+' => (c(col::DIFF_ADDED_BG), c(col::TEXT)),
                                '-' => (c(col::DIFF_REMOVED_BG), c(col::TEXT)),
                                '@' => (Color32::TRANSPARENT, c(col::ACCENT)),
                                _ => (Color32::TRANSPARENT, c(col::DIM)),
                            };
                            Frame::new().fill(bg).show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.label(RichText::new(line).monospace().size(12.0).color(fg));
                            });
                        }
                    }
                    _ => {
                        ui.label(RichText::new("Loading…").color(c(col::DIM)));
                    }
                });
            });
        });
        // The selected commit's diff, fetched when the selection moves.
        if diff.as_ref().is_none_or(|(i, _)| *i != *selected)
            && let Some(e) = entries.get(*selected)
            && self.git.history_wanted != Some(*selected)
        {
            self.git.history_wanted = Some(*selected);
            let (sha, path, i) = (e.sha.clone(), path.clone(), *selected);
            let at = path.clone().unwrap_or_else(|| self.git.repo.as_ref().map(|r| r.top.clone()).unwrap_or_default());
            self.git.bg_for(&at, move |r| {
                let text = r.show(&sha, path.as_deref());
                Msg::HistoryDiff(i, sha, text)
            });
        }
        if let Some(i) = open
            && let Some(e) = entries.get(i)
        {
            let (sha, title, path) = (e.sha.clone(), format!("{} · {}", e.sha, e.subject), path.clone());
            let at = path.clone().unwrap_or_else(|| self.git.repo.as_ref().map(|r| r.top.clone()).unwrap_or_default());
            self.git.bg_for(&at, move |r| Msg::Show { title, text: r.show(&sha, path.as_deref()) });
        }
    }

    /// Switch to, create, or delete a branch. Returns whether the dialog should close.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn branches_ui(&mut self, ui: &mut egui::Ui, query: &mut String, selected: &mut usize, list: &[Branch], delete: bool, up: bool, down: bool, enter: bool) -> bool {
        let hint = if delete { "Delete a branch" } else { "Switch to a branch, or type a new name" };
        let r = ui.add(egui::TextEdit::singleline(query).hint_text(hint).desired_width(f32::INFINITY));
        r.request_focus();
        let q = query.trim().to_lowercase();
        let mut rows: Vec<(String, bool, bool)> = list.iter().filter(|b| b.name.to_lowercase().contains(&q)).map(|b| (b.name.clone(), b.current, false)).collect();
        if !delete && !q.is_empty() && !list.iter().any(|b| b.name == query.trim()) {
            rows.push((query.trim().to_string(), false, true));
        }
        if up {
            *selected = selected.saturating_sub(1);
        }
        if down {
            *selected = (*selected + 1).min(rows.len().saturating_sub(1));
        }
        *selected = (*selected).min(rows.len().saturating_sub(1));
        let mut pick = enter.then_some(*selected);
        for (i, (name, current, create)) in rows.iter().enumerate() {
            let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::click());
            if i == *selected {
                ui.painter().rect_filled(rect, 3.0, c(col::SELECTION_BG));
            }
            let label = if *create { format!("+ Create branch \"{name}\"") } else { format!("{}{name}", if *current { "● " } else { "  " }) };
            ui.painter().text(rect.left_center() + vec2(6.0, 0.0), egui::Align2::LEFT_CENTER, label, egui::FontId::proportional(13.5), if *create { c(col::ACCENT) } else { c(col::TEXT) });
            if resp.clicked() {
                pick = Some(i);
            }
        }
        if rows.is_empty() {
            ui.label(RichText::new("No branches").color(c(col::DIM)));
        }
        let Some(i) = pick else { return false };
        let Some((name, current, create)) = rows.get(i).cloned() else { return false };
        if current && !delete {
            return true;
        }
        if delete {
            if current {
                self.notify("The current branch can't be deleted", NoticeKind::Warn);
                return false;
            }
            self.modal = Some(Modal::Confirm {
                title: "Delete branch".into(),
                body: format!("Delete branch {name}?"),
                options: vec![("Delete (y)".into(), ConfirmAction::DeleteBranch(name)), ("Cancel (n)".into(), ConfirmAction::Cancel)],
            });
            // The confirm replaces this dialog.
            return true;
        }
        if self.buffers.has_dirty() {
            let n = self.buffers.list().iter().filter(|b| b.maybe_dirty() && b.dirty()).count();
            self.modal = Some(Modal::Confirm {
                title: if create { "Create branch".into() } else { "Switch branch".into() },
                body: format!("{n} file{} unsaved. Save before switching to {name}?", if n == 1 { " is" } else { "s are" }),
                options: vec![
                    ("Save all and switch (s)".into(), ConfirmAction::SwitchBranch(name.clone(), create, true)),
                    ("Switch without saving (d)".into(), ConfirmAction::SwitchBranch(name, create, false)),
                    ("Cancel (c)".into(), ConfirmAction::Cancel),
                ],
            });
            return true;
        }
        self.switch_branch(name, create);
        true
    }

    pub(super) fn switch_branch(&mut self, name: String, create: bool) {
        if create {
            self.git.bg(move |r| Msg::Done { result: r.create_branch(&name).map(|_| format!("Created and switched to {name}")) });
        } else {
            self.git.bg(move |r| Msg::Done { result: r.switch_to(&name).map(|_| format!("Switched to {name}")) });
        }
    }

    pub(super) fn delete_branch(&mut self, name: String) {
        self.git.bg(move |r| match r.delete_branch(&name, false) {
            Ok(()) => Msg::Done { result: Ok(format!("Deleted {name}")) },
            Err((error, unmerged)) => Msg::DeleteFailed { name, error, unmerged },
        });
    }

    // ---- the source control panel ----

    fn panel_select(&mut self, path: PathBuf, staged: bool, untracked: bool) {
        self.git.panel.selected = Some((path.clone(), staged));
        self.git.panel.diff = None;
        self.git.panel.show_diff = true;
        self.git.bg(move |r| Msg::Diff { text: r.diff(&path, staged, untracked), path, staged });
    }

    fn run_op(&mut self, busy: &str, f: impl FnOnce(&GitRepo) -> Result<String, String> + Send + 'static) {
        self.git.panel.busy = Some(busy.to_string());
        self.git.bg(move |r| Msg::Done { result: f(r) });
    }

    fn commit(&mut self) {
        let msg = self.git.panel.message.trim().to_string();
        let amend = self.git.panel.amend;
        if msg.is_empty() && !amend {
            self.notify("Type a commit message first", NoticeKind::Warn);
            return;
        }
        if !amend && !self.git.entries.iter().any(|e| e.staged) {
            if self.git.entries.is_empty() {
                self.notify("Nothing to commit", NoticeKind::Warn);
                return;
            }
            self.modal = Some(Modal::Confirm {
                title: "Commit".into(),
                body: "Nothing staged. Stage all changes and commit?".into(),
                options: vec![("Stage all and commit (y)".into(), ConfirmAction::StageAllCommit), ("Cancel (n)".into(), ConfirmAction::Cancel)],
            });
            return;
        }
        self.finish_commit(false);
    }

    /// Commit the message (staging everything first when asked).
    pub(super) fn finish_commit(&mut self, stage_all: bool) {
        let msg = self.git.panel.message.trim().to_string();
        let amend = self.git.panel.amend;
        self.git.panel.busy = Some("Committing…".into());
        self.git.bg(move |r| {
            if stage_all && let Err(e) = r.stage_all() {
                return Msg::Committed(Err(e));
            }
            let m = if msg.is_empty() { r.last_message() } else { msg };
            Msg::Committed(r.commit(&m, amend))
        });
    }

    fn ai_commit_message(&mut self) {
        let cmd = self.config.ai.command.clone();
        if !self.config.git.ai_commit_message {
            self.notify("AI commit messages are off (git.aiCommitMessage)", NoticeKind::Warn);
            return;
        }
        if Path::new(&cmd).file_name().is_none_or(|n| n != "claude") {
            self.notify(format!("AI messages need claude as ai.command (now {cmd})"), NoticeKind::Warn);
            return;
        }
        self.git.panel.busy = Some("Asking the AI for a commit message…".into());
        self.git.bg(move |r| {
            let diff = r.staged_diff(60_000);
            if diff.trim().is_empty() {
                return Msg::CommitMessage(Err("Stage something first".into()));
            }
            let prompt = "Write a git commit message for the staged diff on stdin. First line: imperative summary under 72 characters. Then a blank line and a few short lines only if the change needs explaining. Output only the message, no quotes or code fences.";
            // Where the repository is: here, or on the server (its claude, its sign-in, its PATH).
            let mut spec = duet_core::pfs::RunSpec::new(cmd.as_str(), &["-p", prompt], &r.top);
            spec.env_remove = vec!["CLAUDECODE".into(), "CLAUDE_CODE_ENTRYPOINT".into()];
            spec.stdin = Some(diff);
            spec.timeout_ms = Some(180_000);
            spec.login_path = true;
            let out = r.fs.run(&spec);
            match out {
                Ok(o) if o.ok() => {
                    let msg = o.stdout.trim().trim_start_matches("```").trim_end_matches("```").trim().to_string();
                    Msg::CommitMessage(if msg.is_empty() { Err("The AI did not return a message".into()) } else { Ok(msg) })
                }
                Ok(_) => Msg::CommitMessage(Err("The AI did not return a message".into())),
                Err(e) => Msg::CommitMessage(Err(e.to_string())),
            }
        });
    }

    pub(super) fn git_push(&mut self) {
        let branch = self.git.branch.as_ref().map(|b| b.name.clone()).unwrap_or_default();
        self.git.panel.busy = Some("Pushing…".into());
        self.git.bg(move |r| match r.push() {
            Ok(()) => Msg::Done { result: Ok("Pushed".into()) },
            Err((_, true)) => Msg::NeedsUpstream(branch),
            Err((e, false)) => Msg::Done { result: Err(e) },
        });
    }

    pub(super) fn git_pull(&mut self) {
        self.run_op("Pulling…", |r| r.pull().map(|_| "Pulled".into()));
    }

    /// Shift+R / "discard all": every unstaged change, after asking.
    pub(super) fn discard_all_ask(&mut self) {
        let list: Vec<&StatusEntry> = self.git.entries.iter().filter(|e| e.unstaged && !e.conflict).collect();
        if list.is_empty() {
            return;
        }
        let fresh = list.iter().filter(|e| e.untracked).count();
        let files = |n: usize| format!("{n} file{}", if n == 1 { "" } else { "s" });
        let body = format!("Discard all changes in {}{}?", files(list.len()), if fresh > 0 { format!(" (deletes {fresh} new)") } else { String::new() });
        self.modal = Some(Modal::Confirm { title: "Discard all changes".into(), body, options: vec![("Discard all (y)".into(), ConfirmAction::DiscardAll), ("Cancel (n)".into(), ConfirmAction::Cancel)] });
    }

    pub(super) fn discard_all(&mut self) {
        let list: Vec<(PathBuf, bool)> = self.git.entries.iter().filter(|e| e.unstaged && !e.conflict).map(|e| (e.path.clone(), e.untracked)).collect();
        let n = list.len();
        self.run_op("Discarding…", move |r| {
            for (p, untracked) in &list {
                r.revert(p, *untracked)?;
            }
            Ok(format!("Discarded changes in {n} file{}", if n == 1 { "" } else { "s" }))
        });
    }

    /// Discard one file's changes, after asking.
    pub(super) fn discard_file_ask(&mut self, path: PathBuf, untracked: bool) {
        let rel = path.strip_prefix(&self.root).unwrap_or(&path).to_string_lossy().into_owned();
        let body = format!("Discard all changes to {rel}?{}", if untracked { " This deletes the new file." } else { "" });
        self.modal = Some(Modal::Confirm { title: "Discard changes".into(), body, options: vec![("Discard (d)".into(), ConfirmAction::DiscardFile(path, untracked)), ("Cancel (c)".into(), ConfirmAction::Cancel)] });
    }

    pub(super) fn discard_file(&mut self, path: PathBuf, untracked: bool) {
        let rel = path.strip_prefix(&self.root).unwrap_or(&path).to_string_lossy().into_owned();
        self.run_op("Discarding…", move |r| r.revert(&path, untracked).map(|_| format!("Reverted {rel}")));
    }

    pub(super) fn toggle_stage(&mut self, path: PathBuf, staged: bool) {
        if staged {
            self.run_op("Unstaging…", move |r| r.unstage(&[path]).map(|_| String::new()));
        } else {
            self.run_op("Staging…", move |r| r.stage(&[path]).map(|_| String::new()));
        }
    }

    pub(super) fn file_history(&mut self, path: PathBuf) {
        let title = format!("History of {}", path.strip_prefix(&self.root).unwrap_or(&path).to_string_lossy());
        let at = path.clone();
        self.git.bg_for(&at, move |r| Msg::Log { title, entries: r.log(Some(&path), 300), path: Some(path) });
    }

    /// Right-click on a file in the panel.
    fn scm_row_menu(&mut self, at: egui::Pos2, path: PathBuf, staged: bool, untracked: bool, conflict: bool) {
        use super::tree_ops::{MenuAction, MenuItem};
        let it = |label: &str, hint: &str, enabled: bool, action: MenuAction| MenuItem { label: label.into(), hint: hint.into(), enabled, action };
        let items = vec![
            it("Open File", "Enter", true, MenuAction::ScmOpen(path.clone())),
            it(if staged { "Unstage" } else { "Stage" }, "Space", !conflict, MenuAction::ScmStage(path.clone(), staged)),
            it("Discard Changes…", "r", !staged && !conflict, MenuAction::ScmDiscard(path.clone(), untracked)),
            it("File History", "", true, MenuAction::ScmHistory(path)),
            it("Review All Changes with AI", "v", true, MenuAction::Run("ai.reviewChanges")),
        ];
        self.modal = Some(Modal::Menu { at, items, selected: None });
    }

    /// The panel's rows in order: (path, staged side, untracked, conflict).
    fn scm_rows(&self) -> Vec<(PathBuf, bool, bool, bool)> {
        let e = &self.git.entries;
        let mut rows: Vec<(PathBuf, bool, bool, bool)> = e.iter().filter(|e| e.conflict).map(|e| (e.path.clone(), false, e.untracked, true)).collect();
        rows.extend(e.iter().filter(|e| e.staged).map(|e| (e.path.clone(), true, e.untracked, false)));
        rows.extend(e.iter().filter(|e| e.unstaged).map(|e| (e.path.clone(), false, e.untracked, false)));
        rows
    }

    /// Keys of the file list (copane's): ↑↓ / j k select, Space / s stage or unstage, a / A stage or
    /// unstage all, r / R discard (all), Enter opens, c the message, m AI message, v AI review,
    /// P push, U pull, b branches, g history, Esc the editor.
    fn scm_keys(&mut self, ui: &mut egui::Ui) {
        if self.focus != Focus::Scm || !self.git.panel.list_focus || self.modal.is_some() {
            return;
        }
        let pressed = ui.input_mut(|i| {
            let mut out = None;
            for k in [Key::ArrowUp, Key::ArrowDown, Key::J, Key::K, Key::Space, Key::S, Key::A, Key::R, Key::Enter, Key::C, Key::M, Key::V, Key::P, Key::U, Key::B, Key::G, Key::N, Key::Escape, Key::Tab] {
                for m in [Modifiers::NONE, Modifiers::SHIFT] {
                    if out.is_none() && i.consume_key(m, k) {
                        out = Some((k, m.shift));
                    }
                }
            }
            out
        });
        let Some((key, shift)) = pressed else { return };
        let rows = self.scm_rows();
        let cur = self.git.panel.selected.as_ref().and_then(|(p, st)| rows.iter().position(|r| &r.0 == p && r.1 == *st));
        let row = cur.and_then(|i| rows.get(i).cloned());
        let select = |a: &mut Self, i: usize| {
            if let Some((p, st, u, _)) = rows.get(i).cloned() {
                a.panel_select(p, st, u);
            }
        };
        match (key, shift) {
            (Key::ArrowDown | Key::J, false) if !rows.is_empty() => select(self, cur.map_or(0, |i| (i + 1).min(rows.len() - 1))),
            (Key::ArrowUp | Key::K, false) if !rows.is_empty() => select(self, cur.map_or(0, |i| i.saturating_sub(1))),
            (Key::Space | Key::S, false) => {
                if let Some((p, st, _, conflict)) = row
                    && !conflict
                {
                    self.toggle_stage(p, st);
                }
            }
            (Key::A, false) => self.run_op("Staging…", |r| r.stage_all().map(|_| "Staged all changes".into())),
            (Key::A, true) => self.run_op("Unstaging…", |r| r.unstage_all().map(|_| "Unstaged all changes".into())),
            (Key::R, false) => {
                if let Some((p, false, u, false)) = row {
                    self.discard_file_ask(p, u);
                }
            }
            (Key::R, true) => self.discard_all_ask(),
            (Key::Enter, false) => {
                if let Some((p, ..)) = row {
                    self.open_file(&p);
                }
            }
            (Key::C | Key::Tab, false) => {
                self.git.panel.list_focus = false;
                self.git.panel.focus_message = true;
            }
            (Key::M, false) => self.ai_commit_message(),
            (Key::V, false) => self.review_changes(),
            (Key::P, true) => self.git_push(),
            (Key::U, true) => self.git_pull(),
            (Key::B, false) => {
                let ctx = self.ctx.clone();
                self.run("git.branches", &ctx);
            }
            (Key::G, false) => {
                let ctx = self.ctx.clone();
                self.run("git.history", &ctx);
            }
            (Key::N, shift) => self.cycle_repo(if shift { -1 } else { 1 }),
            (Key::Escape, false) => {
                self.git.panel.show_diff = false;
                self.focus = Focus::Editor;
            }
            _ => {}
        }
    }

    pub(super) fn scm_panel(&mut self, ui: &mut egui::Ui) {
        let Some(repo_top) = self.git.repo.as_ref().map(|r| r.top.clone()) else { return };
        let mut action: Action = None;
        self.scm_keys(ui);
        Frame::new().inner_margin(Margin::symmetric(8, 4)).show(ui, |ui| {
            // Several repositories: a dropdown to choose one.
            if self.git.repos.len() > 1 {
                if let Some(top) = self.repo_select(ui, &repo_top) {
                    action = Some(Box::new(move |a: &mut Self| a.git.switch_repo(&top)));
                }
                ui.add_space(6.0);
            }
            // Commit message.
            let msg_id = egui::Id::unique("duet-commit-message");
            // In the message: Esc and Tab go to the file list.
            if ui.memory(|m| m.has_focus(msg_id))
                && self.modal.is_none()
                && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape) || i.consume_key(Modifiers::NONE, Key::Tab))
            {
                self.git.panel.list_focus = true;
                ui.memory_mut(|m| m.surrender_focus(msg_id));
            }
            let r = ui.add(
                egui::TextEdit::multiline(&mut self.git.panel.message)
                    .id(msg_id)
                    .hint_text(if self.git.panel.amend { "Message (empty: keep the last one)" } else { "Message (Ctrl+Enter commits)" })
                    .desired_rows(3)
                    .desired_width(f32::INFINITY),
            );
            if std::mem::take(&mut self.git.panel.focus_message) {
                r.request_focus();
            }
            if r.gained_focus() || r.clicked() {
                self.focus = Focus::Scm;
                self.git.panel.list_focus = false;
            }
            if r.has_focus() && ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Enter)) {
                action = Some(Box::new(|a: &mut Self| a.commit()));
            }
            if (self.focus != Focus::Scm || self.git.panel.list_focus) && r.has_focus() {
                r.surrender_focus();
            }
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let staged = self.git.entries.iter().filter(|e| e.staged).count();
                let branch = self.git.branch.as_ref().map(|b| b.name.clone()).unwrap_or_default();
                let label = if self.git.panel.amend {
                    format!("{}  Amend last commit", style::icon::CHECK)
                } else if staged > 0 && !branch.is_empty() {
                    format!("{}  Commit {staged} file{} to {branch}", style::icon::CHECK, if staged == 1 { "" } else { "s" })
                } else {
                    format!("{}  Commit", style::icon::CHECK)
                };
                let w = ui.available_width() - 32.0;
                if style::primary_button(ui, &label, w).on_hover_text("Commit the staged changes (Ctrl+Enter in the message)").clicked() {
                    action = Some(Box::new(|a: &mut Self| a.commit()));
                }
                let (r, resp) = ui.allocate_exact_size(vec2(26.0, 28.0), Sense::click());
                let resp = resp.on_hover_text("Write the message with the AI, from the staged diff");
                ui.painter().rect_filled(r, style::RADIUS_CONTROL, if resp.hovered() { c(col::AI_REVIEW_BG) } else { c(col::SEGMENT_BG) });
                ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, style::icon::SPARKLE, egui::FontId::monospace(14.0), c(col::AI_EDIT));
                if resp.clicked() {
                    action = Some(Box::new(|a: &mut Self| a.ai_commit_message()));
                }
            });
            ui.checkbox(&mut self.git.panel.amend, RichText::new("Amend the last commit").size(12.0).color(c(col::DIM)));
            if let Some(b) = &self.git.panel.busy {
                ui.label(RichText::new(b).color(c(col::DIM)).size(12.0));
                ui.ctx().request_repaint_after(Duration::from_millis(200));
            }
            ui.separator();
            // Files by section.
            let entries = self.git.entries.clone();
            let sections: [(&str, Vec<&StatusEntry>, bool); 3] = [
                ("Merge conflicts", entries.iter().filter(|e| e.conflict).collect(), false),
                ("Staged changes", entries.iter().filter(|e| e.staged).collect(), true),
                ("Changes", entries.iter().filter(|e| e.unstaged).collect(), false),
            ];
            egui::ScrollArea::vertical().id_salt("scm-files").auto_shrink([false, false]).show(ui, |ui| {
                if entries.is_empty() {
                    ui.add_space(16.0);
                    ui.vertical_centered(|ui| {
                        ui.label(RichText::new(style::icon::CHECK).monospace().size(22.0).color(c(col::OK)));
                        ui.label(RichText::new("Working tree clean").color(c(col::DIM)));
                    });
                }
                for (title, list, staged) in sections {
                    if list.is_empty() {
                        continue;
                    }
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(style::caps(&format!("{title}  {}", list.len()), c(col::HEADER_FG)));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 2.0;
                            if title == "Staged changes" && style::icon_button(ui, style::icon::REMOVE, "Unstage all", false).clicked() {
                                action = Some(Box::new(|a: &mut Self| a.run_op("Unstaging…", |r| r.unstage_all().map(|_| String::new()))));
                            }
                            if title == "Changes" && style::icon_button(ui, style::icon::DISCARD, "Discard all (Shift+R)", false).clicked() {
                                action = Some(Box::new(|a: &mut Self| a.discard_all_ask()));
                            }
                            if title == "Changes" && style::icon_button(ui, style::icon::ADD, "Stage all", false).clicked() {
                                action = Some(Box::new(|a: &mut Self| a.run_op("Staging…", |r| r.stage_all().map(|_| String::new()))));
                            }
                        });
                    });
                    for e in list {
                        let side_staged = staged;
                        let sel = self.git.panel.selected.as_ref() == Some(&(e.path.clone(), side_staged));
                        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), style::ROW_H), Sense::click());
                        let show_actions = sel || ui.rect_contains_pointer(rect);
                        if sel {
                            ui.painter().rect_filled(rect, style::RADIUS_CONTROL, c(col::SELECTION_BG));
                        } else if show_actions {
                            ui.painter().rect_filled(rect, style::RADIUS_CONTROL, c(col::CURRENT_LINE_BG));
                        }
                        let letter = if e.untracked {
                            'U'
                        } else if e.conflict {
                            '!'
                        } else if side_staged {
                            e.x
                        } else {
                            e.y
                        };
                        let p = ui.painter();
                        p.text(rect.left_center() + vec2(4.0, 0.0), egui::Align2::LEFT_CENTER, letter, egui::FontId::monospace(12.0), mark_color(mark_for(e.x, e.y).unwrap_or(letter)));
                        let name = Path::new(&e.rel).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        let dir = Path::new(&e.rel).parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
                        let galley_w = p.text(rect.left_center() + vec2(20.0, 0.0), egui::Align2::LEFT_CENTER, &name, egui::FontId::proportional(13.0), c(col::TEXT)).width();
                        p.text(rect.left_center() + vec2(26.0 + galley_w, 0.0), egui::Align2::LEFT_CENTER, &dir, egui::FontId::proportional(11.5), c(col::DIM));
                        if !show_actions && let Some((a, d)) = self.git.numstat.get(&(e.path.clone(), side_staged)) {
                            p.text(rect.right_center() - vec2(8.0, 0.0), egui::Align2::RIGHT_CENTER, format!("+{a} −{d}"), egui::FontId::monospace(11.0), c(col::DIM));
                        }
                        // Row buttons.
                        let btn = |ui: &mut egui::Ui, x: f32, label: &str, tip: &str| -> bool {
                            if !show_actions {
                                return false;
                            }
                            let r = egui::Rect::from_center_size(egui::pos2(rect.right() - x, rect.center().y), vec2(22.0, 20.0));
                            ui.put(r, egui::Button::new(RichText::new(label).monospace().size(13.0)).frame_when_inactive(false)).on_hover_text(tip).clicked()
                        };
                        let path = e.path.clone();
                        let untracked = e.untracked;
                        if side_staged {
                            if btn(ui, 14.0, style::icon::REMOVE, "Unstage") {
                                action = Some(Box::new(move |a: &mut Self| a.run_op("Unstaging…", move |r| r.unstage(&[path]).map(|_| String::new()))));
                            }
                        } else {
                            let p2 = path.clone();
                            if btn(ui, 14.0, style::icon::ADD, "Stage") {
                                action = Some(Box::new(move |a: &mut Self| a.run_op("Staging…", move |r| r.stage(&[p2]).map(|_| String::new()))));
                            }
                            let p3 = path.clone();
                            if !e.conflict && btn(ui, 38.0, style::icon::DISCARD, "Discard changes") {
                                action = Some(Box::new(move |a: &mut Self| a.discard_file_ask(p3, untracked)));
                            }
                        }
                        if resp.clicked() {
                            let p = e.path.clone();
                            action = Some(Box::new(move |a: &mut Self| {
                                a.panel_select(p, side_staged, untracked);
                                a.focus = Focus::Scm;
                                a.git.panel.list_focus = true;
                            }));
                        }
                        if resp.secondary_clicked()
                            && let Some(at) = resp.interact_pointer_pos()
                        {
                            let (p, conflict) = (e.path.clone(), e.conflict);
                            action = Some(Box::new(move |a: &mut Self| {
                                a.panel_select(p.clone(), side_staged, untracked);
                                a.scm_row_menu(at, p, side_staged, untracked, conflict);
                            }));
                        }
                        if resp.double_clicked() {
                            let p = e.path.clone();
                            action = Some(Box::new(move |a: &mut Self| a.open_file(&p)));
                        }
                    }
                }
            });
        });
        if let Some(f) = action {
            f(self);
        }
    }

    /// The Source Control view is showing a file's diff in the content area.
    pub(super) fn scm_diff_shown(&self) -> bool {
        self.git.panel.show_diff && self.git.panel.selected.is_some() && self.git.repo.is_some() && self.tree_visible && self.maximized.is_none() && self.git.sidebar == Sidebar::Changes
    }

    /// The selected file's diff, by hunk, in the content area: stage, unstage or discard each one.
    pub(super) fn scm_diff_view(&mut self, ui: &mut egui::Ui) {
        let Some(repo_top) = self.git.repo.as_ref().map(|r| r.top.clone()) else { return };
        let Some((path, staged)) = self.git.panel.selected.clone() else { return };
        let mut action: Action = None;
        let rel = path.strip_prefix(&repo_top).unwrap_or(&path).to_string_lossy().into_owned();
        let still_changed = self.scm_rows().iter().any(|r| r.0 == path && r.1 == staged);
        // Header, the height of the tab strip.
        let strip = egui::Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), style::HEADER_H));
        ui.painter().rect_filled(strip, 0.0, c(col::PANEL_BG));
        ui.painter().hline(strip.x_range(), strip.bottom() - 0.5, egui::Stroke::new(1.0, c(col::DIVIDER)));
        ui.scope_builder(egui::UiBuilder::new().max_rect(strip.shrink2(vec2(10.0, 0.0))).layout(egui::Layout::left_to_right(egui::Align::Center)), |ui| {
            let name = Path::new(&rel).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let dir = Path::new(&rel).parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
            ui.label(RichText::new(name).size(13.0).color(c(col::TEXT)).strong());
            if !dir.is_empty() {
                ui.label(RichText::new(dir).size(11.5).color(c(col::DIM)));
            }
            ui.label(RichText::new(if staged { "staged" } else { "changes" }).size(11.5).color(c(if staged { col::OK } else { col::DIM })));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                if style::icon_button(ui, style::icon::CLOSE, "Close the diff (Esc in the file list)", false).clicked() {
                    action = Some(Box::new(|a: &mut Self| a.git.panel.show_diff = false));
                }
                if ui.small_button("Open File").on_hover_text("Open the file in the editor (Enter in the file list)").clicked() {
                    let p = path.clone();
                    action = Some(Box::new(move |a: &mut Self| a.open_file(&p)));
                }
                if let Some((a, d)) = self.git.numstat.get(&(path.clone(), staged)) {
                    ui.label(RichText::new(format!("+{a} −{d}")).monospace().size(11.0).color(c(col::DIM)));
                }
            });
        });
        ui.allocate_exact_size(vec2(strip.width(), style::HEADER_H), Sense::hover());
        let text = self.git.panel.diff.as_ref().filter(|(p, st, _)| *p == path && *st == staged).map(|(_, _, t)| t.clone());
        Frame::new().inner_margin(Margin::symmetric(10, 6)).show(ui, |ui| {
            let Some(text) = text else {
                ui.label(RichText::new("Loading…").color(c(col::DIM)));
                return;
            };
            if text.trim().is_empty() {
                ui.label(RichText::new(if still_changed { "No diff to show" } else { "No changes left in this file" }).color(c(col::DIM)));
                return;
            }
            let whole_file = text.starts_with("@@ -0,0") || !text.contains("@@");
            egui::ScrollArea::both().id_salt("scm-diff").auto_shrink([false, false]).show(ui, |ui| {
                for h in diff_hunks(&text) {
                    ui.horizontal(|ui| {
                        let header = h.lines().next().unwrap_or("").to_string();
                        ui.label(RichText::new(header).monospace().size(11.5).color(c(col::ACCENT)));
                        if whole_file {
                            return;
                        }
                        let (p1, h1) = (path.clone(), h.clone());
                        if staged {
                            if ui.small_button("Unstage").clicked() {
                                action = Some(Box::new(move |a: &mut Self| a.run_op("Unstaging…", move |r| r.apply_hunk(&p1, &h1, HunkMode::Unstage).map(|_| String::new()))));
                            }
                        } else {
                            if ui.small_button("Stage").clicked() {
                                action = Some(Box::new(move |a: &mut Self| a.run_op("Staging…", move |r| r.apply_hunk(&p1, &h1, HunkMode::Stage).map(|_| String::new()))));
                            }
                            let (p2, h2) = (path.clone(), h.clone());
                            if ui.small_button("Discard").clicked() {
                                action = Some(Box::new(move |a: &mut Self| a.run_op("Discarding…", move |r| r.apply_hunk(&p2, &h2, HunkMode::Discard).map(|_| String::new()))));
                            }
                        }
                    });
                    for l in h.lines().skip(1) {
                        let (bg, fg) = match l.chars().next() {
                            Some('+') => (c(col::DIFF_ADDED_BG), c(col::TEXT)),
                            Some('-') => (c(col::DIFF_REMOVED_BG), c(col::TEXT)),
                            _ => (Color32::TRANSPARENT, c(col::DIM)),
                        };
                        Frame::new().fill(bg).show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.label(RichText::new(l).monospace().size(12.0).color(fg));
                        });
                    }
                    ui.add_space(4.0);
                }
            });
        });
        if let Some(f) = action {
            f(self);
        }
    }
}
