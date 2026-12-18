//! Git commands and their output parsers (copane's `git/repo.ts`, `files/gitStatus.ts`,
//! `editor/changeMarkers.ts`). Read-only commands pass `--no-optional-locks`, so they never fight
//! a running git for the index. Every call blocks: the app runs them off the UI thread.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use crate::pfs::{Fs, LocalFs, ProjectFs, RunSpec};

/// A repository, and the machine it's on: git runs where the project's files are.
#[derive(Clone)]
pub struct GitRepo {
    /// The working tree's top folder.
    pub top: PathBuf,
    pub fs: Fs,
}

impl std::fmt::Debug for GitRepo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitRepo").field("top", &self.top).field("host", &self.fs.host()).finish()
    }
}

pub struct Run {
    pub ok: bool,
    pub out: String,
    pub err: String,
}

pub fn run_git(cwd: &Path, args: &[&str]) -> Run {
    run_git_stdin(cwd, args, None)
}

/// A git command with `input` on stdin, on this machine.
pub fn run_git_stdin(cwd: &Path, args: &[&str], input: Option<&str>) -> Run {
    run_git_on(&LocalFs, cwd, args, input)
}

/// A git command on the machine `fs` is (this one, or a server).
pub fn run_git_on(fs: &dyn ProjectFs, cwd: &Path, args: &[&str], input: Option<&str>) -> Run {
    let mut spec = RunSpec::new("git", args, cwd);
    spec.env.push(("GIT_TERMINAL_PROMPT".into(), "0".into()));
    spec.stdin = input.map(str::to_string);
    match fs.run(&spec) {
        Ok(o) => Run { ok: o.ok(), out: o.stdout, err: o.stderr },
        Err(e) => Run { ok: false, out: String::new(), err: e.to_string() },
    }
}

/// The line of git's error output worth showing.
pub fn first_error(err: &str) -> String {
    let lines: Vec<&str> = err.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    lines
        .iter()
        .find(|l| l.starts_with("fatal:") || l.starts_with("error:"))
        .or(lines.first())
        .map(|l| l.trim_start_matches("fatal: ").trim_start_matches("error: ").to_string())
        .unwrap_or_else(|| "git failed".into())
}

/// One-letter status shown in the tree: M A U D R, `!` for a conflict.
pub fn mark_for(x: char, y: char) -> Option<char> {
    match (x, y) {
        ('?', '?') => Some('U'),
        ('!', '!') => None,
        _ if x == 'U' || y == 'U' || (x, y) == ('A', 'A') || (x, y) == ('D', 'D') => Some('!'),
        _ if x == 'R' || x == 'C' => Some('R'),
        _ if x == 'M' || y == 'M' || x == 'T' || y == 'T' => Some('M'),
        _ if x == 'A' => Some('A'),
        _ if x == 'D' || y == 'D' => Some('D'),
        _ => None,
    }
}

