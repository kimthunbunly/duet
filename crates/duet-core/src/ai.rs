//! The AI pane's logic, UI-free (copane's `ai/sendToAgent.ts`, `ai/services.ts`,
//! `ai/alerts.ts`, `ai/terminalLinks.ts`, `ai/claudeSession.ts`).

use crate::files::{IgnoreMatcher, list_dir};
use crate::pfs::{Fs, ProjectFs};
use regex::Regex;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

// ---- send to agent ----

/// What Ctrl+L sends: a file mention typed as keys, and the selected code as a bracketed paste.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentContext {
    /// e.g. "@src/a.ts#L3-5 ".
    pub reference: String,
    /// The selection in a code fence, or `None` without a selection.
    pub snippet: Option<String>,
}

fn mention(rel: &str) -> String {
    if rel.contains(' ') { format!("\"{rel}\"") } else { rel.to_string() }
}

/// `selection`: 1-based first and last line, and the selected text.
pub fn format_context(rel_path: &str, selection: Option<(usize, usize, &str)>) -> AgentContext {
    let path = mention(rel_path);
    match selection {
        Some((start, end, text)) if !text.is_empty() => {
            let lines = if start == end { format!("L{start}") } else { format!("L{start}-{end}") };
            let fence = if text.contains("```") { "````" } else { "```" };
            AgentContext {
                reference: format!("@{path}#{lines} "),
                snippet: Some(format!("{fence}\n{}\n{fence} ", text.strip_suffix('\n').unwrap_or(text))),
            }
        }
        _ => AgentContext { reference: format!("@{path} "), snippet: None },
    }
}

// ---- services (dev servers) ----

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    pub name: String,
    /// Run through the shell, in `cwd`.
    pub command: String,
    pub cwd: PathBuf,
}

const DEV_SCRIPTS: &[&str] = &["dev", "start:dev", "serve", "watch"];
const MAX_DEPTH: usize = 3;

fn runner(fs: &dyn ProjectFs, dir: &Path, root: &Path) -> &'static str {
    let dirs: Vec<&Path> = if dir == root { vec![dir] } else { vec![dir, root] };
    for d in dirs {
        if fs.exists(&d.join("bun.lock")) || fs.exists(&d.join("bun.lockb")) {
            return "bun run";
        }
        if fs.exists(&d.join("pnpm-lock.yaml")) {
            return "pnpm run";
        }
        if fs.exists(&d.join("yarn.lock")) {
            return "yarn";
        }
    }
    "npm run"
}

fn package_service(fs: &dyn ProjectFs, dir: &Path, root: &Path) -> Option<Service> {
    let text = fs.read_to_string(&dir.join("package.json")).ok()?;
    let pkg: serde_json::Value = serde_json::from_str(&text).ok()?;
    let scripts = pkg.get("scripts")?.as_object()?;
    let script = DEV_SCRIPTS.iter().find(|s| scripts.get(**s).is_some_and(|v| v.is_string()))?;
    let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    Some(Service { name, command: format!("{} {script}", runner(fs, dir, root)), cwd: dir.to_path_buf() })
}

/// `docker compose up` when there's a compose file, then each package's dev script (the root's
/// first), a few folders deep, skipping ignored folders.
/// A language server problem to hand the AI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub rel_path: String,
    /// 1-based.
    pub line: usize,
    /// 1 error, 2 warning.
    pub severity: u8,
    pub message: String,
    pub source: Option<String>,
    pub code: Option<String>,
}

/// One line per problem, `@path#L12 error: message (source code)`, at most `limit` (copane's
/// `formatProblemsForAgent`). Sorts errors first, then by path and line.
pub fn format_problems_for_agent(problems: &mut [Problem], limit: usize) -> String {
    problems.sort_by(|a, b| a.severity.cmp(&b.severity).then_with(|| a.rel_path.cmp(&b.rel_path)).then(a.line.cmp(&b.line)));
    let mut lines: Vec<String> = problems
        .iter()
        .take(limit)
        .map(|p| {
            let kind = if p.severity == 1 { "error" } else { "warning" };
            let parts: Vec<&str> = [p.source.as_deref(), p.code.as_deref()].into_iter().flatten().filter(|s| !s.is_empty()).collect();
            let code = if p.code.is_some() && !parts.is_empty() { format!(" ({})", parts.join(" ")) } else { String::new() };
            format!("@{}#L{} {kind}: {}{code}", mention(&p.rel_path), p.line, p.message.lines().next().unwrap_or(""))
        })
        .collect();
    if problems.len() > limit {
        lines.push(format!("…and {} more.", problems.len() - limit));
    }
    lines.join("\n")
}

