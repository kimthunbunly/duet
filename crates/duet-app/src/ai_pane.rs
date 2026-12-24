//! The AI pane (copane's `ai/TerminalPane.tsx`): tabs of agents (claude, codex…), shell
//! terminals and dev servers, each a real terminal. Draws alacritty's grid with egui, sends keys,
//! pastes and the mouse wheel to the program, selects and copies text, opens `file:line` and URLs.

use crate::style::c;
use duet_core::ai::{self, AgentWatch, Service, ServiceError, StretchEnd, TerminalLink};
use duet_core::config::{AiConfig, NotifyMode};
use duet_core::theme::ui as col;
use duet_term::alacritty_terminal::grid::Scroll;
use duet_term::alacritty_terminal::index::{Column, Line, Point, Side};
use duet_term::alacritty_terminal::selection::{Selection, SelectionType};
use duet_term::alacritty_terminal::term::TermMode;
use duet_term::alacritty_terminal::term::cell::Flags;
use duet_term::alacritty_terminal::vte::ansi::CursorShape;
use duet_term::input::{Mods, TermKey, encode, sgr_click, sgr_wheel, wheel_as_arrows};
use duet_term::{SpawnOptions, Terminal, palette};
use egui::{Align2, Color32, Event, FontFamily, FontId, Key, Pos2, Rect, Sense, Stroke, pos2, vec2};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const FONT_SIZE: f32 = 13.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    /// An AI CLI. `claude_session`: the conversation id its tab resumes.
    Agent { command: String, args: Vec<String>, claude_session: Option<String> },
    /// The user's shell.
    Terminal,
    /// A dev server: a shell that runs `command`.
    Service { command: String },
}

pub struct Session {
    pub id: u64,
    pub name: String,
    pub kind: Kind,
    pub cwd: PathBuf,
    term: Option<Terminal>,
    /// Why it isn't running ("claude not found in PATH").
    start_error: Option<String>,
    watch: AgentWatch,
    /// The terminal's current error (✗ in the tab).
    pub error: Option<ServiceError>,
    last_scan: Instant,
    /// The agent finished or asks something while you were elsewhere.
    attention: Option<StretchEnd>,
    /// What is being typed into the agent's prompt (for the turn's title).
    prompt: String,
    /// When the last prompt was submitted (a turn ends only some time after).
    submitted_at: Option<Instant>,
    /// How the latest stretch of output ended, since the prompt.
    quiet_end: Option<StretchEnd>,
    /// A worktree agent: its branch (`duet/claude-2`), its worktree folder, and how many files
    /// it changed since the branch split off (the tab's "· N").
    pub branch: Option<String>,
    pub worktree: Option<PathBuf>,
    pub changes: Option<usize>,
    /// When its program started (the trust question is looked for in the first 30 s).
    started_at: Instant,
    /// The CLI's opening question ("trust this folder?") was seen.
    asked: bool,
    /// A terminal's command finished while you were elsewhere: its exit code (`None`: not known,
    /// the shell sends no OSC 133 marks and the output went quiet).
    done: Option<Option<i32>>,
    /// How many of the shell's commands had finished at the last look.
    seen_finished: u64,
}

impl Kind {
    /// The tab's icon: Claude's sparkle, another agent's robot, a terminal, a dev server's ▶.
    pub fn icon(&self) -> &'static str {
        use crate::style::icon;
        match self {
            Kind::Agent { command, .. } if Path::new(command).file_name().is_some_and(|n| n == "claude") => icon::SPARKLE,
            Kind::Agent { .. } => icon::ROBOT,
            Kind::Terminal => icon::TERMINAL,
            Kind::Service { .. } => icon::PLAY,
        }
    }
}

impl Session {
    pub fn is_agent(&self) -> bool {
        matches!(self.kind, Kind::Agent { .. })
    }
    /// The worktree a worktree agent works in.
    pub fn worktree_dir(&self) -> Option<PathBuf> {
        self.branch.as_ref()?;
        Some(self.worktree.clone().unwrap_or_else(|| self.cwd.clone()))
    }
    /// The tab's label: `claude ⎇ claude-2 · 3` for a worktree agent with 3 changed files.
    pub fn label(&self) -> String {
        let mut l = duet_core::worktree::msg::tab_label(&self.name, self.branch.as_deref());
        if let Some(n) = self.changes.filter(|n| *n > 0) {
            l.push_str(&format!(" · {n}"));
        }
        l
    }
    pub fn running(&self) -> bool {
        self.term.as_ref().is_some_and(|t| t.exited().is_none())
    }
}

/// What the pane asks of the app after a frame.
#[derive(Default)]
pub struct PaneOutput {
    pub clicked: bool,
    pub open_file: Option<(PathBuf, usize, usize)>,
    pub notice: Option<(String, bool)>,
    pub copy: Option<String>,
    pub run_command: Option<&'static str>,
    /// An agent went quiet (not on a question): the turn is over.
    pub turn_end: bool,
    /// A tab is to close (×, middle-click): the app checks it isn't the last agent, and asks
    /// what to do with a worktree agent's worktree.
    pub close_worktree: Option<u64>,
    /// A CLI opened with a question (claude's "trust this folder?"): bring the user to it.
    pub question: Option<String>,
}

struct Cell {
    w: f32,
    h: f32,
}

pub struct AiPane {
    pub sessions: Vec<Session>,
    pub active: usize,
    next_id: u64,
    /// Where the project's files are.
    fs: duet_core::pfs::Fs,
    /// A server's project: dev server ports forwarded here, for its localhost links.
    forwards: Option<duet_core::remote::ports::Forwards>,
    root: PathBuf,
    config: AiConfig,
    services: Option<Vec<Service>>,
    pub menu_open: bool,
    /// The menu lists just the dev servers (Terminal: run a dev server).
    run_only: bool,
    /// The row the keyboard is on in the "+" menu.
    menu_sel: usize,
    /// Option+key was sent as Meta: drop the character macOS types for it.
    skip_text: bool,
    started: bool,
    ctx: egui::Context,
    /// Enter to press in a tab shortly (after a paste, so the CLI has taken it).
    pending_submit: Option<(u64, Instant)>,
    /// Keeps watching the agents while the window draws no frames.
    sentinel: Sentinel,
    /// The project's git repository (worktree agents need one).
    repo: Option<duet_core::git::GitRepo>,
    /// Worktrees left by earlier agents, for "Resume" (read when the + menu opens).
    leftovers: Vec<duet_core::worktree::Leftover>,
    /// Results of git work done on threads (creating worktrees, counting changes).
    wt_tx: std::sync::mpsc::Sender<WtMsg>,
    wt_rx: std::sync::mpsc::Receiver<WtMsg>,
    /// A notice from the + menu, shown by the next frame.
    pending_notice: Option<(String, bool)>,
    /// The tabs open before a restart, opened instead of the default agent.
    restore: Option<duet_core::state::SavedAi>,
}

/// Git work for worktree agents, finished on a thread.
enum WtMsg {
    Created { name: String, command: String, args: Vec<String>, spot: duet_core::worktree::WorktreeSpot },
    Failed(String),
    Count { id: u64, n: usize },
    /// The + menu's dev servers and leftover worktrees, looked up off the UI thread (on a
    /// server that's many round trips).
    MenuData { services: Vec<Service>, leftovers: Vec<duet_core::worktree::Leftover> },
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

impl AiPane {
    pub fn new(fs: duet_core::pfs::Fs, root: PathBuf, repo: Option<duet_core::git::GitRepo>, config: AiConfig, ctx: egui::Context) -> Self {
        let config_notify = config.notify;
        let (wt_tx, wt_rx) = std::sync::mpsc::channel();
        let forwards = fs.host().map(duet_core::remote::ports::Forwards::new);
        let pane = Self { sessions: vec![], active: 0, next_id: 1, fs, forwards, root, config, services: None, run_only: false, menu_open: false, menu_sel: 0, skip_text: false, started: false, ctx: ctx.clone(), pending_submit: None, sentinel: Sentinel::start(config_notify, ctx), repo, leftovers: vec![], wt_tx, wt_rx, pending_notice: None, restore: None };
        // Ready before the + menu first opens.
        pane.refresh_menu_data();
        pane
    }

    /// Look up the + menu's dev servers and leftover worktrees on a thread; the menu shows
    /// what it has and updates when they arrive.
    fn refresh_menu_data(&self) {
        let (fs, root, configured, repo, tx, ctx) = (self.fs.clone(), self.root.clone(), self.config.services.clone(), self.repo.clone(), self.wt_tx.clone(), self.ctx.clone());
        let open: Vec<String> = self.sessions.iter().filter_map(|s| s.branch.clone()).collect();
        std::thread::spawn(move || {
            let services = ai::services_for(&fs, &root, &configured);
            let open: Vec<&str> = open.iter().map(String::as_str).collect();
            let leftovers = repo.map(|r| duet_core::worktree::leftover_worktrees(&r, &root, &open)).unwrap_or_default();
            let _ = tx.send(WtMsg::MenuData { services, leftovers });
            ctx.request_repaint();
        });
    }

