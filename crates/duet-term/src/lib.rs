//! duet-term: a program running in a pseudo-terminal, emulated with alacritty_terminal.
//! UI-free: the app draws `Term`'s grid and feeds input through `Terminal::write`.
//! Port of copane's `ai/AgentProcess.ts` plus the emulator OpenTUI gave it.

pub mod input;
pub mod palette;
mod shell;

pub use shell::{ShellCommand, shell_command};

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::{Config, Term, TermMode, test::TermSize};
use alacritty_terminal::tty;
use std::borrow::Cow;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

pub use alacritty_terminal;

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// What happened in the terminal that the UI cares about, shared with the PTY thread.
#[derive(Default)]
struct Shared {
    sender: Mutex<Option<EventLoopSender>>,
    title: Mutex<Option<String>>,
    exit: Mutex<Option<Option<i32>>>,
    bell: AtomicBool,
    /// OSC 52: text the program asked to put on the clipboard.
    clipboard: Mutex<Option<String>>,
    /// When the program last printed something (ms since the epoch).
    last_output: AtomicU64,
    wakeup: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    /// What the shell's OSC 133 marks said about its commands.
    command: Mutex<CommandState>,
}

/// A shell's commands, as its OSC 133 marks tell them (see `shell_command`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CommandState {
    /// The shell sends the marks (without them the rest stays empty).
    pub marks: bool,
    /// When the running command started (ms since the epoch); `None` at the prompt.
    pub running_since: Option<u64>,
    /// How many commands have finished so far.
    pub finished: u64,
    /// The last finished command's exit code, and how long it ran (ms).
    pub last_code: Option<i32>,
    pub last_ms: u64,
}

impl Shared {
    fn apply(&self, marks: &[shell::Mark]) {
        let now = now_ms();
        let mut c = self.command.lock().unwrap();
        for m in marks {
            c.marks = true;
            match *m {
                shell::Mark::Prompt => {}
                shell::Mark::Start => c.running_since = Some(now),
                shell::Mark::Done(code) => {
                    if let Some(since) = c.running_since.take() {
                        c.finished += 1;
                        c.last_code = code;
                        c.last_ms = now.saturating_sub(since);
                    }
                }
            }
        }
    }

    fn write(&self, s: String) {
        if let Some(tx) = self.sender.lock().unwrap().as_ref() {
            let _ = tx.send(Msg::Input(Cow::Owned(s.into_bytes())));
        }
    }
}

#[derive(Clone)]
pub struct Listener(Arc<Shared>);

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        let s = &self.0;
        match event {
            Event::Wakeup => {
                s.last_output.store(now_ms(), Ordering::Relaxed);
                if let Some(f) = s.wakeup.lock().unwrap().as_ref() {
                    f();
                }
            }
            Event::PtyWrite(text) => s.write(text),
            Event::Title(t) => *s.title.lock().unwrap() = Some(t),
            Event::ResetTitle => *s.title.lock().unwrap() = None,
            Event::Bell => s.bell.store(true, Ordering::Relaxed),
            Event::ClipboardStore(_, text) => *s.clipboard.lock().unwrap() = Some(text),
            Event::ColorRequest(i, reply) => {
                let (r, g, b) = palette::default_rgb(i);
                s.write(reply(alacritty_terminal::vte::ansi::Rgb { r, g, b }));
            }
            Event::ChildExit(status) => {
                *s.exit.lock().unwrap() = Some(status.code());
                if let Some(f) = s.wakeup.lock().unwrap().as_ref() {
                    f();
                }
            }
            Event::Exit => {
                let mut e = s.exit.lock().unwrap();
                if e.is_none() {
                    *e = Some(None);
                }
            }
            _ => {}
        }
    }
}

pub struct SpawnOptions {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: HashMap<String, String>,
    pub cols: u16,
    pub rows: u16,
    pub cell_width: u16,
    pub cell_height: u16,
    /// Scrollback lines.
    pub scrollback: usize,
    /// Called from the PTY thread on new output (request a repaint).
    pub on_wakeup: Box<dyn Fn() + Send + Sync>,
}

pub struct Terminal {
    term: Arc<FairMutex<Term<Listener>>>,
    shared: Arc<Shared>,
    sender: EventLoopSender,
    pub cols: u16,
    pub rows: u16,
    pid: u32,
}