/// The words typed before the problem list (the list itself is pasted).
pub fn fix_problems_prompt(n: usize) -> &'static str {
    if n == 1 { "Fix this problem, keeping the changes minimal: " } else { "Fix these problems, keeping the changes minimal: " }
}

static TRUST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)trust\s+this\s+folder|do\s+you\s+trust").unwrap());

/// A CLI's opening question that waits for an answer (claude's "Do you trust this folder?").
pub fn asks_to_trust(screen: &str) -> bool {
    TRUST.is_match(screen)
}

/// The words typed before the changes to review.
pub const REVIEW_PROMPT: &str = "Review these changes for bugs, risky edits and missing tests. Don't change anything yet: ";

pub fn detect_services(fs: &Fs, root: &Path) -> Vec<Service> {
    let mut out = vec![];
    if ["docker-compose.yml", "docker-compose.yaml", "compose.yml", "compose.yaml"].iter().any(|f| fs.exists(&root.join(f))) {
        out.push(Service { name: "docker".into(), command: "docker compose up".into(), cwd: root.to_path_buf() });
    }
    let mut matcher = IgnoreMatcher::new(fs.clone(), root);
    fn visit(dir: &Path, root: &Path, depth: usize, m: &mut IgnoreMatcher, out: &mut Vec<Service>) {
        let fs = m.fs().clone();
        if let Some(s) = package_service(fs.as_ref(), dir, root) {
            out.push(s);
        }
        if depth >= MAX_DEPTH {
            return;
        }
        for e in list_dir(dir, m, false) {
            if e.is_dir && !e.name.starts_with('.') {
                visit(&e.path, root, depth + 1, m, out);
            }
        }
    }
    visit(root, root, 0, &mut matcher, &mut out);
    // Same folder name twice (apps/web, examples/web): name them by their path.
    let names: Vec<String> = out.iter().map(|s| s.name.clone()).collect();
    for s in &mut out {
        if names.iter().filter(|n| **n == s.name).count() > 1 && s.cwd != root {
            s.name = s.cwd.strip_prefix(root).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| s.name.clone());
        }
    }
    out
}

/// Services from the config when it lists any, else the detected ones.
pub fn services_for(fs: &Fs, root: &Path, configured: &[crate::config::ServiceEntry]) -> Vec<Service> {
    if configured.is_empty() {
        return detect_services(fs, root);
    }
    configured
        .iter()
        .map(|s| Service { name: s.name.clone(), command: s.command.clone(), cwd: s.cwd.as_ref().map_or_else(|| root.to_path_buf(), |c| root.join(c)) })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceError {
    pub text: String,
    /// The first project file and line it points to.
    pub location: Option<(PathBuf, usize, usize)>,
}

static ERROR_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(error|errors|exception|failed to|cannot find|is not defined|unhandled|fatal)\b|ERR!|✖|✘|\[ERROR\]").unwrap()
});
static BOUNDARY_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)found 0 errors|successfully started|compiled successfully|built in|ready in|hmr update|page reload|listening (on|at)|server (running|started)|started server on|nitro built|vite client warmed up|✔|file change detected|starting (incremental )?compilation|restarting|\brestarted\b").unwrap()
});
static LOCATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:file://)?((?:/|\.{1,2}/|[\w@~-][\w.@~-]*/)[\w./@~-]*\.(?:[cm]?[jt]sx?|vue|svelte|py|go|rs|rb|php|java|kt|css|scss|sql|json|ya?ml)):(\d+)(?::(\d+))?").unwrap()
});
static FRAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s+at\s").unwrap());