    /// The default agent, started the first time the pane shows.
    fn ensure_started(&mut self, cell: &Cell, size: (u16, u16)) {
        if self.started {
            return;
        }
        self.started = true;
        if let Some(saved) = self.restore.take().and_then(|a| a.restorable()) {
            for t in saved.tabs {
                let kind = match t.kind.as_str() {
                    "terminal" => Kind::Terminal,
                    "service" => Kind::Service { command: t.command },
                    _ => Kind::Agent { command: t.command, args: t.args, claude_session: t.claude_session },
                };
                self.add(t.name, kind, t.cwd, size, cell);
                if let Some(s) = self.sessions.last_mut() {
                    s.branch = t.branch;
                    s.worktree = t.worktree;
                }
            }
            self.active = saved.active.min(self.sessions.len().saturating_sub(1));
            if !self.sessions.is_empty() {
                return;
            }
        }
        let (cmd, args) = (self.config.command.clone(), self.config.args.clone());
        self.add_agent(cmd, args, size, cell);
    }

    /// After a restart: open these tabs (when the pane first shows) instead of the default agent.
    pub fn restore(&mut self, saved: duet_core::state::SavedAi) {
        if !self.started {
            self.restore = Some(saved);
        }
    }

    /// The open tabs, to open again after a restart.
    pub fn snapshot(&self) -> Option<duet_core::state::SavedAi> {
        if self.sessions.is_empty() {
            return self.restore.clone();
        }
        let tabs = self
            .sessions
            .iter()
            .map(|s| {
                let (kind, command, args, claude_session) = match &s.kind {
                    Kind::Agent { command, args, claude_session } => ("agent", command.clone(), args.clone(), claude_session.clone()),
                    Kind::Terminal => ("terminal", String::new(), vec![], None),
                    Kind::Service { command } => ("service", command.clone(), vec![], None),
                };
                duet_core::state::SavedTab {
                    name: s.name.clone(),
                    kind: kind.into(),
                    command,
                    args,
                    cwd: s.cwd.clone(),
                    branch: s.branch.clone(),
                    worktree: s.worktree.clone(),
                    claude_session,
                }
            })
            .collect();
        Some(duet_core::state::SavedAi { tabs, active: self.active })
    }

    fn cell(&self) -> Cell {
        let font = FontId::monospace(FONT_SIZE);
        let w = self.ctx.fonts_mut(|f| f.glyph_width(&font, 'M'));
        Cell { w, h: (FONT_SIZE * 1.3).round() }
    }

    fn spawn(&self, kind: &Kind, cwd: &Path, size: (u16, u16), cell: &Cell) -> Result<Terminal, String> {
        // A server's project: everything runs there, in a terminal ssh opens.
        let remote = self.fs.host().map(|host| {
            use duet_core::remote::pty::{RemoteRun, ssh_command};
            let run = match kind {
                Kind::Agent { command, args, claude_session } => RemoteRun::Exec {
                    command: command.clone(),
                    args: match claude_session {
                        Some(id) => ai::claude_args(args, id),
                        None => args.clone(),
                    },
                },
                Kind::Terminal | Kind::Service { .. } => RemoteRun::Shell,
            };
            ssh_command(host, cwd, &run)
        });
        // ssh itself runs here: in a folder of this machine.
        let local_cwd = if remote.is_some() { dirs::home_dir().unwrap_or_else(|| PathBuf::from("/")) } else { cwd.to_path_buf() };
        let (program, args, mut env) = match (remote, kind) {
            (Some((program, args)), _) => (program, args, HashMap::new()),
            (None, Kind::Agent { command, args, claude_session }) => {
                let exe = duet_term::which(command, cwd).ok_or_else(|| format!("\"{command}\" not found in PATH"))?;
                let args = match claude_session {
                    Some(id) => ai::claude_args(args, id),
                    None => args.clone(),
                };
                (exe.to_string_lossy().into_owned(), args, HashMap::new())
            }
            (None, Kind::Terminal | Kind::Service { .. }) => {
                // The shell marks its commands (OSC 133): the tab knows when one ends.
                let sh = duet_term::shell_command();
                (sh.program, sh.args, sh.env)
            }
        };
        let ctx = self.ctx.clone();
        let scrollback = (self.config.max_scrollback_bytes / 120).clamp(1000, 100_000) as usize;
        // Don't let a nested Claude Code think it runs inside this one's session.
        for k in ["CLAUDECODE", "CLAUDE_CODE_ENTRYPOINT"] {
            if std::env::var_os(k).is_some() {
                env.insert(k.to_string(), String::new());
            }
        }
        let t = Terminal::spawn(SpawnOptions {
            program,
            args,
            cwd: local_cwd,
            env,
            cols: size.0,
            rows: size.1,
            cell_width: cell.w as u16,
            cell_height: cell.h as u16,
            scrollback,
            on_wakeup: Box::new(move || ctx.request_repaint()),
        })
        .map_err(|e| e.to_string())?;
        // A service: type its command into the fresh shell (it waits until the shell reads it).
        if let Kind::Service { command } = kind {
            t.write(format!("{command}\r"));
        }
        Ok(t)
    }

    fn add(&mut self, name: String, kind: Kind, cwd: PathBuf, size: (u16, u16), cell: &Cell) {
        let (term, start_error) = match self.spawn(&kind, &cwd, size, cell) {
            Ok(t) => (Some(t), None),
            Err(e) => (None, Some(e)),
        };
        let id = self.next_id;
        self.next_id += 1;
        self.sessions.push(Session {
            id,
            name,
            kind,
            cwd,
            term,
            start_error,
            watch: AgentWatch::new(),
            error: None,
            last_scan: Instant::now(),
            attention: None,
            prompt: String::new(),
            submitted_at: None,
            quiet_end: None,
            branch: None,
            worktree: None,
            changes: None,
            started_at: Instant::now(),
            asked: false,
            done: None,
            seen_finished: 0,
        });
        self.active = self.sessions.len() - 1;
    }

    fn add_agent(&mut self, command: String, args: Vec<String>, size: (u16, u16), cell: &Cell) {
        let base = Path::new(&command).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| command.clone());
        let n = self.sessions.iter().filter(|s| s.name == base || s.name.starts_with(&format!("{base} "))).count();
        let name = if n == 0 { base } else { format!("{base} {}", n + 1) };
        let claude_session = ai::new_claude_session(&command, &args);
        self.add(name, Kind::Agent { command, args, claude_session }, self.root.clone(), size, cell);
    }

    fn current_size(&self) -> (u16, u16) {
        self.sessions.get(self.active).and_then(|s| s.term.as_ref()).map_or((100, 30), |t| (t.cols, t.rows))
    }

    pub fn new_terminal(&mut self) {
        let cell = self.cell();
        let size = self.current_size();
        self.started = true;
        let n = self.sessions.iter().filter(|s| s.kind == Kind::Terminal).count();
        let name = if n == 0 { "terminal".to_string() } else { format!("terminal {}", n + 1) };
        self.add(name, Kind::Terminal, self.root.clone(), size, &cell);
    }

    pub fn close_active(&mut self) {
        if self.sessions.is_empty() {
            return;
        }
        let s = self.sessions.remove(self.active);
        if let Some(t) = &s.term {
            t.kill();
        }
        self.active = self.active.min(self.sessions.len().saturating_sub(1));
    }

    pub fn cycle(&mut self, delta: isize) {
        let n = self.sessions.len() as isize;
        if n > 0 {
            self.active = ((self.active as isize + delta).rem_euclid(n)) as usize;
            self.sessions[self.active].attention = None;
            self.sessions[self.active].done = None;
        }
    }

    /// Copy the active tab's selection.
    pub fn selection_text(&self) -> Option<String> {
        let t = self.sessions.get(self.active)?.term.as_ref()?;
        t.term().lock().selection_to_string().filter(|s| !s.is_empty())
    }

    /// The agent tab that "send to AI" types into: the visible tab when it is an agent, else the
    /// first agent (starting one when there is none).
    fn agent_index(&mut self) -> usize {
        if self.sessions.get(self.active).is_some_and(|s| s.is_agent()) {
            return self.active;
        }
        if let Some(i) = self.sessions.iter().position(|s| s.is_agent()) {
            self.active = i;
            return i;
        }
        let cell = self.cell();
        self.started = true;
        let (cmd, args) = (self.config.command.clone(), self.config.args.clone());
        self.add_agent(cmd, args, self.current_size(), &cell);
        self.active
    }

    /// Types `typed` into the agent as keys and `pasted` as a paste; `submit` presses Enter.
    pub fn send_to_agent(&mut self, typed: &str, pasted: Option<&str>, submit: bool) -> bool {
        let i = self.agent_index();
        let Some(t) = self.sessions[i].term.as_ref() else { return false };
        if t.exited().is_some() {
            return false;
        }
        if !typed.is_empty() {
            t.write(typed.as_bytes().to_vec());
        }
        if let Some(p) = pasted {
            t.paste(p);
        }
        if submit {
            self.sessions[i].submitted_at = Some(Instant::now());
            self.sessions[i].quiet_end = None;
            self.sessions[i].prompt.clear();
            self.pending_submit = Some((self.sessions[i].id, Instant::now()));
            self.ctx.request_repaint_after(Duration::from_millis(160));
        }
        self.sessions[i].watch.reset();
        true
    }