/// How much a mark counts when a folder shows the strongest one inside it.
pub fn mark_rank(m: char) -> u8 {
    match m {
        '!' => 5,
        'M' => 4,
        'D' => 3,
        'A' | 'R' => 2,
        _ => 1,
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BranchInfo {
    pub name: String,
    pub ahead: u32,
    pub behind: u32,
    pub detached: bool,
    pub upstream: Option<String>,
}

/// The `## ...` header of `git status --branch`.
pub fn parse_branch(header: &str) -> Option<BranchInfo> {
    let h = header.trim_start_matches("## ");
    if h.is_empty() {
        return None;
    }
    if let Some(n) = h.strip_prefix("No commits yet on ") {
        return Some(BranchInfo { name: n.to_string(), ..Default::default() });
    }
    if h.starts_with("HEAD (no branch)") {
        return Some(BranchInfo { name: "detached".into(), detached: true, ..Default::default() });
    }
    let (main, counts) = match h.find(" [") {
        Some(i) if h.ends_with(']') => (&h[..i], &h[i + 2..h.len() - 1]),
        _ => (h, ""),
    };
    let (name, upstream) = match main.split_once("...") {
        Some((n, u)) => (n, Some(u.to_string())),
        None => (main, None),
    };
    let num = |key: &str| counts.split(", ").find_map(|p| p.strip_prefix(key)).and_then(|n| n.trim().parse().ok()).unwrap_or(0);
    Some(BranchInfo { name: name.to_string(), ahead: num("ahead "), behind: num("behind "), detached: false, upstream })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusEntry {
    pub path: PathBuf,
    pub rel: String,
    pub x: char,
    pub y: char,
    pub staged: bool,
    pub unstaged: bool,
    pub untracked: bool,
    pub conflict: bool,
}

/// `git status --porcelain=v1 -z --branch`: the branch, and the entries split by side.
pub fn parse_status(out: &str, top: &Path) -> (Option<BranchInfo>, Vec<StatusEntry>) {
    let mut branch = None;
    let mut entries = vec![];
    let fields: Vec<&str> = out.split('\0').collect();
    let mut i = 0;
    while i < fields.len() {
        let f = fields[i];
        i += 1;
        if let Some(h) = f.strip_prefix("## ") {
            branch = parse_branch(h);
            continue;
        }
        if f.len() < 4 {
            continue;
        }
        let mut cs = f.chars();
        let (x, y) = (cs.next().unwrap_or(' '), cs.next().unwrap_or(' '));
        let rel = f[3..].trim_end_matches('/').to_string();
        // Renames and copies are followed by the original path as its own field.
        if x == 'R' || x == 'C' {
            i += 1;
        }
        if x == '!' && y == '!' {
            continue;
        }
        let untracked = x == '?' && y == '?';
        let conflict = x == 'U' || y == 'U' || (x, y) == ('A', 'A') || (x, y) == ('D', 'D');
        entries.push(StatusEntry {
            path: top.join(&rel),
            rel,
            x,
            y,
            untracked,
            conflict,
            staged: !untracked && !conflict && x != ' ',
            unstaged: untracked || (!conflict && y != ' '),
        });
    }
    entries.sort_by(|a, b| a.rel.cmp(&b.rel));
    (branch, entries)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlameLine {
    pub sha: String,
    pub author: String,
    pub time: i64,
    pub summary: String,
}

pub const NOT_COMMITTED: &str = "0000000000000000000000000000000000000000";

/// `git blame --porcelain` → one entry per line.
pub fn parse_blame(out: &str) -> Vec<Option<std::sync::Arc<BlameLine>>> {
    use std::sync::Arc;
    let mut commits: HashMap<String, BlameLine> = HashMap::new();
    let mut at: Vec<(usize, String)> = vec![];
    let rows: Vec<&str> = out.split('\n').collect();
    let mut i = 0;
    while i < rows.len() {
        let parts: Vec<&str> = rows[i].split(' ').collect();
        i += 1;
        if parts.len() < 3 || parts[0].len() != 40 || !parts[0].bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let sha = parts[0].to_string();
        let Ok(final_line) = parts[2].parse::<usize>() else { continue };
        let c = commits.entry(sha.clone()).or_insert_with(|| BlameLine { sha: sha.clone(), author: String::new(), time: 0, summary: String::new() });
        while i < rows.len() && !rows[i].starts_with('\t') {
            let r = rows[i];
            if let Some(a) = r.strip_prefix("author ") {
                c.author = a.to_string();
            } else if let Some(t) = r.strip_prefix("author-time ") {
                c.time = t.parse().unwrap_or(0);
            } else if let Some(s) = r.strip_prefix("summary ") {
                c.summary = s.to_string();
            }
            i += 1;
        }
        at.push((final_line.saturating_sub(1), sha));
    }
    let shared: HashMap<String, Arc<BlameLine>> = commits.into_iter().map(|(k, v)| (k, Arc::new(v))).collect();
    let n = at.iter().map(|(l, _)| l + 1).max().unwrap_or(0);
    let mut lines = vec![None; n];
    for (l, sha) in at {
        lines[l] = shared.get(&sha).cloned();
    }
    lines
}

/// "3 days ago" for a unix time.
pub fn ago(time: i64, now: i64) -> String {
    let s = (now - time).max(0);
    let (n, unit) = match s {
        0..60 => return "just now".into(),
        60..3600 => (s / 60, "minute"),
        3600..86_400 => (s / 3600, "hour"),
        86_400..2_592_000 => (s / 86_400, "day"),
        2_592_000..31_536_000 => (s / 2_592_000, "month"),
        _ => (s / 31_536_000, "year"),
    };
    format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
}

/// The status-bar text for a line's blame.
pub fn describe_blame(b: &BlameLine, now: i64) -> String {
    if b.sha == NOT_COMMITTED {
        return "Not committed yet".into();
    }
    format!("{}, {} · {}", b.author, ago(b.time, now), b.summary)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogEntry {
    pub sha: String,
    pub author: String,
    pub when: String,
    pub time: i64,
    pub subject: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Branch {
    pub name: String,
    pub current: bool,
}

/// A line's change against the index, for the gutter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineChange {
    Add,
    Mod,
    Del,
}

/// Per-line changes of `current` against `base` (a deletion marks the line after it).
pub fn line_changes(base: &str, current: &str) -> HashMap<usize, LineChange> {
    let mut out = HashMap::new();
    if base == current {
        return out;
    }
    let last = current.split('\n').count().saturating_sub(1);
    for h in crate::diff::hunks(base, current) {
        let (n, added) = (h.old_lines, h.new_lines);
        for k in 0..added {
            out.insert(h.new_start + k, if k < n { LineChange::Mod } else { LineChange::Add });
        }
        if n > added {
            out.entry((h.new_start + added).min(last)).or_insert(LineChange::Del);
        }
    }
    out
}

/// Cut a diff that is too big at a hunk boundary.
pub fn cap_diff(diff: &str, max: usize) -> String {
    if diff.len() <= max {
        return diff.to_string();
    }
    let mut cut = max;
    while !diff.is_char_boundary(cut) {
        cut -= 1;
    }
    let at = diff[..cut].rfind("\n@@").or_else(|| diff[..cut].rfind('\n')).unwrap_or(cut);
    format!("{}\n… diff cut at {} KB of {} KB", &diff[..at], at / 1024, diff.len() / 1024)
}

/// The hunks of a file diff as `diff()` returns it (each starting at its `@@` line).
pub fn diff_hunks(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for l in raw.split('\n') {
        if l.starts_with("@@") {
            out.push(l.to_string());
        } else if let Some(h) = out.last_mut() {
            h.push('\n');
            h.push_str(l);
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HunkMode {
    Stage,
    Unstage,
    Discard,
}

impl GitRepo {
    /// The repository a folder is in, if any.
    pub fn discover(fs: &Fs, dir: &Path) -> Option<GitRepo> {
        let r = run_git_on(fs.as_ref(), dir, &["rev-parse", "--show-toplevel"], None);
        if !r.ok {
            return None;
        }
        let top = PathBuf::from(r.out.trim());
        // git prints the real path; here, match how the project's paths are written.
        let top = if fs.is_local() { top.canonicalize().unwrap_or(top) } else { top };
        Some(GitRepo { top, fs: fs.clone() })
    }

    /// Another working tree (a worktree, a nested repository) on the same machine.
    pub fn at(&self, top: &Path) -> GitRepo {
        GitRepo { top: top.to_path_buf(), fs: self.fs.clone() }
    }

    fn git(&self, args: &[&str]) -> Run {
        run_git_on(self.fs.as_ref(), &self.top, args, None)
    }

    fn git_stdin(&self, args: &[&str], input: Option<&str>) -> Run {
        run_git_on(self.fs.as_ref(), &self.top, args, input)
    }

    /// A git command in another folder of the same machine (a worktree).
    pub fn run_in(&self, dir: &Path, args: &[&str]) -> Run {
        run_git_on(self.fs.as_ref(), dir, args, None)
    }

    pub fn run_in_stdin(&self, dir: &Path, args: &[&str], input: Option<&str>) -> Run {
        run_git_on(self.fs.as_ref(), dir, args, input)
    }

    fn done(r: Run) -> Result<(), String> {
        if r.ok { Ok(()) } else { Err(first_error(if r.err.trim().is_empty() { &r.out } else { &r.err })) }
    }

    fn has_head(&self) -> bool {
        self.git(&["rev-parse", "--verify", "-q", "HEAD"]).ok
    }

    pub fn status(&self) -> Option<(Option<BranchInfo>, Vec<StatusEntry>)> {
        let r = self.git(&["--no-optional-locks", "status", "--porcelain=v1", "-z", "--branch", "-uall"]);
        r.ok.then(|| parse_status(&r.out, &self.top))
    }

    pub fn stage(&self, paths: &[PathBuf]) -> Result<(), String> {
        let rels: Vec<String> = paths.iter().map(|p| self.rel(p)).collect();
        let mut args = vec!["add", "--"];
        args.extend(rels.iter().map(String::as_str));
        Self::done(self.git(&args))
    }

    pub fn stage_all(&self) -> Result<(), String> {
        Self::done(self.git(&["add", "-A"]))
    }

    pub fn unstage(&self, paths: &[PathBuf]) -> Result<(), String> {
        let rels: Vec<String> = paths.iter().map(|p| self.rel(p)).collect();
        // Before the first commit there is no HEAD to restore from: drop from the index instead.
        let mut args = if self.has_head() { vec!["restore", "--staged", "--"] } else { vec!["rm", "--cached", "-q", "--"] };
        args.extend(rels.iter().map(String::as_str));
        Self::done(self.git(&args))
    }

    pub fn unstage_all(&self) -> Result<(), String> {
        Self::done(if self.has_head() { self.git(&["restore", "--staged", "--", "."]) } else { self.git(&["rm", "--cached", "-r", "-q", "--", "."]) })
    }

    /// Lines added and removed per file: staged (index vs HEAD) or unstaged.
    pub fn numstat(&self, staged: bool) -> HashMap<PathBuf, (usize, usize)> {
        let mut args = vec!["--no-optional-locks", "diff", "--numstat", "-z", "--no-color", "--no-ext-diff"];
        if staged {
            args.push("--cached");
        }
        let r = self.git(&args);
        let mut out = HashMap::new();
        let parts: Vec<&str> = r.out.split('\0').collect();
        let mut i = 0;
        while i < parts.len() {
            let f: Vec<&str> = parts[i].splitn(3, '\t').collect();
            i += 1;
            if f.len() < 3 {
                continue;
            }
            // A rename has an empty path here, then the old and the new path as their own fields.
            let rel = if f[2].is_empty() {
                i += 2;
                parts.get(i - 1).copied().unwrap_or("")
            } else {
                f[2]
            };
            if let (Ok(a), Ok(d)) = (f[0].parse(), f[1].parse()) {
                out.insert(self.top.join(rel), (a, d));
            }
        }
        out
    }

    /// Apply one hunk (from `diff()`, starting at its `@@` line): stage, unstage or discard it.
    pub fn apply_hunk(&self, path: &Path, hunk: &str, mode: HunkMode) -> Result<(), String> {
        let rel = self.rel(path);
        let body = if hunk.ends_with('\n') { hunk.to_string() } else { format!("{hunk}\n") };
        let patch = format!("diff --git a/{rel} b/{rel}\n--- a/{rel}\n+++ b/{rel}\n{body}");
        let flags: &[&str] = match mode {
            HunkMode::Stage => &["--cached"],
            HunkMode::Unstage => &["--cached", "--reverse"],
            HunkMode::Discard => &["--reverse"],
        };
        let mut args = vec!["apply"];
        args.extend_from_slice(flags);
        args.extend(["--whitespace=nowarn", "-"]);
        Self::done(self.git_stdin(&args, Some(&patch)))
    }

    /// The staged contents of a file.
    pub fn index_text(&self, path: &Path) -> Option<String> {
        let r = self.git(&["--no-optional-locks", "show", &format!(":{}", self.rel(path))]);
        r.ok.then_some(r.out)
    }

    /// Replace the staged contents of a file (stages a single change of the editor's text).
    pub fn set_index_text(&self, path: &Path, text: &str) -> Result<(), String> {
        let rel = self.rel(path);
        // --path: run the file's clean filters (autocrlf, eol attributes) as `git add` would.
        let hash = self.git_stdin(&["hash-object", "-w", &format!("--path={rel}"), "--stdin"], Some(text));
        if !hash.ok {
            return Err(first_error(&hash.err));
        }
        let ls = self.git(&["ls-files", "-s", "--", &rel]);
        let mode = ls.out.split(' ').next().filter(|m| m.len() == 6).unwrap_or("100644").to_string();
        Self::done(self.git(&["update-index", "--add", "--cacheinfo", &format!("{mode},{},{rel}", hash.out.trim())]))
    }

    pub fn commit(&self, message: &str, amend: bool) -> Result<String, String> {
        let mut args = vec!["commit"];
        if amend {
            args.push("--amend");
        }
        args.extend(["-F", "-"]);
        Self::done(self.git_stdin(&args, Some(message)))?;
        Ok(self.git(&["rev-parse", "--short", "HEAD"]).out.trim().to_string())
    }

    pub fn last_message(&self) -> String {
        let r = self.git(&["log", "-1", "--format=%B"]);
        if r.ok { r.out.trim().to_string() } else { String::new() }
    }

    /// Unified diff of one file without its header: staged (index vs HEAD) or unstaged.
    pub fn diff(&self, path: &Path, staged: bool, untracked: bool) -> String {
        if untracked {
            let Ok(bytes) = self.fs.read(path) else { return String::new() };
            let kb = bytes.len().div_ceil(1024);
            if bytes.len() > 1_000_000 {
                return format!("New file, {kb} KB: too big to show");
            }
            if bytes[..bytes.len().min(8000)].contains(&0) {
                return format!("New binary file, {kb} KB");
            }
            let text = String::from_utf8_lossy(&bytes);
            let lines: Vec<&str> = text.strip_suffix('\n').unwrap_or(&text).split('\n').collect();
            let mut out = vec![format!("@@ -0,0 +1,{} @@ new file", lines.len())];
            out.extend(lines.iter().map(|l| format!("+{l}")));
            return out.join("\n");
        }
        let rel = self.rel(path);
        let mut args = vec!["--no-optional-locks", "diff", "--no-color", "--no-ext-diff"];
        if staged {
            args.push("--cached");
        }
        args.extend(["--", &rel]);
        let r = self.git(&args);
        let body: Vec<&str> = r
            .out
            .split('\n')
            .filter(|l| !(l.starts_with("diff --git") || l.starts_with("index ") || l.starts_with("--- ") || l.starts_with("+++ ")))
            .collect();
        cap_diff(&body.join("\n"), 1_000_000)
    }

    pub fn staged_diff(&self, max: usize) -> String {
        let r = self.git(&["diff", "--cached", "--no-color", "--no-ext-diff"]);
        if r.out.len() > max { format!("{}\n[diff truncated]", &r.out[..r.out.floor_char_boundary(max)]) } else { r.out }
    }

    /// Discard a file's changes: restore it from HEAD (or the index), or delete it when new.
    pub fn revert(&self, path: &Path, untracked: bool) -> Result<(), String> {
        if untracked {
            return self.fs.remove_file(path).map_err(|e| e.to_string());
        }
        let rel = self.rel(path);
        let r = if self.has_head() { self.git(&["restore", "--staged", "--worktree", "--source=HEAD", "--", &rel]) } else { self.git(&["restore", "--", &rel]) };
        Self::done(r)
    }

    fn remotes(&self) -> Vec<String> {
        self.git(&["remote"]).out.lines().filter(|l| !l.is_empty()).map(str::to_string).collect()
    }

    /// Push; `Err` says why, and whether the branch only lacks an upstream (offer to publish).
    pub fn push(&self) -> Result<(), (String, bool)> {
        if self.remotes().is_empty() {
            return Err(("No remote configured (git remote add origin <url>)".into(), false));
        }
        if !self.git(&["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"]).ok {
            return Err(("This branch has no upstream yet".into(), true));
        }
        Self::done(self.git(&["push"])).map_err(|e| (e, false))
    }

    pub fn push_set_upstream(&self, branch: &str) -> Result<(), String> {
        let remote = self.remotes().into_iter().next().unwrap_or_else(|| "origin".into());
        Self::done(self.git(&["push", "-u", &remote, branch]))
    }

    pub fn pull(&self) -> Result<(), String> {
        if self.remotes().is_empty() {
            return Err("No remote configured (git remote add origin <url>)".into());
        }
        Self::done(self.git(&["pull", "--ff-only"]))
    }

    pub fn branches(&self) -> Vec<Branch> {
        let r = self.git(&["for-each-ref", "--sort=-committerdate", "--format=%(HEAD)%(refname:short)", "refs/heads"]);
        let mut list: Vec<Branch> = r.out.lines().filter(|l| l.len() > 1).map(|l| Branch { name: l[1..].to_string(), current: l.starts_with('*') }).collect();
        if list.is_empty() {
            let head = self.git(&["symbolic-ref", "--short", "HEAD"]).out.trim().to_string();
            if !head.is_empty() {
                list.push(Branch { name: head, current: true });
            }
        }
        list
    }

    pub fn switch_to(&self, name: &str) -> Result<(), String> {
        Self::done(self.git(&["switch", name]))
    }

    pub fn create_branch(&self, name: &str) -> Result<(), String> {
        Self::done(self.git(&["switch", "-c", name]))
    }

    /// Delete a branch; `Err((msg, unmerged))` so the caller can ask before forcing.
    pub fn delete_branch(&self, name: &str, force: bool) -> Result<(), (String, bool)> {
        let r = self.git(&["branch", if force { "-D" } else { "-d" }, "--", name]);
        if r.ok {
            return Ok(());
        }
        let unmerged = r.err.to_lowercase().contains("not fully merged");
        Err((first_error(&r.err), unmerged))
    }

    /// Blame of the editor's text (`contents`), so unsaved lines show as not committed.
    pub fn blame(&self, path: &Path, contents: Option<&str>) -> Vec<Option<std::sync::Arc<BlameLine>>> {
        let rel = self.rel(path);
        let mut args = vec!["blame", "--porcelain"];
        if contents.is_some() {
            args.extend(["--contents", "-"]);
        }
        args.extend(["--", &rel]);
        let r = self.git_stdin(&args, contents);
        if r.ok { parse_blame(&r.out) } else { vec![] }
    }

    pub fn log(&self, path: Option<&Path>, max: usize) -> Vec<LogEntry> {
        let n = format!("-{max}");
        let rel = path.map(|p| self.rel(p));
        let mut args = vec!["log", &n, "--format=%h%x1f%an%x1f%ar%x1f%at%x1f%s"];
        if let Some(r) = &rel {
            args.extend(["--follow", "--", r]);
        }
        let r = self.git(&args);
        r.out
            .lines()
            .filter(|l| !l.is_empty())
            .map(|l| {
                let f: Vec<&str> = l.split('\x1f').collect();
                let g = |i: usize| f.get(i).copied().unwrap_or("").to_string();
                LogEntry { sha: g(0), author: g(1), when: g(2), time: g(3).parse().unwrap_or(0), subject: g(4) }
            })
            .collect()
    }

    pub fn show(&self, sha: &str, path: Option<&Path>) -> String {
        let rel = path.map(|p| self.rel(p));
        let mut args = vec!["show", "--no-color", "--stat", "--patch", "--format=commit %H%nAuthor: %an <%ae>%nDate:   %ad%n%n%w(0,4,4)%B", sha];
        if let Some(r) = &rel {
            args.extend(["--", r]);
        }
        let r = self.git(&args);
        if r.ok { cap_diff(&r.out, 1_000_000) } else { first_error(&r.err) }
    }

    pub fn rel(&self, path: &Path) -> String {
        path.strip_prefix(&self.top).unwrap_or(path).to_string_lossy().replace('\\', "/")
    }

    /// A commit holding the working tree as it is now (`git stash create`: no stash entry, no
    /// change to files or index), or HEAD when nothing differs; `None` before the first commit.
    pub fn snapshot(&self) -> Option<String> {
        let r = self.git(&["--no-optional-locks", "stash", "create"]);
        let created = r.out.trim();
        if r.ok && !created.is_empty() {
            return Some(created.to_string());
        }
        let head = self.git(&["rev-parse", "--verify", "-q", "HEAD"]);
        head.ok.then(|| head.out.trim().to_string())
    }

    /// A file's content in a commit as a checkout writes it; `None` when the commit lacks it.
    pub fn show_at(&self, sha: &str, path: &Path) -> Option<String> {
        let spec = format!("{sha}:{}", self.rel(path));
        let r = self.git(&["--no-optional-locks", "cat-file", "--filters", &spec]);
        r.ok.then_some(r.out)
    }

    pub fn head_text(&self, path: &Path) -> Option<String> {
        self.show_at("HEAD", path)
    }

    pub fn is_ignored(&self, path: &Path) -> bool {
        self.git(&["check-ignore", "-q", "--", &self.rel(path)]).ok
    }

    /// Untracked, not ignored files (absolute paths).
    pub fn untracked(&self) -> Vec<PathBuf> {
        let r = self.git(&["--no-optional-locks", "ls-files", "--others", "--exclude-standard", "-z"]);
        if !r.ok {
            return vec![];
        }
        r.out.split('\0').filter(|s| !s.is_empty()).map(|s| self.top.join(s)).collect()
    }

    /// For "review my changes": the staged diff if anything is staged, else everything
    /// uncommitted; plus a stat and the untracked files.
    pub fn changes_for_review(&self) -> (String, String, bool, Vec<String>) {
        let staged = self.git(&["--no-optional-locks", "diff", "--cached"]).out;
        let is_staged = !staged.trim().is_empty();
        let (diff, stat) = if is_staged {
            (staged, self.git(&["--no-optional-locks", "diff", "--cached", "--stat"]).out)
        } else {
            let d = self.git(&["--no-optional-locks", "diff", "HEAD"]);
            if d.ok {
                (d.out, self.git(&["--no-optional-locks", "diff", "HEAD", "--stat"]).out)
            } else {
                (self.git(&["--no-optional-locks", "diff"]).out, self.git(&["--no-optional-locks", "diff", "--stat"]).out)
            }
        };
        let untracked = self.untracked().iter().map(|p| self.rel(p)).collect();
        (diff, stat, is_staged, untracked)
    }
}

/// Changes for the AI to review: the diff while it is small enough to paste, else the list of
/// changed files; new files by name (copane's `formatChangesForAgent`).
pub fn format_changes_for_agent(diff: &str, stat: &str, staged: bool, untracked: &[String], max_bytes: usize) -> String {
    let mut parts = vec![];
    let which = if staged { "staged changes" } else { "uncommitted changes" };
    if !diff.trim().is_empty() {
        if diff.len() <= max_bytes {
            let fence = if diff.contains("```") { "````" } else { "```" };
            parts.push(format!("The {which}:\n{fence}diff\n{}\n{fence}", diff.strip_suffix('\n').unwrap_or(diff)));
        } else {
            parts.push(format!(
                "The {which} are too big to paste ({} KB); see `git diff{}`. Changed files:\n{}",
                diff.len() / 1024,
                if staged { " --cached" } else { " HEAD" },
                stat.trim()
            ));
        }
    }
    if !untracked.is_empty() {
        let m: Vec<String> = untracked.iter().map(|p| if p.contains(' ') { format!("@\"{p}\"") } else { format!("@{p}") }).collect();
        parts.push(format!("New files: {}", m.join(" ")));
    }
    parts.join("\n\n")
}

/// More than this many repositories in one project are left out (a folder of clones, say).
pub const MAX_REPOS: usize = 20;

/// The repositories in the project's folders (copane's `GitRepos` scan): folders down to `depth`
/// levels below `root` that hold a `.git` folder, or a `.git` file (a submodule or a linked
/// worktree) when `submodules` is on. Ignored folders, `node_modules` and `.git` are skipped.
/// `root` itself is not listed. Sorted, at most `MAX_REPOS`.
pub fn scan_repos(root: &Path, depth: u8, submodules: bool) -> Vec<PathBuf> {
    if depth == 0 {
        return vec![];
    }
    let mut out = vec![];
    let walker = ignore::WalkBuilder::new(root)
        .max_depth(Some(depth as usize))
        .hidden(false)
        .git_ignore(true)
        .git_global(false)
        .git_exclude(false)
        .parents(false)
        .require_git(false)
        .filter_entry(|e| !crate::files::is_hard_excluded(&e.file_name().to_string_lossy()))
        .build();
    for e in walker.flatten() {
        if e.depth() == 0 || !e.file_type().is_some_and(|t| t.is_dir()) {
            continue;
        }
        let dot = e.path().join(".git");
        let is_repo = dot.is_dir() || (submodules && dot.is_file());
        if is_repo {
            out.push(e.path().canonicalize().unwrap_or_else(|_| e.path().to_path_buf()));
            if out.len() >= MAX_REPOS {
                break;
            }
        }
    }
    out.sort();
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::files::tests::fixture;

    pub fn git(dir: &Path, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "git {args:?}");
    }

    pub fn repo(files: &[(&str, &str)]) -> crate::files::tests::tempdir::Dir {
        let d = fixture(files);
        git(d.path(), &["init", "-q", "-b", "main"]);
        git(d.path(), &["config", "user.name", "t"]);
        git(d.path(), &["config", "user.email", "t@t"]);
        git(d.path(), &["config", "commit.gpgsign", "false"]);
        git(d.path(), &["add", "-A"]);
        git(d.path(), &["commit", "-qm", "init"]);
        d
    }

    #[test]
    fn finds_nested_repositories() {
        let d = fixture(&[("a/x.txt", "x"), ("b/c/y.txt", "y"), ("sub/.git", "gitdir: ../.git/modules/sub"), ("node_modules/m/.git/HEAD", "")]);
        std::fs::create_dir_all(d.path().join("a/.git")).unwrap();
        std::fs::create_dir_all(d.path().join("b/c/.git")).unwrap();
        let names = |v: Vec<PathBuf>| v.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect::<Vec<_>>();
        assert_eq!(names(scan_repos(d.path(), 1, true)), vec!["a", "sub"]);
        assert_eq!(names(scan_repos(d.path(), 1, false)), vec!["a"]);
        assert_eq!(names(scan_repos(d.path(), 2, false)), vec!["a", "c"]);
        assert!(scan_repos(d.path(), 0, true).is_empty());
    }

    #[test]
    fn parsers() {
        let b = parse_branch("main...origin/main [ahead 2, behind 1]").unwrap();
        assert_eq!((b.name.as_str(), b.ahead, b.behind, b.upstream.as_deref()), ("main", 2, 1, Some("origin/main")));
        assert_eq!(parse_branch("No commits yet on dev").unwrap().name, "dev");
        assert!(parse_branch("HEAD (no branch)").unwrap().detached);
        let (br, e) = parse_status("## main\0M  a.rs\0 M b.rs\0?? c.rs\0R  new.rs\0old.rs\0UU d.rs\0", Path::new("/r"));
        assert_eq!(br.unwrap().name, "main");
        assert_eq!(e.iter().map(|x| x.rel.as_str()).collect::<Vec<_>>(), ["a.rs", "b.rs", "c.rs", "d.rs", "new.rs"]);
        assert!(e[0].staged && !e[0].unstaged);
        assert!(e[1].unstaged && !e[1].staged);
        assert!(e[2].untracked && e[3].conflict);
        assert_eq!(mark_for('?', '?'), Some('U'));
        assert_eq!(mark_for('U', 'U'), Some('!'));
        let lc = line_changes("a\nb\nc\nd", "a\nB\nc\nnew\nd");
        assert_eq!(lc.get(&1), Some(&LineChange::Mod));
        assert_eq!(lc.get(&3), Some(&LineChange::Add));
        let lc = line_changes("a\nb\nc", "a\nc");
        assert_eq!(lc.get(&1), Some(&LineChange::Del));
        assert_eq!(diff_hunks("@@ -1 +1 @@\n-a\n+b\n@@ -5 +5 @@\n x").len(), 2);
        assert_eq!(ago(100, 100 + 3 * 86_400), "3 days ago");
        assert_eq!(first_error("hint: x\nfatal: no upstream\n"), "no upstream");
    }

    #[test]
    fn stage_commit_blame() {
        let d = repo(&[("a.txt", "1\n2\n3\n4\n5\n6\n7\n8\n9\n")]);
        let r = GitRepo::discover(&crate::pfs::local(), d.path()).unwrap();
        let p = d.path().join("a.txt");
        std::fs::write(&p, "ONE\n2\n3\n4\n5\n6\n7\n8\nNINE\n").unwrap();
        let hs = diff_hunks(&r.diff(&p, false, false));
        assert_eq!(hs.len(), 2);
        r.apply_hunk(&p, &hs[0], HunkMode::Stage).unwrap();
        assert_eq!(r.index_text(&p).unwrap(), "ONE\n2\n3\n4\n5\n6\n7\n8\n9\n");
        let (_, e) = r.status().unwrap();
        assert!(e[0].staged && e[0].unstaged);
        let sha = r.commit("first line\n\nbody", false).unwrap();
        assert!(!sha.is_empty());
        assert_eq!(r.last_message(), "first line\n\nbody");
        assert_eq!(r.log(Some(&p), 10).len(), 2);
        let blame = r.blame(&p, Some(&std::fs::read_to_string(&p).unwrap()));
        assert_eq!(blame.len(), 9);
        assert_eq!(blame[0].as_ref().unwrap().summary, "first line");
        assert_eq!(blame[8].as_ref().unwrap().sha, NOT_COMMITTED);
        r.apply_hunk(&p, &diff_hunks(&r.diff(&p, false, false))[0], HunkMode::Discard).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "ONE\n2\n3\n4\n5\n6\n7\n8\n9\n");
        r.set_index_text(&p, "X\n").unwrap();
        assert_eq!(r.index_text(&p).unwrap(), "X\n");
        r.create_branch("feature").unwrap();
        assert!(r.branches().iter().any(|b| b.name == "feature" && b.current));
        r.switch_to("main").unwrap();
        r.delete_branch("feature", false).unwrap();
    }

    #[test]
    fn snapshot_and_show() {
        let d = repo(&[("a.txt", "one\n")]);
        let r = GitRepo::discover(&crate::pfs::local(), d.path()).unwrap();
        std::fs::write(d.path().join("a.txt"), "two\n").unwrap();
        std::fs::write(d.path().join("new.txt"), "n\n").unwrap();
        let sha = r.snapshot().unwrap();
        std::fs::write(d.path().join("a.txt"), "three\n").unwrap();
        assert_eq!(r.show_at(&sha, &d.path().join("a.txt")).as_deref(), Some("two\n"));
        assert_eq!(r.head_text(&d.path().join("a.txt")).as_deref(), Some("one\n"));
        assert_eq!(r.untracked(), vec![d.path().join("new.txt")]);
        let (diff, _, staged, untracked) = r.changes_for_review();
        assert!(!staged && diff.contains("+three"));
        let text = format_changes_for_agent(&diff, "", staged, &untracked, 40_000);
        assert!(text.starts_with("The uncommitted changes:\n```diff\n") && text.ends_with("New files: @new.txt"));
    }
}