/// The current error in a terminal's recent output: from the first error line after the last
/// rebuild or restart, or `None` when there is none since. `lines`: plain text, oldest first.
pub fn last_error(lines: &[String], cwd: &Path) -> Option<ServiceError> {
    let boundary = lines.iter().rposition(|l| BOUNDARY_LINE.is_match(l)).map_or(0, |i| i + 1);
    let start = (boundary..lines.len()).find(|&i| ERROR_LINE.is_match(&lines[i]) && !FRAME.is_match(&lines[i]))?;
    let mut block: Vec<&String> = lines[start..(start + 40).min(lines.len())].iter().collect();
    while block.last().is_some_and(|l| l.trim().is_empty()) {
        block.pop();
    }
    let location = block.iter().find_map(|l| {
        let m = LOCATION.captures(l)?;
        let file = &m[1];
        if file.contains("node_modules/") || file.starts_with("node:") {
            return None;
        }
        let p = Path::new(file);
        let abs = if p.is_absolute() { p.to_path_buf() } else { cwd.join(p) };
        Some((abs, m[2].parse().ok()?, m.get(3).and_then(|c| c.as_str().parse().ok()).unwrap_or(1)))
    });
    Some(ServiceError { text: block.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("\n"), location })
}

/// What Ctrl+K E puts in the agent's prompt for a terminal error (copane's `sendTerminalError`):
/// the words to type, and the error to paste. `run`: the dev server's command, for a server tab.
pub fn format_terminal_error(err: &ServiceError, root: &Path, tab: &str, run: Option<&str>) -> (String, String) {
    let what = match run {
        Some(cmd) => format!("The {tab} dev server ({cmd})"),
        None => format!("My terminal ({tab})"),
    };
    let at = err.location.as_ref().map(|(p, line, _)| {
        let rel = p.strip_prefix(root).map(|r| r.to_string_lossy().into_owned()).unwrap_or_else(|_| p.display().to_string());
        format!(" @{}#L{line}", mention(&rel))
    });
    (format!("{what} shows this error. Find the cause and fix it.{} ", at.unwrap_or_default()), format!("\n\n{}\n", err.text))
}

// ---- attention: the agent finished, or waits for an answer ----

/// Quiet this long after output means the CLI stopped.
pub const QUIET_MS: u64 = 1500;
/// Output must have flowed this long to count as work.
pub const MIN_WORK_MS: u64 = 2000;

static QUESTION: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"(?i)do you want to (proceed|make this edit|create|run|allow|continue)",
        r"(?i)\b(allow|approve|run) (this )?(command|tool|edit|action)\??",
        r"(?i)❯\s*1\.\s*yes",
        r"(?i)\(y/n\)|\[y/n\]",
        r"(?i)waiting for (your )?(approval|confirmation|input)",
        r"(?i)trust this folder",
    ]
    .iter()
    .map(|r| Regex::new(r).unwrap())
    .collect()
});