    /// A terminal showing an error (for Ctrl+K E): the visible tab's, else the newest tab's.
    /// Returns (tab name, its dev server command, the error).
    pub fn terminal_error(&self) -> Option<(String, Option<String>, ServiceError)> {
        let of = |s: &Session| {
            let run = match &s.kind {
                Kind::Service { command } => Some(command.clone()),
                _ => None,
            };
            s.error.clone().map(|e| (s.name.clone(), run, e))
        };
        let shown = self.sessions.get(self.active).filter(|s| !s.is_agent()).and_then(of);
        shown.or_else(|| self.sessions.iter().rev().filter(|s| !s.is_agent()).find_map(of))
    }

    pub fn shutdown(&mut self) {
        for s in &self.sessions {
            if let Some(t) = &s.term {
                t.kill();
            }
        }
        self.sessions.clear();
    }

    /// This project's tab is in the background: alerts, turn ends and errors still happen.
    pub fn tick_hidden(&mut self, window_focused: bool) -> PaneOutput {
        let mut out = PaneOutput::default();
        self.background(false, window_focused, &mut out);
        out
    }

    /// An agent is running (something to send context to).
    pub fn has_agent(&self) -> bool {
        self.sessions.iter().any(|s| s.is_agent() && s.term.as_ref().is_some_and(|t| t.exited().is_none()))
    }

    /// The strongest call for attention among the tabs: waiting beats finished.
    pub fn attention(&self) -> Option<StretchEnd> {
        let mut best = None;
        for s in &self.sessions {
            match s.attention {
                Some(StretchEnd::Waiting) => return Some(StretchEnd::Waiting),
                Some(e) => best = Some(e),
                None if s.done.is_some() => best = Some(StretchEnd::Finished),
                None => {}
            }
        }
        best
    }

    // ---- background: alerts and errors (every frame, for every tab) ----

    fn background(&mut self, focused: bool, window_focused: bool, out: &mut PaneOutput) {
        if let Some((id, at)) = self.pending_submit {
            if at.elapsed() >= Duration::from_millis(150) {
                self.pending_submit = None;
                if let Some(t) = self.sessions.iter().find(|s| s.id == id).and_then(|s| s.term.as_ref()) {
                    t.write(b"\r".to_vec());
                }
            } else {
                self.ctx.request_repaint_after(Duration::from_millis(30));
            }
        }
        let now = now_ms();
        self.sentinel.frame(&self.sessions);
        if let Some(n) = self.pending_notice.take() {
            out.notice = Some(n);
        }
        while let Ok(m) = self.wt_rx.try_recv() {
            match m {
                WtMsg::MenuData { services, leftovers } => {
                    self.services = Some(services);
                    self.leftovers = leftovers;
                }
                WtMsg::Created { name, command, args, spot } => {
                    let (size, cell) = (self.current_size(), self.cell());
                    let claude_session = ai::new_claude_session(&command, &args);
                    self.add(name.clone(), Kind::Agent { command, args, claude_session }, spot.cwd.clone(), size, &cell);
                    if let Some(s) = self.sessions.last_mut() {
                        s.branch = Some(spot.branch.clone());
                        s.worktree = Some(spot.path.clone());
                        s.changes = Some(0);
                    }
                    out.clicked = true;
                    out.notice = Some((duet_core::worktree::msg::created(&name, &spot.path, &spot.branch), false));
                }
                WtMsg::Failed(e) => out.notice = Some((duet_core::worktree::msg::create_failed(&e), true)),
                WtMsg::Count { id, n } => {
                    if let Some(s) = self.sessions.iter_mut().find(|s| s.id == id) {
                        s.changes = Some(n);
                    }
                }
            }
        }
        // Worktree agents that went quiet: their tabs' change counts are recounted.
        let mut quiet = vec![];
        let mut exited_ok: Vec<u64> = vec![];
        for (i, s) in self.sessions.iter_mut().enumerate() {
            let looking = focused && window_focused && i == self.active;
            if !s.is_agent()
                && let Some((cmd, last)) = s.term.as_ref().map(|t| (t.command(), t.last_output_ms()))
            {
                Self::watch_command(s, cmd, last, looking, window_focused, self.config.notify, &self.ctx, out);
            }
            let Some(t) = &s.term else { continue };
            if let Some(text) = t.take_clipboard() {
                out.copy = Some(text);
            }
            t.take_bell();
            if s.is_agent() {
                s.watch.output_at(t.last_output_ms());
                if s.watch.pending() {
                    self.ctx.request_repaint_after(Duration::from_millis(ai::QUIET_MS / 2));
                }
                let end = s.watch.tick(now, || {
                    let rows = t.rows as usize;
                    (0..rows).map(|r| t.screen_row_text(r)).collect::<Vec<_>>().join(" ")
                });
                if end.is_some() {
                    s.quiet_end = end;
                    if s.branch.is_some() {
                        quiet.push(i);
                    }
                }
                // A turn ends when the AI goes quiet (not on a question). The first moments after
                // Enter don't count: the CLI may not have started answering yet.
                if let Some(at) = s.submitted_at {
                    if at.elapsed() < Duration::from_secs(3) || s.watch.pending() {
                        self.ctx.request_repaint_after(Duration::from_millis(500));
                    } else if s.quiet_end.is_some_and(|e| e != StretchEnd::Waiting) {
                        s.submitted_at = None;
                        out.turn_end = true;
                    }
                }
                if let Some(end) = end
                    && end != StretchEnd::Idle
                    && !looking
                    && self.config.notify != NotifyMode::Off
                {
                    s.attention = Some(end);
                    let msg = match end {
                        StretchEnd::Waiting => format!("{} is waiting for your answer", s.name),
                        _ => format!("{} finished", s.name),
                    };
                    // Not twice: the watcher thread already sent it while the window drew nothing.
                    let sent = self.sentinel.already_sent(s.id, t.last_output_ms());
                    if (self.config.notify == NotifyMode::Desktop || !window_focused)
                        && !sent
                    {
                        crate::os_notify::send("Duet", &msg);
                    }
                    out.notice = Some((msg, false));
                }
                // The opening question waits for an answer the user may not notice.
                if !s.asked && s.started_at.elapsed() < Duration::from_secs(30) {
                    if s.last_scan.elapsed() > Duration::from_millis(250) {
                        s.last_scan = Instant::now();
                        let screen = (0..t.rows as usize).map(|r| t.screen_row_text(r)).collect::<Vec<_>>().join(" ");
                        if ai::asks_to_trust(&screen) {
                            s.asked = true;
                            out.question = Some(s.name.clone());
                            self.active = i;
                        }
                    }
                    self.ctx.request_repaint_after(Duration::from_millis(300));
                }
            } else if t.exited() == Some(Some(0)) {
                // `exit` (or Ctrl+D) in a shell closes its tab, as in VS Code.
                exited_ok.push(s.id);
            } else if s.last_scan.elapsed() > Duration::from_millis(700) {
                s.last_scan = Instant::now();
                let err = ai::last_error(&t.text_lines(400), &s.cwd);
                if err.is_some() && s.error.is_none() && i != self.active {
                    out.notice = Some((format!("✗ {} shows an error: Ctrl+K E sends it to the AI", s.name), true));
                }
                s.error = err;
            }
        }
        for i in quiet {
            self.recount(i);
        }
        for id in exited_ok {
            if self.sessions.len() > 1 {
                self.close_session(id);
            }
        }
    }

    /// A terminal's command finished (its shell's OSC 133 marks say so; without them, the output
    /// went quiet a while after Enter, in a plain terminal): its tab shows it if you weren't
    /// looking, and a long one (10 s or more) is announced.
    #[allow(clippy::too_many_arguments)]
    fn watch_command(s: &mut Session, cmd: duet_term::CommandState, last: u64, looking: bool, window_focused: bool, notify: NotifyMode, ctx: &egui::Context, out: &mut PaneOutput) {
        let finished = if cmd.marks {
            s.submitted_at = None;
            let new = cmd.finished > s.seen_finished;
            s.seen_finished = cmd.finished;
            new.then_some((cmd.last_code, cmd.last_ms))
        } else if let Some(at) = s.submitted_at.filter(|_| s.kind == Kind::Terminal) {
            let quiet = now_ms().saturating_sub(last) >= TERMINAL_QUIET_MS;
            let since_enter = at.elapsed().as_millis() as u64;
            if since_enter >= 3000 && quiet && last + since_enter > now_ms() {
                // Printed after Enter, then nothing for a while.
                s.submitted_at = None;
                Some((None, since_enter.saturating_sub(TERMINAL_QUIET_MS)))
            } else {
                ctx.request_repaint_after(Duration::from_millis(500));
                None
            }
        } else {
            s.seen_finished = cmd.finished;
            None
        };
        let Some((code, ms)) = finished else { return };
        if looking {
            return;
        }
        s.done = Some(code);
        if ms < LONG_COMMAND_MS || notify == NotifyMode::Off {
            return;
        }
        let msg = match code {
            Some(0) | None => format!("{}: the command finished", s.name),
            Some(n) => format!("{}: the command failed (exit {n})", s.name),
        };
        if notify == NotifyMode::Desktop || !window_focused {
            crate::os_notify::send("Duet", &msg);
        }
        out.notice = Some((msg, matches!(code, Some(n) if n != 0)));
    }