/// Resolve a command on PATH (or as a path). `None` when not found.
pub fn which(command: &str, cwd: &std::path::Path) -> Option<PathBuf> {
    let p = std::path::Path::new(command);
    if command.contains('/') {
        let abs = if p.is_absolute() { p.to_path_buf() } else { cwd.join(p) };
        return abs.is_file().then_some(abs);
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(command)).find(|c| is_executable(c))
}

fn is_executable(p: &std::path::Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        p.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        p.is_file()
    }
}

/// The user's login shell.
pub fn user_shell() -> String {
    std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/sh".into())
}

impl Terminal {
    pub fn spawn(opts: SpawnOptions) -> std::io::Result<Terminal> {
        let shared = Arc::new(Shared::default());
        *shared.wakeup.lock().unwrap() = Some(opts.on_wakeup);
        let listener = Listener(Arc::clone(&shared));
        let config = Config { scrolling_history: opts.scrollback, ..Config::default() };
        let size = TermSize::new(opts.cols.max(2) as usize, opts.rows.max(1) as usize);
        let term = Arc::new(FairMutex::new(Term::new(config, &size, listener.clone())));
        let mut env = opts.env;
        env.insert("TERM".into(), "xterm-256color".into());
        env.insert("COLORTERM".into(), "truecolor".into());
        env.insert("TERM_PROGRAM".into(), "duet".into());
        let window_size = WindowSize { num_lines: opts.rows.max(1), num_cols: opts.cols.max(2), cell_width: opts.cell_width, cell_height: opts.cell_height };
        let pty_opts = tty::Options {
            shell: Some(tty::Shell::new(opts.program, opts.args)),
            working_directory: Some(opts.cwd),
            drain_on_exit: true,
            env,
            #[cfg(target_os = "windows")]
            escape_args: true,
        };
        let pty = tty::new(&pty_opts, window_size, 0)?;
        #[cfg(unix)]
        let pid = pty.child().id();
        #[cfg(not(unix))]
        let pid = 0;
        // The PTY's output is read through the OSC 133 scanner on its way to the emulator.
        #[cfg(unix)]
        let pty = tee::TeePty::new(pty, Arc::clone(&shared))?;
        let event_loop = EventLoop::new(Arc::clone(&term), listener, pty, true, false)?;
        let sender = event_loop.channel();
        *shared.sender.lock().unwrap() = Some(sender.clone());
        event_loop.spawn();
        Ok(Terminal { term, shared, sender, cols: opts.cols.max(2), rows: opts.rows.max(1), pid })
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn term(&self) -> &Arc<FairMutex<Term<Listener>>> {
        &self.term
    }

    pub fn mode(&self) -> TermMode {
        *self.term.lock().mode()
    }

    pub fn write(&self, bytes: impl Into<Vec<u8>>) {
        let _ = self.sender.send(Msg::Input(Cow::Owned(bytes.into())));
    }

    /// Text as the program would get it from a paste: bracketed when it asked for that, so
    /// newlines don't submit.
    pub fn paste(&self, text: &str) {
        let text = text.replace("\r\n", "\n").replace('\n', "\r");
        if self.mode().contains(TermMode::BRACKETED_PASTE) {
            self.write(format!("\x1b[200~{}\x1b[201~", text.replace('\x1b', "")));
        } else {
            self.write(text);
        }
    }

    pub fn resize(&mut self, cols: u16, rows: u16, cell_width: u16, cell_height: u16) {
        let (cols, rows) = (cols.max(2), rows.max(1));
        if cols == self.cols && rows == self.rows {
            return;
        }
        self.cols = cols;
        self.rows = rows;
        let _ = self.sender.send(Msg::Resize(WindowSize { num_lines: rows, num_cols: cols, cell_width, cell_height }));
        self.term.lock().resize(TermSize::new(cols as usize, rows as usize));
    }

    /// The program's exit: `Some(code)` once it has exited (`None` code: killed by a signal).
    pub fn exited(&self) -> Option<Option<i32>> {
        *self.shared.exit.lock().unwrap()
    }

    pub fn title(&self) -> Option<String> {
        self.shared.title.lock().unwrap().clone()
    }

    /// Whether the bell rang since the last call.
    pub fn take_bell(&self) -> bool {
        self.shared.bell.swap(false, Ordering::Relaxed)
    }

    /// Text the program put on the clipboard (OSC 52) since the last call.
    pub fn take_clipboard(&self) -> Option<String> {
        self.shared.clipboard.lock().unwrap().take()
    }

    /// The shell's commands (running, finished, exit code), from its OSC 133 marks.
    pub fn command(&self) -> CommandState {
        *self.shared.command.lock().unwrap()
    }

    /// When the program last printed something (ms since the epoch; 0: never).
    pub fn last_output_ms(&self) -> u64 {
        self.shared.last_output.load(Ordering::Relaxed)
    }

    /// The last `n` lines (scrollback included) as plain text, oldest first, trailing blanks trimmed.
    pub fn text_lines(&self, n: usize) -> Vec<String> {
        let term = self.term.lock();
        let grid = term.grid();
        let top = grid.topmost_line().0;
        let bottom = grid.bottommost_line().0;
        let start = (bottom - n as i32 + 1).max(top);
        let mut out = Vec::new();
        for l in start..=bottom {
            out.push(row_text(&term, Line(l)));
        }
        while out.last().is_some_and(|l: &String| l.trim().is_empty()) {
            out.pop();
        }
        out
    }

    /// A handle another thread can watch the terminal with (output time and screen text).
    pub fn watch_handle(&self) -> WatchHandle {
        WatchHandle { term: self.term.clone(), shared: self.shared.clone() }
    }

    /// One screen row's text (`row` counted from the top of what is shown).
    pub fn screen_row_text(&self, row: usize) -> String {
        let term = self.term.lock();
        let line = Line(row as i32 - term.grid().display_offset() as i32);
        row_text(&term, line)
    }

    /// Ask the program to stop as a closing terminal would: SIGHUP to its process group, then
    /// SIGTERM, then SIGKILL; also shuts the PTY thread down.
    pub fn kill(&self) {
        #[cfg(unix)]
        {
            // The child leads its own session (and process group) on the PTY.
            let pid = self.pid as i32;
            let signal = move |sig: i32| unsafe {
                libc::kill(-pid, sig);
                libc::kill(pid, sig);
            };
            signal(libc::SIGHUP);
            signal(libc::SIGTERM);
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(1500));
                signal(libc::SIGKILL);
            });
        }
        let _ = self.sender.send(Msg::Shutdown);
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        if self.exited().is_none() {
            self.kill();
        }
    }
}