pub fn looks_like_question(text: &str) -> bool {
    QUESTION.iter().any(|r| r.is_match(text))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StretchEnd {
    Finished,
    Waiting,
    Idle,
}

/// Turns "when did the CLI last print" into "finished" / "waiting" events, once per stretch of output.
#[derive(Debug, Default)]
pub struct AgentWatch {
    start: u64,
    last: u64,
    reported: bool,
}

impl AgentWatch {
    pub fn new() -> Self {
        Self { start: 0, last: 0, reported: true }
    }

    /// The CLI's last output time (ms). Call every frame; only a change counts.
    pub fn output_at(&mut self, at: u64) {
        if at == 0 || at == self.last {
            return;
        }
        if at.saturating_sub(self.last) >= QUIET_MS {
            self.start = at;
        }
        self.last = at;
        self.reported = false;
    }

    /// Reports the end of a stretch once it has gone quiet. `screen_tail`: the end of the screen.
    pub fn tick(&mut self, now: u64, screen_tail: impl FnOnce() -> String) -> Option<StretchEnd> {
        if self.reported || now.saturating_sub(self.last) < QUIET_MS {
            return None;
        }
        self.reported = true;
        let tail = screen_tail();
        let tail: String = tail.chars().rev().take(600).collect::<Vec<_>>().into_iter().rev().collect();
        Some(if looks_like_question(&tail) {
            StretchEnd::Waiting
        } else if self.last - self.start >= MIN_WORK_MS {
            StretchEnd::Finished
        } else {
            StretchEnd::Idle
        })
    }

    pub fn pending(&self) -> bool {
        !self.reported
    }

    /// You typed in the pane: what was on screen is no longer news.
    pub fn reset(&mut self) {
        self.reported = true;
    }
}

/// A system notification command for this platform.
pub fn notify_command(title: &str, body: &str) -> Option<Vec<String>> {
    if cfg!(target_os = "macos") {
        let q = |s: &str| serde_json::to_string(s).unwrap_or_default();
        Some(vec!["osascript".into(), "-e".into(), format!("display notification {} with title {}", q(body), q(title))])
    } else if cfg!(target_os = "linux") {
        Some(vec!["notify-send".into(), title.into(), body.into()])
    } else {
        None
    }
}

// ---- links in terminal output ----

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalLink {
    File { path: PathBuf, line: usize, col: usize },
    Url(String),
}

static URL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"https?://[^\s"'<>`)\]]+"#).unwrap());
static FILE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"((?:/|\.{1,2}/|~/|[\w@-][\w.@-]*/)?[\w./@~-]*\.[A-Za-z]\w{0,5})(?::(\d+)(?::(\d+))?|\((\d+),(\d+)\))").unwrap()
});

/// The link under char column `col` of a terminal line. Relative paths are taken from `cwd`.
pub fn link_at(line: &str, col: usize, cwd: &Path) -> Option<TerminalLink> {
    // Regex offsets are bytes; the column is in chars.
    let byte_col = line.char_indices().nth(col).map_or(line.len(), |(i, _)| i);
    for m in URL.find_iter(line) {
        if (m.start()..m.end()).contains(&byte_col) {
            return Some(TerminalLink::Url(m.as_str().trim_end_matches(['.', ',', ';', ':']).to_string()));
        }
    }
    for c in FILE.captures_iter(line) {
        let m = c.get(0).unwrap();
        if !(m.start()..m.end()).contains(&byte_col) {
            continue;
        }
        let file = c[1].trim_start_matches("file://");
        let path = if let Some(rest) = file.strip_prefix("~/") {
            dirs::home_dir().unwrap_or_default().join(rest)
        } else if Path::new(file).is_absolute() {
            PathBuf::from(file)
        } else {
            cwd.join(file)
        };
        let num = |i: usize| c.get(i).and_then(|v| v.as_str().parse::<usize>().ok());
        return Some(TerminalLink::File { path, line: num(2).or(num(4))?, col: num(3).or(num(5)).unwrap_or(1) });
    }
    None
}

// ---- Claude Code sessions ----

const PICKS: &[&str] = &["--session-id", "--resume", "-r", "--continue", "-c"];

/// A new conversation id for a tab running `claude`, unless its args already pick one.
pub fn new_claude_session(command: &str, args: &[String]) -> Option<String> {
    if Path::new(command).file_name().is_none_or(|n| n != "claude") {
        return None;
    }
    if args.iter().any(|a| PICKS.contains(&a.as_str()) || a.starts_with("--resume=") || a.starts_with("--session-id=")) {
        return None;
    }
    Some(uuid::Uuid::new_v4().to_string())
}

fn claude_home() -> PathBuf {
    std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from).unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join(".claude"))
}

/// Whether Claude saved conversation `id`: `projects/<folder>/<id>.jsonl`.
pub fn conversation_saved(id: &str) -> bool {
    let Ok(rd) = std::fs::read_dir(claude_home().join("projects")) else { return false };
    rd.filter_map(Result::ok).any(|d| d.path().join(format!("{id}.jsonl")).exists())
}