    // ---- drawing ----

    /// `on_submit` runs when a prompt is submitted to an agent working in the project, before the
    /// Enter reaches it: the turn's snapshot must come before the AI can touch any file.
    pub fn show(&mut self, ui: &mut egui::Ui, focused: bool, events: &[Event], on_submit: &mut dyn FnMut(String)) -> PaneOutput {
        let mut out = PaneOutput::default();
        let cell = self.cell();
        let window_focused = ui.input(|i| i.viewport().focused.unwrap_or(true));
        let menu_was_open = self.menu_open;
        self.header(ui, focused, &cell, events, &mut out);
        let rect = ui.available_rect_before_wrap();
        let pad = 6.0;
        let inner = rect.shrink(pad);
        let cols = ((inner.width() / cell.w).floor() as u16).max(10);
        let rows = ((inner.height() / cell.h).floor() as u16).max(3);
        self.ensure_started(&cell, (cols, rows));
        self.background(focused, window_focused, &mut out);
        let resp = ui.allocate_rect(rect, Sense::click_and_drag());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, c(col::AI_BG));
        if resp.clicked() || resp.drag_started() || resp.secondary_clicked() {
            out.clicked = true;
            self.menu_open = false;
        }
        let Some(s) = self.sessions.get_mut(self.active) else {
            painter.text(rect.center(), Align2::CENTER_CENTER, "No tabs. + opens an agent or a terminal.", FontId::proportional(13.0), c(col::DIM));
            return out;
        };
        s.attention = None;
        s.done = None;
        let Some(t) = s.term.as_mut() else {
            let msg = s.start_error.clone().unwrap_or_default();
            painter.text(rect.center(), Align2::CENTER_CENTER, format!("{msg}\nSet \"ai.command\" in the config (F1 → Open settings)."), FontId::proportional(13.0), c(col::ERROR));
            return out;
        };
        t.resize(cols, rows, cell.w as u16, cell.h as u16);

        // ---- input ---- (the "+" menu takes the keys while it is open)
        if focused && !menu_was_open {
            if matches!(s.kind, Kind::Agent { .. }) && s.cwd == self.root {
                for ev in events {
                    match ev {
                        Event::Text(txt) | Event::Paste(txt) => {
                            s.prompt.push_str(txt);
                            if s.prompt.len() > 2000 {
                                s.prompt = s.prompt.chars().rev().take(500).collect::<Vec<_>>().into_iter().rev().collect();
                            }
                        }
                        Event::Key { key: Key::Backspace, pressed: true, .. } => {
                            s.prompt.pop();
                        }
                        Event::Key { key: Key::Enter, pressed: true, modifiers, .. } if !modifiers.shift && !modifiers.alt => {
                            on_submit(std::mem::take(&mut s.prompt));
                            s.submitted_at = Some(Instant::now());
                            s.quiet_end = None;
                        }
                        _ => {}
                    }
                }
            }
            if s.kind == Kind::Terminal
                && !t.command().marks
                && events.iter().any(|e| matches!(e, Event::Key { key: Key::Enter, pressed: true, .. }))
            {
                s.submitted_at = Some(Instant::now());
            }
            for ev in events {
                if Self::input(t, ev, &mut self.skip_text, &mut out) {
                    s.watch.reset();
                    t.term().lock().scroll_display(Scroll::Bottom);
                }
            }
            // An exited program: Enter starts it again.
            if t.exited().is_some() && events.iter().any(|e| matches!(e, Event::Key { key: Key::Enter, pressed: true, .. })) {
                let (kind, cwd) = (s.kind.clone(), s.cwd.clone());
                match self.spawn(&kind, &cwd, (cols, rows), &cell) {
                    Ok(nt) => self.sessions[self.active].term = Some(nt),
                    Err(e) => out.notice = Some((e, true)),
                }
                return out;
            }
        }
        let s = &mut self.sessions[self.active];
        let t = s.term.as_ref().unwrap();
        let point_at = |p: Pos2, display_offset: usize| -> (Point, Side) {
            let col = ((p.x - inner.left()) / cell.w).max(0.0);
            let row = ((p.y - inner.top()) / cell.h).floor().clamp(0.0, rows as f32 - 1.0) as i32;
            let side = if col.fract() < 0.5 { Side::Left } else { Side::Right };
            (Point::new(Line(row - display_offset as i32), Column((col as usize).min(cols as usize - 1))), side)
        };
        let mods = ui.input(|i| i.modifiers);