/// Read-only view of a terminal for a watcher thread: works while the UI draws no frames (a
/// minimized or hidden window).
#[derive(Clone)]
pub struct WatchHandle {
    term: Arc<FairMutex<Term<Listener>>>,
    shared: Arc<Shared>,
}

impl WatchHandle {
    pub fn last_output_ms(&self) -> u64 {
        self.shared.last_output.load(Ordering::Relaxed)
    }

    pub fn exited(&self) -> bool {
        self.shared.exit.lock().unwrap().is_some()
    }

    /// The text of the rows on screen, joined with spaces (what a question prompt looks like).
    pub fn screen_text(&self) -> String {
        let term = self.term.lock();
        let rows = term.screen_lines();
        let off = term.grid().display_offset() as i32;
        (0..rows).map(|r| row_text(&term, Line(r as i32 - off))).collect::<Vec<_>>().join(" ")
    }
}

/// The PTY with its reads passed through the OSC 133 scanner (the emulator drops those marks).
#[cfg(unix)]
mod tee {
    use super::{Arc, Shared, shell};
    use alacritty_terminal::event::{OnResize, WindowSize};
    use alacritty_terminal::tty::{ChildEvent, EventedPty, EventedReadWrite, Pty};
    use polling::{Event, PollMode, Poller};
    use std::fs::File;
    use std::io::{self, Read};

    pub(crate) struct TeePty {
        pty: Pty,
        reader: TeeReader,
    }

    pub(crate) struct TeeReader {
        /// The PTY master again (a dup: same open file, so the same reads and readiness).
        file: File,
        scan: shell::Osc133,
        marks: Vec<shell::Mark>,
        shared: Arc<Shared>,
    }