/// The args to start a tab's claude with: back into its conversation, or a new one under that id.
pub fn claude_args(args: &[String], id: &str) -> Vec<String> {
    let mut v = args.to_vec();
    v.push(if conversation_saved(id) { "--resume".into() } else { "--session-id".into() });
    v.push(id.into());
    v
}

/// Where "Report a problem" files issues.
pub const ISSUE_REPO: &str = "kimthunbunly/duet";

/// Paths that say who and where you are become `<project>` and `~`.
pub fn shorten_paths(text: &str, root: &str, home: &str) -> String {
    let swap = |s: String, from: &str, to: &str| if from.is_empty() || from == "/" { s } else { s.replace(from, to) };
    swap(swap(text.to_string(), root, "<project>"), home, "~")
}

/// The facts for a problem report, as plain lines (copane's `reportContext`).
pub fn report_context(version: &str, ai_command: &str, root: &str, home: &str) -> String {
    let lines = [
        format!("Duet {version}"),
        format!("OS: {} {}", std::env::consts::OS, std::env::consts::ARCH),
        format!("AI command: {ai_command}"),
    ];
    shorten_paths(&lines.join("\n"), root, home)
}

/// The instructions for the agent around the facts: it drafts an issue and posts only after an
/// explicit yes (copane's `reportPrompt`).
pub fn report_prompt(context: &str) -> String {
    let r = ISSUE_REPO;
    [
        format!("I want to report a problem with Duet (the editor this pane runs in) at https://github.com/{r}. Please:"),
        "1. If I haven't said what went wrong and how to make it happen, ask me first.".into(),
        format!("2. Search existing issues (gh issue list --repo {r} --state all --search \"<keywords>\"). If one matches, show it and offer to add a comment there instead of opening a new issue."),
        "3. Write a short issue: a title, what happened, steps to reproduce, what I expected, and the facts below.".into(),
        format!("4. Show me the whole draft and wait for my explicit yes before running gh issue create --repo {r} --title \"...\" --body-file <file>. Never post without that yes."),
        format!("5. If gh is missing or not logged in, give me a https://github.com/{r}/issues/new?title=...&body=... link (URL-encoded) to open instead."),
        "6. Don't include file contents, secrets or anything else private; paths are already shortened.".into(),
        String::new(),
        "Facts:".into(),
        context.to_string(),
        String::new(),
        "What went wrong: ".into(),
    ]
    .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::tests::fixture;

    #[test]
    fn context() {
        let c = format_context("src/a.ts", Some((3, 5, "x\ny\n")));
        assert_eq!(c.reference, "@src/a.ts#L3-5 ");
        assert_eq!(c.snippet.as_deref(), Some("```\nx\ny\n``` "));
        assert_eq!(format_context("my file.ts", None).reference, "@\"my file.ts\" ");
        assert_eq!(format_context("a.ts", Some((7, 7, "q"))).reference, "@a.ts#L7 ");
    }

    #[test]
    fn services() {
        let d = fixture(&[
            ("package.json", r#"{"scripts":{"dev":"vite"}}"#),
            ("bun.lock", ""),
            ("packages/api/package.json", r#"{"scripts":{"start:dev":"nest start"}}"#),
            ("packages/lib/package.json", r#"{"scripts":{"build":"tsc"}}"#),
            ("compose.yml", ""),
        ]);
        let s = detect_services(&crate::pfs::local(), d.path());
        let names: Vec<_> = s.iter().map(|s| (s.name.as_str(), s.command.as_str())).collect();
        let root_name = d.path().file_name().unwrap().to_str().unwrap();
        assert_eq!(names, vec![("docker", "docker compose up"), (root_name, "bun run dev"), ("api", "bun run start:dev")]);
    }

    #[test]
    fn errors_after_last_boundary() {
        let lines: Vec<String> = ["error old", "compiled successfully", "ok", "src/app.ts:12:5 - error TS2345: bad", "    at foo (/x/node_modules/a.js:1:1)", ""]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let e = last_error(&lines, Path::new("/proj")).unwrap();
        assert!(e.text.starts_with("src/app.ts:12:5"));
        assert_eq!(e.location, Some((PathBuf::from("/proj/src/app.ts"), 12, 5)));
        assert!(last_error(&lines[..3], Path::new("/proj")).is_none());
    }

    #[test]
    fn watch() {
        let mut w = AgentWatch::new();
        w.output_at(1000);
        w.output_at(2000);
        w.output_at(3200);
        assert_eq!(w.tick(4000, String::new), None, "not quiet yet");
        assert_eq!(w.tick(5100, || "all done".into()), Some(StretchEnd::Finished));
        assert_eq!(w.tick(9000, String::new), None, "reported once");
        w.output_at(10_000);
        assert_eq!(w.tick(12_000, || "Do you want to make this edit? ❯ 1. Yes".into()), Some(StretchEnd::Waiting));
        w.output_at(20_000);
        assert_eq!(w.tick(22_000, || "hi".into()), Some(StretchEnd::Idle));
    }

    #[test]
    fn links() {
        let cwd = Path::new("/p");
        assert_eq!(
            link_at("  at src/a.ts:12:3 boom", 6, cwd),
            Some(TerminalLink::File { path: "/p/src/a.ts".into(), line: 12, col: 3 })
        );
        assert_eq!(link_at("see https://x.dev/a. now", 8, cwd), Some(TerminalLink::Url("https://x.dev/a".into())));
        assert_eq!(link_at("src/b.ts(4,9): error", 2, cwd), Some(TerminalLink::File { path: "/p/src/b.ts".into(), line: 4, col: 9 }));
        assert_eq!(link_at("plain words", 3, cwd), None);
    }

    #[test]
    fn problems_for_the_agent() {
        let p = |rel: &str, line, severity, code: Option<&str>| Problem {
            rel_path: rel.into(),
            line,
            severity,
            message: "bad\nmore".into(),
            source: Some("ts".into()),
            code: code.map(Into::into),
        };
        let mut list = vec![p("b.ts", 3, 2, None), p("a.ts", 9, 1, Some("2304")), p("a.ts", 1, 2, None)];
        assert_eq!(
            format_problems_for_agent(&mut list, 2),
            "@a.ts#L9 error: bad (ts 2304)\n@a.ts#L1 warning: bad\n…and 1 more."
        );
        assert_eq!(fix_problems_prompt(1), "Fix this problem, keeping the changes minimal: ");
    }

    #[test]
    fn terminal_error_prompt() {
        let err = ServiceError { text: "boom".into(), location: Some((PathBuf::from("/p/src/a.ts"), 4, 2)) };
        let (typed, pasted) = format_terminal_error(&err, Path::new("/p"), "dev", Some("npm run dev"));
        assert_eq!(typed, "The dev dev server (npm run dev) shows this error. Find the cause and fix it. @src/a.ts#L4 ");
        assert_eq!(pasted, "\n\nboom\n");
        let (typed, _) = format_terminal_error(&ServiceError { text: "x".into(), location: None }, Path::new("/p"), "terminal", None);
        assert_eq!(typed, "My terminal (terminal) shows this error. Find the cause and fix it. ");
    }

    #[test]
    fn trust_question() {
        assert!(asks_to_trust("Do you trust the files in this folder?"));
        assert!(asks_to_trust("Is this a project you created? ... trust  this folder"));
        assert!(!asks_to_trust("Welcome back!"));
    }

    #[test]
    fn claude_sessions() {
        assert!(new_claude_session("claude", &[]).is_some());
        assert!(new_claude_session("/usr/bin/claude", &["--continue".into()]).is_none());
        assert!(new_claude_session("codex", &[]).is_none());
    }

    #[test]
    fn report() {
        assert_eq!(shorten_paths("/home/me/p/x and /home/me/y", "/home/me/p", "/home/me"), "<project>/x and ~/y");
        let c = report_context("1.0", "/home/me/bin/claude", "/home/me/p", "/home/me");
        assert!(c.contains("AI command: ~/bin/claude") && c.starts_with("Duet 1.0"));
        let p = report_prompt(&c);
        assert!(p.contains("explicit yes") && p.ends_with("What went wrong: "));
    }
}