        // ---- mouse ----
        {
            let mut term = t.term().lock();
            let offset = term.grid().display_offset();
            let mode = *term.mode();
            let link_click = mods.command || mods.alt;
            // A drag is only recognized once the pointer has moved a few points, so the selection
            // starts where the button went down, not where the pointer is now.
            if resp.drag_started() && !link_click
                && let Some(p) = ui.input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos())
            {
                let (pt, side) = point_at(p, offset);
                term.selection = Some(Selection::new(SelectionType::Simple, pt, side));
                if let Some(now) = resp.interact_pointer_pos()
                    && let Some(sel) = term.selection.as_mut()
                {
                    let (pt, side) = point_at(now, offset);
                    sel.update(pt, side);
                }
            } else if (resp.dragged() || resp.drag_stopped())
                && let (Some(p), Some(sel)) = (ui.input(|i| i.pointer.interact_pos()), term.selection.as_mut())
            {
                // The release frame counts too: the pointer can move and come up in the same
                // frame, and skipping it would copy a selection short of where it was released.
                let (pt, side) = point_at(p, offset);
                sel.update(pt, side);
                if !resp.dragged() {
                } else if p.y > rect.bottom() {
                    term.scroll_display(Scroll::Delta(-1));
                } else if p.y < rect.top() {
                    term.scroll_display(Scroll::Delta(1));
                }
            } else if resp.double_clicked()
                && let Some(p) = resp.interact_pointer_pos()
            {
                let (pt, side) = point_at(p, offset);
                let mut sel = Selection::new(SelectionType::Semantic, pt, side);
                sel.update(pt, side);
                term.selection = Some(sel);
            } else if resp.clicked()
                && let Some(p) = resp.interact_pointer_pos()
            {
                term.selection = None;
                // A CLI that asked for the mouse (claude does) gets the click.
                if !link_click && mode.intersects(TermMode::MOUSE_MODE) && mode.contains(TermMode::SGR_MOUSE) {
                    let (pt, _) = point_at(p, 0);
                    drop(term);
                    t.write(sgr_click(pt.column.0, pt.line.0.max(0) as usize));
                    term = t.term().lock();
                }
                if link_click {
                    let (pt, _) = point_at(p, offset);
                    drop(term);
                    let line = t.screen_row_text((pt.line.0 + offset as i32) as usize);
                    match ai::link_at(&line, pt.column.0, &s.cwd) {
                        Some(TerminalLink::File { path, line, col }) => out.open_file = Some((path, line, col)),
                        Some(TerminalLink::Url(url)) => {
                            // On a server, its localhost is reached through a forwarded port.
                            out.notice = Some(match self.forwards.as_ref().map(|f| f.open_here(&url)) {
                                None => {
                                    open_url(&url);
                                    (format!("Opening {url}"), false)
                                }
                                Some(Ok(here)) => {
                                    open_url(&here);
                                    if here == url { (format!("Opening {url}"), false) } else { (format!("Opening {url} as {here} (forwarded from the server)"), false) }
                                }
                                Some(Err(e)) => (format!("Couldn't forward {url} from the server: {e}"), true),
                            });
                        }
                        None => {}
                    }
                    term = t.term().lock();
                }
            }
            // Ctrl+C belongs to the CLI, so a mouse selection is copied when the button comes up.
            if (resp.drag_stopped() || resp.double_clicked())
                && let Some(text) = term.selection_to_string().filter(|s| !s.is_empty())
            {
                out.notice = Some((format!("Copied {} chars", text.chars().count()), false));
                out.copy = Some(text);
            }
            // Right-click copies the selection, or pastes when nothing is selected.
            if resp.secondary_clicked() {
                match term.selection_to_string().filter(|s| !s.is_empty()) {
                    Some(text) => {
                        out.copy = Some(text);
                        term.selection = None;
                    }
                    None => {
                        drop(term);
                        if let Ok(text) = arboard::Clipboard::new().and_then(|mut cb| cb.get_text()) {
                            t.paste(&text);
                        }
                        term = t.term().lock();
                    }
                }
            }
            // Wheel: the program's own scrolling when it asked for the mouse, arrows in a
            // full-screen program, else the scrollback.
            if resp.hovered() {
                let dy = ui.input(|i| i.smooth_scroll_delta.y);
                let lines = (dy / cell.h).round() as i32;
                if lines != 0 {
                    let mouse = mode.intersects(TermMode::MOUSE_MODE) && mode.contains(TermMode::SGR_MOUSE);
                    if mouse && let Some(p) = resp.hover_pos() {
                        let (pt, _) = point_at(p, 0);
                        drop(term);
                        for _ in 0..lines.unsigned_abs() {
                            t.write(sgr_wheel(lines > 0, pt.column.0, pt.line.0 as usize));
                        }
                    } else if mode.contains(TermMode::ALT_SCREEN) && mode.contains(TermMode::ALTERNATE_SCROLL) {
                        drop(term);
                        t.write(wheel_as_arrows(lines, mode));
                    } else {
                        term.scroll_display(Scroll::Delta(lines));
                    }
                }
                if link_click {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                } else {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::Text);
                }
            }
        }

        // ---- paint ----
        let term = t.term().lock();
        let content = term.renderable_content();
        let offset = content.display_offset as i32;
        let colors = content.colors;
        let selection = content.selection;
        let font = FontId::monospace(FONT_SIZE);
        let bold_font = FontId::new(FONT_SIZE, FontFamily::Name("mono-bold".into()));
        let default_bg = palette::resolve(duet_term::alacritty_terminal::vte::ansi::Color::Named(duet_term::alacritty_terminal::vte::ansi::NamedColor::Background), colors, false);
        let y_of = |line: i32| inner.top() + (line + offset) as f32 * cell.h;
        let x_of = |col: usize| inner.left() + col as f32 * cell.w;
        // Runs of text with one style, drawn as one string.
        struct Run {
            x: f32,
            y: f32,
            text: String,
            fg: Color32,
            bold: bool,
            underline: bool,
            strike: bool,
        }
        let mut runs: Vec<Run> = Vec::new();
        // The cell that would continue the last run.
        let mut expect: Option<(i32, usize)> = None;
        for ind in content.display_iter {
            let (line, colx) = (ind.point.line.0, ind.point.column.0);
            let cell_ = ind.cell;
            if cell_.flags.contains(Flags::WIDE_CHAR_SPACER) {
                continue;
            }
            let bold = cell_.flags.contains(Flags::BOLD);
            let mut fg = palette::resolve(cell_.fg, colors, bold);
            let mut bg = palette::resolve(cell_.bg, colors, false);
            if cell_.flags.contains(Flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }
            if cell_.flags.contains(Flags::DIM) {
                fg = (fg.0 / 3 * 2, fg.1 / 3 * 2, fg.2 / 3 * 2);
            }
            let selected = selection.is_some_and(|r| r.contains(ind.point));
            let wide = cell_.flags.contains(Flags::WIDE_CHAR);
            let x = x_of(colx);
            let y = y_of(line);
            let w = if wide { cell.w * 2.0 } else { cell.w };
            if selected {
                painter.rect_filled(Rect::from_min_size(pos2(x, y), vec2(w, cell.h)), 0.0, c(col::SELECTION_BG));
            } else if bg != default_bg {
                painter.rect_filled(Rect::from_min_size(pos2(x, y), vec2(w, cell.h)), 0.0, Color32::from_rgb(bg.0, bg.1, bg.2));
            }
            if cell_.flags.contains(Flags::HIDDEN) {
                continue;
            }
            let ch = cell_.c;
            let fgc = Color32::from_rgb(fg.0, fg.1, fg.2);
            let underline = cell_.flags.intersects(Flags::ALL_UNDERLINES);
            let strike = cell_.flags.contains(Flags::STRIKEOUT);
            let mut text = String::new();
            text.push(ch);
            if let Some(z) = cell_.zerowidth() {
                text.extend(z);
            }
            // Extend the last run when this cell continues it (same row, next column, same style).
            let single = !wide && text.chars().count() == 1;
            let same_style = runs.last().is_some_and(|r| r.fg == fgc && r.bold == bold && r.underline == underline && r.strike == strike);
            if single && same_style && expect == Some((line, colx)) {
                runs.last_mut().unwrap().text.push_str(&text);
                expect = Some((line, colx + 1));
            } else if ch != ' ' || underline || strike {
                runs.push(Run { x, y, text, fg: fgc, bold, underline, strike });
                expect = single.then_some((line, colx + 1));
            } else {
                expect = None;
            }
        }
        for r in runs {
            let f = if r.bold { bold_font.clone() } else { font.clone() };
            let ty = r.y + (cell.h - FONT_SIZE) / 2.0 - 1.0;
            let galley = painter.layout_no_wrap(r.text.trim_end().to_string(), f, r.fg);
            let width = galley.size().x.max(r.text.chars().count() as f32 * cell.w);
            painter.galley(pos2(r.x, ty), galley, r.fg);
            if r.underline {
                painter.hline(r.x..=r.x + width, r.y + cell.h - 2.0, Stroke::new(1.0, r.fg));
            }
            if r.strike {
                painter.hline(r.x..=r.x + width, r.y + cell.h / 2.0, Stroke::new(1.0, r.fg));
            }
        }
        // Cursor.
        let cur = content.cursor;
        if cur.shape != CursorShape::Hidden && offset == 0 {
            let x = x_of(cur.point.column.0);
            let y = y_of(cur.point.line.0);
            let r = Rect::from_min_size(pos2(x, y), vec2(cell.w, cell.h));
            let cc = c(col::CURSOR);
            if !focused {
                painter.rect_stroke(r, 0.0, Stroke::new(1.0, cc), egui::StrokeKind::Inside);
            } else {
                match cur.shape {
                    CursorShape::Beam => {
                        painter.rect_filled(Rect::from_min_size(r.min, vec2(2.0, cell.h)), 0.0, cc);
                    }
                    CursorShape::Underline => {
                        painter.rect_filled(Rect::from_min_size(pos2(x, y + cell.h - 2.0), vec2(cell.w, 2.0)), 0.0, cc);
                    }
                    CursorShape::HollowBlock => {
                        painter.rect_stroke(r, 0.0, Stroke::new(1.0, cc), egui::StrokeKind::Inside);
                    }
                    _ => {
                        painter.rect_filled(r, 0.0, cc.gamma_multiply(0.7));
                    }
                }
            }
        }
        // Scrolled up: a hint to go back.
        if offset > 0 {
            painter.text(pos2(rect.right() - 10.0, rect.top() + 8.0), Align2::RIGHT_TOP, format!("↑ {offset} lines (type to return)"), FontId::proportional(11.0), c(col::DIM));
        }
        if let Some(code) = t.exited() {
            let msg = match code {
                Some(0) => "Process exited. Press Enter to start it again.".to_string(),
                Some(n) => format!("Process exited with code {n}. Press Enter to start it again."),
                None => "Process ended. Press Enter to start it again.".to_string(),
            };
            let r = Rect::from_min_size(pos2(rect.left(), rect.bottom() - 26.0), vec2(rect.width(), 26.0));
            painter.rect_filled(r, 0.0, c(col::WARN_BAR_BG));
            painter.text(r.left_center() + vec2(10.0, 0.0), Align2::LEFT_CENTER, msg, FontId::proportional(12.5), c(col::WARN));
        }
        out
    }

    /// One input event to the program. Returns whether something was sent.
    fn input(t: &Terminal, ev: &Event, skip_text: &mut bool, out: &mut PaneOutput) -> bool {
        let mac = cfg!(target_os = "macos");
        match ev {
            Event::Text(s) => {
                if std::mem::take(skip_text) {
                    return false;
                }
                t.write(s.as_bytes().to_vec());
                true
            }
            Event::Ime(egui::ImeEvent::Commit(s)) => {
                t.write(s.as_bytes().to_vec());
                true
            }
            Event::Paste(s) => {
                t.paste(s);
                true
            }
            // ⌘C on a Mac copies; elsewhere Ctrl+C (which egui reads as Copy) copies a selection
            // when there is one, and interrupts the program otherwise.
            Event::Copy => {
                let sel = t.term().lock().selection_to_string().filter(|s| !s.is_empty());
                match sel {
                    Some(s) => {
                        out.copy = Some(s);
                        t.term().lock().selection = None;
                        false
                    }
                    None if !mac => {
                        t.write(vec![0x03]);
                        true
                    }
                    None => false,
                }
            }
            Event::Cut => {
                if !mac {
                    t.write(vec![0x18]);
                    return true;
                }
                false
            }
            Event::Key { key, pressed: true, modifiers, .. } => {
                *skip_text = false;
                // ⌘ keys are the app's (⌘V pastes, ⌘K clears like Terminal.app); never sent.
                if modifiers.mac_cmd {
                    if *key == Key::K {
                        t.write(b"\x0c".to_vec());
                        t.term().lock().grid_mut().clear_history();
                        return true;
                    }
                    return false;
                }
                let Some(tk) = term_key(*key) else { return false };
                let m = Mods { ctrl: modifiers.ctrl, alt: modifiers.alt, shift: modifiers.shift };
                let mode = t.mode();
                match encode(tk, m, mode) {
                    Some(bytes) => {
                        if m.alt && matches!(tk, TermKey::Char(_)) {
                            *skip_text = true;
                        }
                        t.write(bytes);
                        true
                    }
                    None => false,
                }
            }
            _ => false,
        }
    }

    fn header(&mut self, ui: &mut egui::Ui, focused: bool, cell: &Cell, events: &[Event], out: &mut PaneOutput) {
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), crate::style::HEADER_H), Sense::hover());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, c(col::PANEL_BG));
        painter.hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, if focused { c(col::BORDER_FOCUSED) } else { c(col::DIVIDER) }));
        let mut activate = None;
        let mut close = None;
        let mut restart = None;
        let n_tabs = self.sessions.len();
        // Short of room, the tabs farthest from the active one show only their icon and status
        // dot; "+" (and "Fix with AI") always keep their place.
        const GAP: f32 = 4.0;
        const COMPACT_W: f32 = 34.0;
        let fix_w = if self.sessions.get(self.active).is_some_and(|s| s.error.is_some()) { 122.0 } else { 0.0 };
        let strip = Rect::from_min_max(pos2(rect.left() + 8.0, rect.top()), pos2((rect.right() - fix_w - 34.0).max(rect.left() + 8.0), rect.bottom()));
        let extra = |s: &Session| 30.0 + 14.0 + if matches!(s.kind, Kind::Service { .. }) { 22.0 } else { 0.0 } + 26.0;
        let galleys: Vec<_> = self
            .sessions
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let color = if i == self.active { c(col::TEXT) } else { c(col::DIM) };
                let mut job = egui::text::LayoutJob::simple_singleline(s.label(), FontId::proportional(12.5), color);
                // A title longer than the whole strip ends in "…".
                job.wrap = egui::text::TextWrapping::truncate_at_width((strip.width() - extra(s) - GAP).max(24.0));
                painter.layout_job(job)
            })
            .collect();
        let full: Vec<f32> = self.sessions.iter().zip(&galleys).map(|(s, g)| extra(s) + g.size().x + GAP).collect();
        let compact = crate::tab_fit::compact_tabs(&full, &vec![COMPACT_W + GAP; n_tabs], Some(self.active), strip.width());
        let widths: Vec<f32> = full.iter().zip(&compact).map(|(w, small)| if *small { COMPACT_W + GAP } else { *w }).collect();
        let mut x = strip.left() - crate::tab_fit::strip_offset(&widths, self.active, strip.width());
        let tabs_end = (x + widths.iter().sum::<f32>()).min(strip.right());
        let header_painter = painter;
        let painter = ui.painter_at(strip);
        for ((i, s), galley) in self.sessions.iter().enumerate().zip(galleys) {
            let active = i == self.active;
            // Activity: working (green), finished while away (clay), asks you (amber), error, stopped.
            let (dot, tip) = if s.error.is_some() {
                (col::ERROR, "The terminal shows an error")
            } else if s.attention == Some(StretchEnd::Waiting) {
                (col::WARN, "Waiting for your answer")
            } else if s.attention.is_some() {
                (col::ACCENT, "Finished: new output")
            } else if let Some(code) = s.done {
                match code {
                    Some(0) | None => (col::ACCENT, "The command finished"),
                    Some(_) => (col::ERROR, "The command failed"),
                }
            } else if s.running() && !s.is_agent() && s.term.as_ref().is_some_and(|t| t.command().marks && t.command().running_since.is_none()) {
                (col::DIM, "At the prompt")
            } else if s.running() {
                (col::OK, "Running")
            } else {
                (col::GUTTER_FG, "Stopped")
            };
            // Inside the chip: kind icon, title, status dot, ↻ (a dev server's), ×.
            let service = matches!(s.kind, Kind::Service { .. });
            let small = compact[i];
            let w = widths[i] - GAP;
            let tab = Rect::from_min_size(pos2(x, rect.top() + 5.0), vec2(w, rect.height() - 10.0));
            let label_x = tab.left() + 30.0;
            let dot_c = if small { tab.center() + vec2(10.0, -7.0) } else { pos2(label_x + galley.size().x + 9.0, tab.center().y) };
            let restart_rect = (service && !small).then(|| Rect::from_center_size(pos2(dot_c.x + 17.0, tab.center().y), vec2(18.0, 18.0)));
            let close_rect = Rect::from_center_size(pos2(tab.right() - 12.0, tab.center().y), vec2(16.0, 16.0));
            let pointer = ui.input(|i| i.pointer.hover_pos());
            // The last tab has no ×: restart it instead (Enter, once it exits).
            let one = n_tabs < 2;
            // An icon-only tab has neither × nor ↻: a click shows it in full, a middle-click closes it.
            let over_close = !one && !small && pointer.is_some_and(|p| close_rect.contains(p));
            let over_restart = restart_rect.is_some_and(|r| pointer.is_some_and(|p| r.contains(p)));
            let tip = if over_restart { "Restart the dev server" } else if over_close { "Close" } else { tip };
            let tip = if small { format!("{}\n{tip}", s.label()) } else { tip.to_string() };
            let resp = ui.interact(tab.intersect(strip), ui.scope_id().with(("ai-tab", s.id)), Sense::click()).on_hover_text(tip);
            if active {
                painter.rect_filled(tab, crate::style::RADIUS_CHIP, c(col::TAB_ACTIVE_BG));
            } else if resp.hovered() {
                painter.rect_filled(tab, crate::style::RADIUS_CHIP, c(col::CURRENT_LINE_BG));
            }
            let text_color = if active { c(col::TEXT) } else { c(col::DIM) };
            painter.text(pos2(tab.left() + if small { w / 2.0 } else { 17.0 }, tab.center().y), Align2::CENTER_CENTER, s.kind.icon(), FontId::monospace(13.0), text_color);
            if !small {
                painter.galley(pos2(label_x, tab.center().y - galley.size().y / 2.0), galley, text_color);
            }
            painter.circle_filled(dot_c, 3.5, c(dot));
            // A dev server's tab: ↻ restarts it (a fresh shell running its command again).
            if let Some(r) = restart_rect
                && (active || resp.hovered())
            {
                if over_restart {
                    painter.rect_filled(r, crate::style::RADIUS_CONTROL, c(col::HOVER_BG));
                }
                painter.text(r.center(), Align2::CENTER_CENTER, crate::style::icon::REFRESH, FontId::monospace(12.0), c(if over_restart { col::TEXT } else { col::DIM }));
            }
            if (resp.hovered() || active) && !one && !small {
                if over_close {
                    painter.rect_filled(close_rect, crate::style::RADIUS_CONTROL, c(col::HOVER_BG));
                }
                painter.text(close_rect.center(), Align2::CENTER_CENTER, crate::style::icon::CLOSE, FontId::monospace(12.0), c(if over_close { col::TEXT } else { col::DIM }));
            }
            if resp.clicked() {
                if over_close {
                    close = Some(i)
                } else if over_restart {
                    restart = Some(i)
                } else {
                    activate = Some(i)
                }
            }
            if resp.middle_clicked() && !one {
                close = Some(i);
            }
            x += w + GAP;
        }
        let painter = header_painter;
        // "+": new agent / terminal / dev server.
        let plus = Rect::from_min_size(pos2(tabs_end + 2.0, rect.top() + 5.0), vec2(26.0, rect.height() - 10.0));
        let plus_resp = ui.interact(plus, ui.scope_id().with("ai-plus"), Sense::click()).on_hover_text("New agent, terminal or dev server");
        if plus_resp.hovered() || self.menu_open {
            painter.rect_filled(plus, crate::style::RADIUS_CHIP, c(col::HOVER_BG));
        }
        painter.text(plus.center(), Align2::CENTER_CENTER, crate::style::icon::ADD, FontId::monospace(14.0), c(if plus_resp.hovered() { col::TEXT } else { col::DIM }));
        if plus_resp.clicked() {
            if self.menu_open {
                self.menu_open = false;
            } else {
                self.open_menu();
            }
        }
        // ✗ Fix with AI on a terminal showing an error.
        if self.sessions.get(self.active).is_some_and(|s| s.error.is_some()) {
            let fix = Rect::from_min_size(pos2(rect.right() - 118.0, rect.top() + 6.0), vec2(110.0, rect.height() - 12.0));
            let r = ui.interact(fix, ui.scope_id().with("ai-fix"), Sense::click());
            painter.rect_filled(fix, crate::style::RADIUS_CHIP, c(if r.hovered() { col::AI_REVIEW_BG } else { col::SEGMENT_BG }));
            painter.text(fix.center(), Align2::CENTER_CENTER, format!("{}  Fix with AI", crate::style::icon::SPARKLE), FontId::proportional(12.0), c(col::AI_EDIT));
            if r.clicked() {
                out.run_command = Some("ai.fixTerminalError");
            }
        }
        if let Some(i) = activate {
            self.active = i;
            out.clicked = true;
        }
        if let Some(i) = close
            && let Some(s) = self.sessions.get(i)
        {
            // The app closes it: the last agent stays, a worktree agent's worktree is asked about.
            out.close_worktree = Some(s.id);
        }
        if let Some(i) = restart {
            self.restart_session(i);
        }
        if self.menu_open {
            self.menu(ui, plus, cell, if focused { events } else { &[] });
        }
    }

    /// The "+" menu: agents, a terminal, and the project's dev servers, in sections. Arrows and
    /// Enter pick, Escape closes.
    fn menu(&mut self, ui: &mut egui::Ui, plus: Rect, cell: &Cell, events: &[Event]) {
        use crate::style::icon;
        let mac = cfg!(target_os = "macos");
        let keys = |combo: &str| duet_core::keymap::pretty_keys(combo, mac);
        // (section, icon, label, detail, hint, running, action)
        let mut items: Vec<(&str, &str, String, String, String, bool, Action)> = vec![];
        let agent_detail = |cmd: &str, args: &[String]| if args.is_empty() { cmd.to_string() } else { format!("{cmd} {}", args.join(" ")) };
        // Each agent CLI, in the project or in a new git worktree (as copane).
        let base = |cmd: &str| Path::new(cmd).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| cmd.to_string());
        let mut choices: Vec<(String, String, Vec<String>)> = vec![(base(&self.config.command), self.config.command.clone(), self.config.args.clone())];
        choices.extend(self.config.agents.iter().map(|a| (a.name.clone(), a.command.clone(), a.args.clone())));
        for (i, (name, cmd, args)) in choices.iter().enumerate().filter(|_| !self.run_only) {
            let label = if i == 0 { display_name(cmd) } else { name.clone() };
            let hint = if i == 0 { keys("ctrl+alt+n") } else { String::new() };
            items.push(("AGENTS", icon::ROBOT, label, agent_detail(cmd, args), hint, false, Action::Agent(cmd.clone(), args.clone())));
            if self.repo.is_some() {
                let detail = "Its own branch and folder; review & merge its work after".to_string();
                items.push(("AGENTS", icon::BRANCH, duet_core::worktree::msg::new_in_worktree(name), detail, String::new(), false, Action::AgentWorktree(name.clone(), cmd.clone(), args.clone())));
            }
        }
        // Worktrees left from before (their tab closed, or Duet restarted): open one again.
        let names: Vec<&str> = choices.iter().map(|c| c.0.as_str()).collect();
        // (Looked up a moment ago: one opened since is left out.)
        let leftovers: Vec<_> = self.leftovers.iter().filter(|l| !self.sessions.iter().any(|s| s.branch.as_deref() == Some(l.branch.as_str()))).cloned().collect();
        for l in if self.run_only { vec![] } else { leftovers } {
            let (name, cmd, args) = &choices[duet_core::worktree::resume_choice(&l.slug, &names)];
            let label = duet_core::worktree::msg::resume(name, &l.branch);
            let action = Action::Resume { name: name.clone(), command: cmd.clone(), args: duet_core::worktree::resume_args(cmd, args), leftover: l.clone() };
            items.push(("AGENTS", icon::HISTORY, label, l.path.display().to_string(), String::new(), false, action));
        }
        if !self.run_only {
            items.push(("TERMINAL", icon::TERMINAL, "New terminal".into(), String::new(), keys("alt+`"), false, Action::Terminal));
        }
        for s in self.services.clone().unwrap_or_default() {
            let running = self.sessions.iter().any(|o| matches!(&o.kind, Kind::Service { command } if *command == s.command) && o.cwd == s.cwd);
            items.push(("DEV SERVERS", icon::PLAY, s.name.clone(), s.command.clone(), String::new(), running, Action::Service(s)));
        }
        let n = items.len();
        self.menu_sel = self.menu_sel.min(n.saturating_sub(1));
        let mut chosen = None;
        let mut close = false;
        for ev in events {
            if let Event::Key { key, pressed: true, .. } = ev {
                match key {
                    Key::ArrowDown => self.menu_sel = (self.menu_sel + 1) % n,
                    Key::ArrowUp => self.menu_sel = (self.menu_sel + n - 1) % n,
                    Key::Enter => chosen = Some(self.menu_sel),
                    Key::Escape => close = true,
                    _ => {}
                }
            }
        }
        let at = plus.left_bottom() + vec2(0.0, 4.0);
        let w = 224.0;
        let screen = ui.ctx().content_rect();
        let at = pos2(at.x.min(screen.right() - w - 8.0), at.y);
        let area = egui::Area::new(ui.scope_id().with("ai-menu")).order(egui::Order::Foreground).fixed_pos(at).show(ui.ctx(), |ui| {
            egui::Frame::popup(ui.style())
                .fill(c(col::RAISED_BG))
                .stroke(Stroke::new(1.0, c(col::BORDER)))
                .corner_radius(crate::style::RADIUS_POPUP)
                .inner_margin(egui::Margin::same(4))
                .show(ui, |ui| {
                    ui.set_width(w - 8.0);
                    ui.spacing_mut().item_spacing.y = 0.0;
                    let mut section = "";
                    for (i, (sec, glyph, label, detail, hint, running, _)) in items.iter().enumerate() {
                        if *sec != section {
                            if !section.is_empty() {
                                ui.add_space(3.0);
                                let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
                                ui.painter().hline(r.x_range(), r.center().y, Stroke::new(1.0, c(col::DIVIDER)));
                                ui.add_space(3.0);
                            }
                            section = sec;
                            let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::hover());
                            ui.painter().text(r.left_center() + vec2(8.0, 0.0), Align2::LEFT_CENTER, *sec, FontId::proportional(10.0), c(col::HEADER_FG));
                        }
                        let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::click());
                        let resp = if detail.is_empty() { resp } else { resp.on_hover_text(detail.as_str()) };
                        if resp.hovered() && ui.input(|inp| inp.pointer.delta() != egui::Vec2::ZERO) {
                            self.menu_sel = i;
                        }
                        let sel = self.menu_sel == i;
                        if sel {
                            ui.painter().rect_filled(r, crate::style::RADIUS_CONTROL, c(col::SELECTION_BG));
                        }
                        let icon_color = if *running { c(col::OK) } else if sel { c(col::TEXT) } else { c(col::DIM) };
                        ui.painter().text(pos2(r.left() + 16.0, r.center().y), Align2::CENTER_CENTER, *glyph, FontId::monospace(14.0), icon_color);
                        let hint_w = if hint.is_empty() { 0.0 } else { ui.painter().layout_no_wrap(hint.clone(), FontId::proportional(11.5), c(col::DIM)).size().x + 12.0 };
                        let max_chars = ((r.right() - r.left() - 32.0 - hint_w) / 7.0).max(6.0) as usize;
                        let title = if *running { format!("{label} · running") } else { label.clone() };
                        ui.painter().text(pos2(r.left() + 32.0, r.center().y), Align2::LEFT_CENTER, elide(&title, max_chars as f32, 1.0), FontId::proportional(13.0), c(col::TEXT));
                        if !hint.is_empty() {
                            ui.painter().text(r.right_center() - vec2(8.0, 0.0), Align2::RIGHT_CENTER, hint, FontId::proportional(11.5), c(col::DIM));
                        }
                        if resp.clicked() {
                            chosen = Some(i);
                        }
                    }
                });
        });
        // A click outside closes the menu (the "+" itself toggles it).
        let outside = ui.input(|i| i.pointer.any_click() && i.pointer.interact_pos().is_some_and(|p| !area.response.rect.contains(p) && !plus.contains(p)));
        if (outside || close) && chosen.is_none() {
            self.menu_open = false;
        }
        if let Some(i) = chosen {
            self.menu_open = false;
            let size = self.current_size();
            self.started = true;
            match items.swap_remove(i).6 {
                Action::Agent(cmd, args) => self.add_agent(cmd, args, size, cell),
                Action::AgentWorktree(name, cmd, args) => self.new_worktree_agent(name, cmd, args),
                Action::Resume { name, command, args, leftover } => {
                    self.add(name, Kind::Agent { command, args, claude_session: None }, leftover.cwd.clone(), size, cell);
                    if let Some(s) = self.sessions.last_mut() {
                        s.branch = Some(leftover.branch.clone());
                        s.worktree = Some(leftover.path.clone());
                    }
                    self.recount(self.sessions.len() - 1);
                }
                Action::Terminal => {
                    let n = self.sessions.iter().filter(|s| s.kind == Kind::Terminal).count();
                    let name = if n == 0 { "terminal".to_string() } else { format!("terminal {}", n + 1) };
                    self.add(name, Kind::Terminal, self.root.clone(), size, cell);
                }
                Action::Service(s) => {
                    // Running already: show its tab instead of a second copy.
                    if let Some(i) = self.sessions.iter().position(|o| matches!(&o.kind, Kind::Service { command } if *command == s.command) && o.cwd == s.cwd) {
                        self.active = i;
                    } else {
                        self.add(s.name.clone(), Kind::Service { command: s.command.clone() }, s.cwd.clone(), size, cell);
                    }
                }
            }
        }
    }

    /// "New X in a git worktree": a worktree and branch made on a thread, then the agent's tab.
    fn new_worktree_agent(&mut self, name: String, command: String, args: Vec<String>) {
        let Some(repo) = self.repo.clone() else { return };
        let start = self.sessions.iter().filter(|s| s.name == name || s.name.starts_with(&format!("{name} "))).count() + 1;
        let spot = duet_core::worktree::next_worktree(&repo, &self.root, &name, start);
        self.pending_notice = Some((duet_core::worktree::msg::creating(&spot.path), false));
        let (tx, root, ctx) = (self.wt_tx.clone(), self.root.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let msg = match duet_core::worktree::create_agent_worktree(&repo, &root, &name, start) {
                Ok(spot) => WtMsg::Created { name, command, args, spot },
                Err(e) => WtMsg::Failed(e),
            };
            let _ = tx.send(msg);
            ctx.request_repaint();
        });
    }

    /// Count a worktree agent's changed files (on a thread) for its tab.
    fn recount(&mut self, i: usize) {
        let Some(s) = self.sessions.get(i) else { return };
        let (Some(repo), Some(branch), Some(dir)) = (self.repo.clone(), s.branch.clone(), s.worktree_dir()) else { return };
        let (id, tx, ctx) = (s.id, self.wt_tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            if let Some(n) = duet_core::worktree::changed_count(&repo, &dir, &branch) {
                let _ = tx.send(WtMsg::Count { id, n });
                ctx.request_repaint();
            }
        });
    }

    /// Recount a session's changes (after a merge kept its worktree).
    pub fn recount_session(&mut self, id: u64) {
        if let Some(i) = self.sessions.iter().position(|s| s.id == id) {
            self.recount(i);
        }
    }

    /// Stop a tab's program, keeping the tab (before its worktree is merged or removed).
    pub fn stop_session(&mut self, id: u64) {
        if let Some(t) = self.sessions.iter().find(|s| s.id == id).and_then(|s| s.term.as_ref()) {
            t.kill();
        }
    }

    /// A fresh program in tab `i` (a dev server's ↻): its shell restarts and runs the command again.
    pub fn restart_session(&mut self, i: usize) {
        let cell = self.cell();
        let Some(s) = self.sessions.get(i) else { return };
        let size = s.term.as_ref().map_or((100, 30), |t| (t.cols, t.rows));
        if let Some(t) = &s.term {
            t.kill();
        }
        let (kind, cwd) = (s.kind.clone(), s.cwd.clone());
        let res = self.spawn(&kind, &cwd, size, &cell);
        let s = &mut self.sessions[i];
        match res {
            Ok(t) => {
                s.term = Some(t);
                s.error = None;
                s.started_at = Instant::now();
            }
            Err(e) => s.start_error = Some(e),
        }
    }

    /// Close a tab by id.
    pub fn close_session(&mut self, id: u64) {
        if let Some(i) = self.sessions.iter().position(|s| s.id == id) {
            self.active = i;
            self.close_active();
        }
    }

    pub fn repo(&self) -> Option<&duet_core::git::GitRepo> {
        self.repo.as_ref()
    }

    /// The menu with just the project's dev servers. Err: there are none.
    pub fn open_run(&mut self) -> Result<(), &'static str> {
        // Usually looked up already (see refresh_menu_data); the first time, now.
        let services = match self.services.clone() {
            Some(s) => {
                self.refresh_menu_data();
                s
            }
            None => ai::services_for(&self.fs, &self.root, &self.config.services),
        };
        if services.is_empty() {
            return Err("No dev servers found: add a \"dev\" script to a package.json, or list them in the config (\"ai\": { \"services\": [...] })");
        }
        self.services = Some(services);
        self.menu_open = true;
        self.run_only = true;
        self.menu_sel = 0;
        Ok(())
    }

    pub fn open_menu(&mut self) {
        self.run_only = false;
        self.menu_open = true;
        self.menu_sel = 0;
        // Shown from what was looked up last; fresh ones replace them in a moment.
        self.refresh_menu_data();
    }
}