    impl TeePty {
        pub(crate) fn new(pty: Pty, shared: Arc<Shared>) -> io::Result<TeePty> {
            let file = pty.file().try_clone()?;
            Ok(TeePty { pty, reader: TeeReader { file, scan: shell::Osc133::default(), marks: vec![], shared } })
        }
    }

    impl Read for TeeReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.file.read(buf)?;
            self.scan.feed(&buf[..n], &mut self.marks);
            if !self.marks.is_empty() {
                self.shared.apply(&self.marks);
                self.marks.clear();
            }
            Ok(n)
        }
    }

    impl EventedReadWrite for TeePty {
        type Reader = TeeReader;
        type Writer = File;

        unsafe fn register(&mut self, poller: &Arc<Poller>, interest: Event, mode: PollMode) -> io::Result<()> {
            unsafe { self.pty.register(poller, interest, mode) }
        }
        fn reregister(&mut self, poller: &Arc<Poller>, interest: Event, mode: PollMode) -> io::Result<()> {
            self.pty.reregister(poller, interest, mode)
        }
        fn deregister(&mut self, poller: &Arc<Poller>) -> io::Result<()> {
            self.pty.deregister(poller)
        }
        fn reader(&mut self) -> &mut TeeReader {
            &mut self.reader
        }
        fn writer(&mut self) -> &mut File {
            self.pty.writer()
        }
    }

    impl EventedPty for TeePty {
        fn next_child_event(&mut self) -> Option<ChildEvent> {
            self.pty.next_child_event()
        }
    }

    impl OnResize for TeePty {
        fn on_resize(&mut self, size: WindowSize) {
            self.pty.on_resize(size)
        }
    }
}

fn row_text(term: &Term<Listener>, line: Line) -> String {
    use alacritty_terminal::term::cell::Flags;
    let grid = term.grid();
    let cols = grid.columns();
    let mut s = String::with_capacity(cols);
    for c in 0..cols {
        let cell = &grid[Point::new(line, Column(c))];
        if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
            continue;
        }
        s.push(cell.c);
        if let Some(z) = cell.zerowidth() {
            s.extend(z);
        }
    }
    s.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[cfg(unix)] // only the Unix tests run a program
    fn wait(t: &Terminal, cond: impl Fn(&Terminal) -> bool) -> bool {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(5) {
            if cond(t) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    #[test]
    #[cfg(unix)]
    fn runs_a_program_and_reads_its_screen() {
        let t = Terminal::spawn(SpawnOptions {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "printf 'hello\\nworld'; read x; echo got:$x".into()],
            cwd: std::env::temp_dir(),
            env: HashMap::new(),
            cols: 40,
            rows: 10,
            cell_width: 8,
            cell_height: 16,
            scrollback: 1000,
            on_wakeup: Box::new(|| {}),
        })
        .unwrap();
        assert!(wait(&t, |t| t.text_lines(10).join("\n").contains("hello\nworld")));
        t.write(b"abc\r".to_vec());
        assert!(wait(&t, |t| t.text_lines(10).iter().any(|l| l == "got:abc")), "{:?}", t.text_lines(10));
        assert!(wait(&t, |t| t.exited().is_some()));
        assert_eq!(t.exited(), Some(Some(0)));
    }

    #[test]
    #[cfg(unix)]
    fn reads_a_commands_marks() {
        let t = Terminal::spawn(SpawnOptions {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "printf '\\033]133;A\\007\\033]133;C\\007'; sleep 0.2; printf 'done\\033]133;D;3\\007'; read x".into()],
            cwd: std::env::temp_dir(),
            env: HashMap::new(),
            cols: 40,
            rows: 10,
            cell_width: 8,
            cell_height: 16,
            scrollback: 1000,
            on_wakeup: Box::new(|| {}),
        })
        .unwrap();
        assert!(wait(&t, |t| t.command().finished == 1), "{:?}", t.command());
        let c = t.command();
        assert!(c.marks && c.running_since.is_none());
        assert_eq!(c.last_code, Some(3));
        assert!(c.last_ms >= 150, "{c:?}");
        assert!(t.text_lines(10).iter().any(|l| l == "done"));
        t.kill();
    }

    #[test]
    fn finds_programs_on_path() {
        assert!(which("sh", std::path::Path::new("/")).is_some());
        assert!(which("no-such-program-xyz", std::path::Path::new("/")).is_none());
    }
}