/// Watches the agents on a thread, so "finished" / "waiting" still reaches you while the window
/// draws no frames: macOS gives a minimized or hidden window none, and the pane's own watch only
/// runs in a frame. It sends the system notification only then; drawing resumes, the pane shows
/// the notice and doesn't send the notification again.
struct Sentinel {
    shared: Arc<SentinelShared>,
    ids: Vec<u64>,
}

struct SentinelShared {
    stop: AtomicBool,
    /// When the pane last ran (ms since the epoch).
    last_frame: AtomicU64,
    agents: Mutex<Vec<(u64, String, duet_term::WatchHandle)>>,
    /// Stretches already announced: session id -> the output time they ended at.
    sent: Mutex<HashMap<u64, u64>>,
}

/// The pane stopped running for this long: the window draws no frames.
const STALLED_MS: u64 = 1200;

/// A plain terminal (no OSC 133 marks): its command is taken as finished after this much quiet.
const TERMINAL_QUIET_MS: u64 = 2000;
/// A terminal command that ran this long is announced when it ends (a notice, a notification).
const LONG_COMMAND_MS: u64 = 10_000;

impl Sentinel {
    fn start(mode: NotifyMode, ctx: egui::Context) -> Self {
        let shared = Arc::new(SentinelShared {
            stop: AtomicBool::new(false),
            last_frame: AtomicU64::new(now_ms()),
            agents: Mutex::new(vec![]),
            sent: Mutex::new(HashMap::new()),
        });
        if mode != NotifyMode::Off {
            let sh = shared.clone();
            let _ = std::thread::Builder::new().name("duet-agent-watch".into()).spawn(move || Self::run(&sh, &ctx));
        }
        Self { shared, ids: vec![] }
    }

    fn run(sh: &SentinelShared, ctx: &egui::Context) {
        let mut watches: HashMap<u64, AgentWatch> = HashMap::new();
        while !sh.stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(300));
            let now = now_ms();
            let stalled = now.saturating_sub(sh.last_frame.load(Ordering::Relaxed)) > STALLED_MS;
            let agents = sh.agents.lock().unwrap().clone();
            watches.retain(|id, _| agents.iter().any(|a| a.0 == *id));
            for (id, name, h) in &agents {
                if h.exited() {
                    continue;
                }
                // new(), not default(): a fresh watch has nothing to report yet.
                #[allow(clippy::unwrap_or_default)]
                let w = watches.entry(*id).or_insert_with(AgentWatch::new);
                let last = h.last_output_ms();
                w.output_at(last);
                let Some(end) = w.tick(now, || h.screen_text()) else { continue };
                if end == StretchEnd::Idle || !stalled {
                    continue;
                }
                let msg = if end == StretchEnd::Waiting { format!("{name} is waiting for your answer") } else { format!("{name} finished") };
                crate::os_notify::send("Duet", &msg);
                sh.sent.lock().unwrap().insert(*id, last);
                ctx.request_repaint();
            }
        }
    }

    /// Every frame: the pane runs, and these are its agents.
    fn frame(&mut self, sessions: &[Session]) {
        self.shared.last_frame.store(now_ms(), Ordering::Relaxed);
        let ids: Vec<u64> = sessions.iter().filter(|s| s.is_agent() && s.term.is_some()).map(|s| s.id).collect();
        if ids != self.ids {
            let list = sessions.iter().filter(|s| s.is_agent()).filter_map(|s| s.term.as_ref().map(|t| (s.id, s.name.clone(), t.watch_handle()))).collect();
            *self.shared.agents.lock().unwrap() = list;
            self.ids = ids;
        }
    }

    fn already_sent(&self, id: u64, last_output: u64) -> bool {
        self.shared.sent.lock().unwrap().get(&id) == Some(&last_output)
    }
}

impl Drop for Sentinel {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
    }
}

enum Action {
    Agent(String, Vec<String>),
    /// (name, command, args): a new agent in its own git worktree.
    AgentWorktree(String, String, Vec<String>),
    Resume { name: String, command: String, args: Vec<String>, leftover: duet_core::worktree::Leftover },
    Terminal,
    Service(Service),
}

/// "claude" → "Claude", "/opt/bin/codex" → "Codex".
fn display_name(cmd: &str) -> String {
    let base = cmd.rsplit(['/', '\\']).next().unwrap_or(cmd);
    let mut ch = base.chars();
    ch.next().map(|f| f.to_uppercase().collect::<String>() + ch.as_str()).unwrap_or_default()
}

/// Cut text to about `width` points (monospace, `char_w` each) with an ellipsis.
fn elide(text: &str, width: f32, char_w: f32) -> String {
    let max = (width / char_w).floor().max(4.0) as usize;
    if text.chars().count() <= max { text.to_string() } else { text.chars().take(max - 1).collect::<String>() + "…" }
}

fn term_key(k: Key) -> Option<TermKey> {
    Some(match k {
        Key::Enter => TermKey::Enter,
        Key::Backspace => TermKey::Backspace,
        Key::Tab => TermKey::Tab,
        Key::Escape => TermKey::Escape,
        Key::ArrowUp => TermKey::Up,
        Key::ArrowDown => TermKey::Down,
        Key::ArrowLeft => TermKey::Left,
        Key::ArrowRight => TermKey::Right,
        Key::Home => TermKey::Home,
        Key::End => TermKey::End,
        Key::PageUp => TermKey::PageUp,
        Key::PageDown => TermKey::PageDown,
        Key::Insert => TermKey::Insert,
        Key::Delete => TermKey::Delete,
        Key::F1 => TermKey::F(1),
        Key::F2 => TermKey::F(2),
        Key::F3 => TermKey::F(3),
        Key::F4 => TermKey::F(4),
        Key::F5 => TermKey::F(5),
        Key::F6 => TermKey::F(6),
        Key::F7 => TermKey::F(7),
        Key::F8 => TermKey::F(8),
        Key::F9 => TermKey::F(9),
        Key::F10 => TermKey::F(10),
        Key::F11 => TermKey::F(11),
        Key::F12 => TermKey::F(12),
        Key::Space => TermKey::Char(' '),
        other => {
            let name = crate::keys::key_name(other);
            let mut chars = name.chars();
            let ch = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            TermKey::Char(ch)
        }
    })
}

pub fn open_url(url: &str) {
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(url).spawn();
    #[cfg(target_os = "windows")]
    let _ = std::process::Command::new("explorer").arg(url).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
}
