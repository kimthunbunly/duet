//! Project-wide search & replace (copane's `files/searchFiles.ts`, without the ripgrep process):
//! a parallel, .gitignore-aware walk with the `ignore` crate, line-based matching with `regex`.
//! UI-free: the app runs `search_project` on a background thread and cancels it through an
//! `AtomicBool` when the query changes.
//!
//! Matching is per line (like ripgrep): a pattern never spans a newline, and a trailing `\r` is
//! not part of the line. Columns are char indexes. Case is smart unless set: sensitive only when
//! the query has capitals.

use crate::files::is_hard_excluded;
use globset::{Glob, GlobSet, GlobSetBuilder};
use regex::{Regex, RegexBuilder};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::SystemTime;

/// Longest `LineMatch::text`, in chars; longer lines are cut to a window around the first match.
pub const MAX_LINE_CHARS: usize = 400;
/// Chars of context kept before the first match when a long line is cut.
const LEAD_CHARS: usize = 80;
/// Files are skipped as binary when this prefix holds a NUL byte.
const BINARY_SNIFF: usize = 8 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SearchOptions {
    pub query: String,
    /// The query is a regex (else literal text).
    pub regex: bool,
    /// `None`: smart case (sensitive only when the query has an uppercase char).
    pub case_sensitive: Option<bool>,
    pub whole_word: bool,
    /// Globs on the root-relative path ("src/**", "*.rs"); a bare name ("src") also matches
    /// anything inside a folder of that name. Empty: every file.
    pub include: Vec<String>,
    /// Globs as for `include`; a matching file or folder is skipped.
    pub exclude: Vec<String>,
    /// Stop starting new files once this many matches were found (a file is never half-listed,
    /// except that one file alone is capped at this many).
    pub max_results: usize,
    /// Bytes; larger files are skipped.
    pub max_file_size: u64,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            query: String::new(),
            regex: false,
            case_sensitive: None,
            whole_word: false,
            include: vec![],
            exclude: vec![],
            max_results: 10_000,
            max_file_size: 2 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LineMatch {
    /// 0-based line.
    pub line: usize,
    /// The line, cut to a window of at most `MAX_LINE_CHARS` chars around the first match.
    pub text: String,
    /// Match ranges as char columns `[start, end)` within `text` (clipped to the window).
    pub ranges: Vec<(usize, usize)>,
    /// Char column of the first match in the original line.
    pub col: usize,
}

/// What a file looked like when it was searched; `replace_in_files` skips it if it changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FileStamp {
    pub len: u64,
    pub mtime: Option<SystemTime>,
    pub hash: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FileMatches {
    pub path: PathBuf,
    /// Root-relative, forward slashes.
    pub rel: String,
    pub matches: Vec<LineMatch>,
    pub stamp: FileStamp,
}

impl FileMatches {
    pub fn match_count(&self) -> usize {
        self.matches.iter().map(|m| m.ranges.len()).sum()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SearchResults {
    /// Sorted by `rel`.
    pub files: Vec<FileMatches>,
    pub total_files: usize,
    pub total_matches: usize,
    /// `max_results` was reached: more matches may exist.
    pub truncated: bool,
    /// The cancel flag stopped the search; the results are partial.
    pub cancelled: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReplaceReport {
    /// Files rewritten.
    pub files: usize,
    pub replacements: usize,
    /// Files left alone because they changed on disk since the search (or could not be read).
    pub skipped: Vec<PathBuf>,
}

/// The compiled query.
#[derive(Debug, Clone)]
pub struct Matcher {
    re: Regex,
    regex: bool,
}

impl Matcher {
    /// Errors (an invalid regex, an empty query) are short messages for the UI.
    pub fn new(opts: &SearchOptions) -> Result<Self, String> {
        if opts.query.is_empty() {
            return Err("empty query".into());
        }
        let sensitive = opts.case_sensitive.unwrap_or_else(|| crate::search::is_case_sensitive(&opts.query));
        let mut source = if opts.regex { opts.query.clone() } else { regex::escape(&opts.query) };
        if opts.whole_word {
            source = format!(r"\b(?:{source})\b");
        }
        let re = RegexBuilder::new(&source)
            .case_insensitive(!sensitive)
            .size_limit(1 << 24)
            .build()
            .map_err(|e| short_regex_error(&e))?;
        Ok(Self { re, regex: opts.regex })
    }

    /// Non-empty matches in `line` as byte ranges.
    fn find_bytes<'a>(&'a self, line: &'a str) -> impl Iterator<Item = (usize, usize)> + 'a {
        self.re.find_iter(line).filter(|m| !m.is_empty()).map(|m| (m.start(), m.end()))
    }

    /// Replace every non-empty match in one line (no newline in it). `$1`/`${name}` expand in
    /// regex mode; the replacement is literal otherwise.
    fn replace_line(&self, line: &str, replacement: &str, out: &mut String) -> usize {
        let mut count = 0;
        let mut last = 0;
        for caps in self.re.captures_iter(line) {
            let m = caps.get(0).expect("group 0");
            if m.is_empty() {
                continue;
            }
            out.push_str(&line[last..m.start()]);
            if self.regex {
                caps.expand(replacement, out);
            } else {
                out.push_str(replacement);
            }
            last = m.end();
            count += 1;
        }
        out.push_str(&line[last..]);
        count
    }
}

fn short_regex_error(e: &regex::Error) -> String {
    match e {
        regex::Error::Syntax(s) => {
            // The last line of the multi-line message is "error: <what>".
            let msg = s.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or(s);
            msg.trim().trim_start_matches("error: ").to_string()
        }
        regex::Error::CompiledTooBig(_) => "regex too big".into(),
        _ => "invalid regex".into(),
    }
}

/// Include/exclude globs, copane style: a bare name also matches inside it (`g`, `**/g`, `**/g/**`).
struct Globs {
    include: Option<GlobSet>,
    exclude: Option<GlobSet>,
}

fn glob_set(globs: &[String]) -> Result<Option<GlobSet>, String> {
    let globs: Vec<&str> = globs.iter().map(|g| g.trim().trim_end_matches('/')).filter(|g| !g.is_empty()).collect();
    if globs.is_empty() {
        return Ok(None);
    }
    let mut b = GlobSetBuilder::new();
    for g in globs {
        let g = g.trim_start_matches("./");
        for pat in [g.to_string(), format!("**/{g}"), format!("**/{g}/**"), format!("{g}/**")] {
            b.add(Glob::new(&pat).map_err(|e| format!("bad glob {g:?}: {}", e.kind()))?);
        }
    }
    b.build().map(Some).map_err(|e| format!("bad glob: {e}"))
}

impl Globs {
    fn new(opts: &SearchOptions) -> Result<Self, String> {
        Ok(Self { include: glob_set(&opts.include)?, exclude: glob_set(&opts.exclude)? })
    }

    fn allows_file(&self, rel: &str) -> bool {
        self.include.as_ref().is_none_or(|s| s.is_match(rel)) && !self.excludes(rel)
    }

    fn excludes(&self, rel: &str) -> bool {
        self.exclude.as_ref().is_some_and(|s| s.is_match(rel))
    }
}

fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

fn is_binary(bytes: &[u8]) -> bool {
    bytes[..bytes.len().min(BINARY_SNIFF)].contains(&0)
}

/// Split off a UTF-8 BOM so columns match the editor's buffer (which drops it).
fn split_bom(text: &str) -> (&str, &str) {
    match text.strip_prefix('\u{feff}') {
        Some(rest) => ("\u{feff}", rest),
        None => ("", text),
    }
}

/// Lines of `text` without their `\n` / `\r\n`.
fn lines_of(text: &str) -> impl Iterator<Item = &str> {
    text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l))
}

fn char_col(line: &str, byte: usize) -> usize {
    line[..byte].chars().count()
}

/// One line's matches, or `None`. `cap`: most ranges to keep.
fn line_match(m: &Matcher, line_no: usize, line: &str, cap: usize) -> Option<LineMatch> {
    let bytes: Vec<(usize, usize)> = m.find_bytes(line).take(cap).collect();
    let &(first, _) = bytes.first()?;
    let col = char_col(line, first);
    // Char ranges in the whole line (walking once rather than counting from 0 per match).
    let mut ranges = Vec::with_capacity(bytes.len());
    let (mut at_byte, mut at_char) = (0, 0);
    for (s, e) in bytes {
        at_char += line[at_byte..s].chars().count();
        let start = at_char;
        at_char += line[s..e].chars().count();
        at_byte = e;
        ranges.push((start, at_char));
    }
    let len = at_char + line[at_byte..].chars().count();
    if len <= MAX_LINE_CHARS {
        return Some(LineMatch { line: line_no, text: line.to_string(), ranges, col });
    }
    let from = col.saturating_sub(LEAD_CHARS).min(len - MAX_LINE_CHARS);
    let to = from + MAX_LINE_CHARS;
    let text: String = line.chars().skip(from).take(MAX_LINE_CHARS).collect();
    let ranges = ranges
        .into_iter()
        .filter(|&(s, e)| s < to && e > from)
        .map(|(s, e)| (s.max(from) - from, e.min(to) - from))
        .collect();
    Some(LineMatch { line: line_no, text, ranges, col })
}

/// Search one file's text. Returns `None` when cancelled mid-file.
fn search_text(m: &Matcher, text: &str, cap: usize, cancel: &AtomicBool) -> Option<Vec<LineMatch>> {
    let (_, body) = split_bom(text);
    // Fast reject on the whole file: most files have no match at all.
    if !m.re.is_match(body) {
        return Some(vec![]);
    }
    let mut out = vec![];
    let mut found = 0;
    for (i, line) in lines_of(body).enumerate() {
        if i % 4096 == 0 && cancel.load(Ordering::Relaxed) {
            return None;
        }
        if found >= cap {
            break;
        }
        if let Some(lm) = line_match(m, i, line, cap - found) {
            found += lm.ranges.len().max(1);
            out.push(lm);
        }
    }
    Some(out)
}

/// Read a searchable file: `None` for unreadable, too big, binary or non-UTF-8 files.
fn read_text(path: &Path, max_size: u64) -> Option<(String, FileStamp)> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > max_size {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes.len() as u64 > max_size || is_binary(&bytes) {
        return None;
    }
    let stamp = FileStamp { len: bytes.len() as u64, mtime: meta.modified().ok(), hash: hash_bytes(&bytes) };
    String::from_utf8(bytes).ok().map(|t| (t, stamp))
}

/// Search the project under `root`. See `search_project_streaming`.
pub fn search_project(root: &Path, opts: &SearchOptions, cancel: &AtomicBool) -> Result<SearchResults, String> {
    search_project_streaming(root, opts, cancel, &|_| {})
}

/// Search the project under `root`, calling `on_file` (from walker threads, in no particular
/// order) for each file with matches as soon as it is searched. The returned files are sorted by
/// `rel`. Honours .gitignore (no parent/global ignores, as the file tree), skips `.git`,
/// `node_modules`, binary, non-UTF-8 and over-size files. When `cancel` becomes true the walk
/// stops promptly and the partial results come back with `cancelled` set.
pub fn search_project_streaming(
    root: &Path,
    opts: &SearchOptions,
    cancel: &AtomicBool,
    on_file: &(dyn Fn(&FileMatches) + Sync),
) -> Result<SearchResults, String> {
    let matcher = Matcher::new(opts)?;
    let globs = Globs::new(opts)?;
    let max_results = opts.max_results.max(1);
    let max_size = opts.max_file_size;
    let found = AtomicUsize::new(0);
    let truncated = AtomicBool::new(false);
    let files = Mutex::new(Vec::<FileMatches>::new());
    let is_home = dirs::home_dir().is_some_and(|h| h == root);

    let walker = ignore::WalkBuilder::new(root)
        .hidden(false)
        .git_ignore(true)
        .git_global(false)
        .git_exclude(false)
        .require_git(false)
        .parents(false)
        .filter_entry(move |e| {
            let name = e.file_name().to_string_lossy();
            !(is_hard_excluded(&name) || is_home && e.depth() == 1 && name.starts_with('.'))
        })
        .build_parallel();

    walker.run(|| {
        let (matcher, globs, found, truncated, files) = (&matcher, &globs, &found, &truncated, &files);
        Box::new(move |res| {
            use ignore::WalkState;
            if cancel.load(Ordering::Relaxed) || truncated.load(Ordering::Relaxed) {
                return WalkState::Quit;
            }
            let Ok(entry) = res else { return WalkState::Continue };
            let Ok(rel) = entry.path().strip_prefix(root) else { return WalkState::Continue };
            let rel = rel.to_string_lossy().replace('\\', "/");
            if rel.is_empty() {
                return WalkState::Continue;
            }
            let Some(ft) = entry.file_type() else { return WalkState::Continue };
            if ft.is_dir() {
                return if globs.excludes(&rel) { WalkState::Skip } else { WalkState::Continue };
            }
            if !globs.allows_file(&rel) {
                return WalkState::Continue;
            }
            let Some((text, stamp)) = read_text(entry.path(), max_size) else { return WalkState::Continue };
            let Some(matches) = search_text(matcher, &text, max_results, cancel) else { return WalkState::Quit };
            if matches.is_empty() {
                return WalkState::Continue;
            }
            let fm = FileMatches { path: entry.path().to_path_buf(), rel, matches, stamp };
            let n = fm.match_count();
            let before = found.fetch_add(n, Ordering::Relaxed);
            if before >= max_results {
                // Another thread filled the quota while this file was searched.
                truncated.store(true, Ordering::Relaxed);
                return WalkState::Quit;
            }
            on_file(&fm);
            files.lock().unwrap_or_else(|p| p.into_inner()).push(fm);
            if before + n >= max_results {
                truncated.store(true, Ordering::Relaxed);
                return WalkState::Quit;
            }
            WalkState::Continue
        })
    });

    let mut files = files.into_inner().unwrap_or_else(|p| p.into_inner());
    files.sort_by(|a, b| a.rel.cmp(&b.rel));
    let total_matches = files.iter().map(FileMatches::match_count).sum();
    Ok(SearchResults {
        total_files: files.len(),
        total_matches,
        files,
        truncated: truncated.load(Ordering::Relaxed),
        cancelled: cancel.load(Ordering::Relaxed),
    })
}

/// Replace in `text` line by line, keeping each line's ending (`\n` or `\r\n`). `only`: replace
/// just on these 0-based lines (sorted or not); `None`: every line.
fn replace_lines(m: &Matcher, text: &str, replacement: &str, only: Option<&[usize]>) -> (String, usize) {
    let (bom, body) = split_bom(text);
    let mut out = String::with_capacity(text.len());
    out.push_str(bom);
    let mut count = 0;
    let mut first = true;
    for (i, raw) in body.split('\n').enumerate() {
        if !first {
            out.push('\n');
        }
        first = false;
        let (line, cr) = match raw.strip_suffix('\r') {
            Some(l) => (l, "\r"),
            None => (raw, ""),
        };
        if only.is_some_and(|o| !o.contains(&i)) {
            out.push_str(raw);
            continue;
        }
        count += m.replace_line(line, replacement, &mut out);
        out.push_str(cr);
    }
    (out, count)
}

/// Replace every match in an (open, possibly unsaved) buffer's text. `$1`, `${name}` expand in
/// regex mode (write `${1}x` when a word char follows); the replacement is literal otherwise.
/// Line endings are kept. Returns the new text and the number of replacements.
pub fn replace_in_text(text: &str, opts: &SearchOptions, replacement: &str) -> Result<(String, usize), String> {
    let m = Matcher::new(opts)?;
    Ok(replace_lines(&m, text, replacement, None))
}

/// As `replace_in_text`, but only on the 0-based lines in `only` (`None`: every line), and
/// skipping the lines in `skip` (matches the user hid).
pub fn replace_in_text_lines(
    text: &str,
    opts: &SearchOptions,
    replacement: &str,
    only: Option<&[usize]>,
    skip: &[usize],
) -> Result<(String, usize), String> {
    let m = Matcher::new(opts)?;
    if skip.is_empty() {
        return Ok(replace_lines(&m, text, replacement, only));
    }
    let lines: Vec<usize> = match only {
        Some(o) => o.iter().copied().filter(|l| !skip.contains(l)).collect(),
        None => (0..text.split('\n').count()).filter(|l| !skip.contains(l)).collect(),
    };
    Ok(replace_lines(&m, text, replacement, Some(&lines)))
}

/// What one match becomes: `replacement` with `$1` / `${name}` expanded in regex mode.
pub fn preview_replacement(opts: &SearchOptions, matched: &str, replacement: &str) -> String {
    if !opts.regex {
        return replacement.to_string();
    }
    match Matcher::new(opts) {
        Ok(m) => match m.re.captures(matched) {
            Some(caps) => {
                let mut out = String::new();
                caps.expand(replacement, &mut out);
                out
            }
            None => replacement.to_string(),
        },
        Err(_) => replacement.to_string(),
    }
}

/// The files field ("src/**, !*.test.ts"): comma separated; `!` excludes. Returns (include, exclude).
pub fn parse_globs(field: &str) -> (Vec<String>, Vec<String>) {
    let mut include = vec![];
    let mut exclude = vec![];
    for g in field.split(',').map(str::trim).filter(|g| !g.is_empty()) {
        match g.strip_prefix('!') {
            Some(x) if !x.trim().is_empty() => exclude.push(x.trim().to_string()),
            Some(_) => {}
            None => include.push(g.to_string()),
        }
    }
    (include, exclude)
}

/// Rewrite files on disk. Only the lines listed in each `FileMatches` are touched (so callers can
/// drop files or lines from a search's results to replace a selection), and every match on those
/// lines is replaced, re-matched against the current file. A file whose length, mtime or content
/// hash differs from its `stamp` is skipped (listed in `skipped`); so is one that can't be read.
/// Write failures abort with an error naming the file (earlier files stay rewritten).
pub fn replace_in_files(fs: &dyn crate::pfs::ProjectFs, files: &[FileMatches], opts: &SearchOptions, replacement: &str) -> Result<ReplaceReport, String> {
    let m = Matcher::new(opts)?;
    let mut report = ReplaceReport::default();
    for f in files {
        if f.matches.is_empty() {
            continue;
        }
        let Ok(bytes) = fs.read(&f.path) else {
            report.skipped.push(f.path.clone());
            continue;
        };
        let mtime = fs.stat(&f.path).ok().and_then(|m| m.mtime);
        if (FileStamp { len: bytes.len() as u64, mtime, hash: hash_bytes(&bytes) }) != f.stamp {
            report.skipped.push(f.path.clone());
            continue;
        }
        let Ok(text) = std::str::from_utf8(&bytes) else {
            report.skipped.push(f.path.clone());
            continue;
        };
        let lines: Vec<usize> = f.matches.iter().map(|l| l.line).collect();
        let (new, n) = replace_lines(&m, text, replacement, Some(&lines));
        if n == 0 || new == text {
            continue;
        }
        // In place (not temp + rename) to keep the file's permissions and inode, as `fileio`.
        fs.write(&f.path, new.as_bytes()).map_err(|e| format!("{}: {e}", f.rel))?;
        report.files += 1;
        report.replacements += n;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::AtomicU32;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let p = std::env::temp_dir().join(format!(
                "duet-psearch-{}-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed),
                SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
            ));
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
        fn write(&self, rel: &str, data: impl AsRef<[u8]>) {
            let p = self.0.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, data).unwrap();
        }
        fn read(&self, rel: &str) -> String {
            fs::read_to_string(self.0.join(rel)).unwrap()
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn opts(q: &str) -> SearchOptions {
        SearchOptions { query: q.into(), ..Default::default() }
    }

    fn run(dir: &TempDir, o: &SearchOptions) -> SearchResults {
        search_project(&dir.0, o, &AtomicBool::new(false)).unwrap()
    }

    fn rels(r: &SearchResults) -> Vec<&str> {
        r.files.iter().map(|f| f.rel.as_str()).collect()
    }

    #[test]
    fn gitignore_and_hard_excludes() {
        let d = TempDir::new();
        d.write(".gitignore", "target/\n*.log\n");
        d.write("a.rs", "needle\n");
        d.write("b.log", "needle\n");
        d.write("target/x.rs", "needle\n");
        d.write(".git/config", "needle\n");
        d.write("node_modules/m.js", "needle\n");
        d.write("src/c.rs", "no\nfoo needle bar needle\n");
        let r = run(&d, &opts("needle"));
        assert_eq!(rels(&r), ["a.rs", "src/c.rs"]);
        assert_eq!((r.total_files, r.total_matches, r.truncated, r.cancelled), (2, 3, false, false));
        let lm = &r.files[1].matches[0];
        assert_eq!((lm.line, lm.col, lm.ranges.clone()), (1, 4, vec![(4, 10), (15, 21)]));
    }

    #[test]
    fn smart_case_and_explicit_case() {
        let d = TempDir::new();
        d.write("a.txt", "Foo\nfoo\n");
        assert_eq!(run(&d, &opts("foo")).total_matches, 2);
        assert_eq!(run(&d, &opts("Foo")).total_matches, 1);
        let o = SearchOptions { case_sensitive: Some(true), ..opts("foo") };
        assert_eq!(run(&d, &o).total_matches, 1);
        let o = SearchOptions { case_sensitive: Some(false), ..opts("Foo") };
        assert_eq!(run(&d, &o).total_matches, 2);
    }

    #[test]
    fn whole_word_and_literal() {
        let d = TempDir::new();
        d.write("a.txt", "cat concat cat.x a.b\n");
        let o = SearchOptions { whole_word: true, ..opts("cat") };
        assert_eq!(run(&d, &o).total_matches, 2);
        // Literal: the dot is not a wildcard.
        assert_eq!(run(&d, &opts("a.b")).total_matches, 1);
        assert_eq!(run(&d, &opts("t.x")).total_matches, 1);
    }

    #[test]
    fn invalid_regex_is_an_error() {
        let d = TempDir::new();
        let o = SearchOptions { regex: true, ..opts("(a") };
        let err = search_project(&d.0, &o, &AtomicBool::new(false)).unwrap_err();
        assert!(!err.is_empty() && !err.contains('\n'), "{err}");
        assert!(search_project(&d.0, &opts(""), &AtomicBool::new(false)).is_err());
    }

    #[test]
    fn include_exclude_globs() {
        let d = TempDir::new();
        d.write("src/a.rs", "x\n");
        d.write("src/a.ts", "x\n");
        d.write("src/gen/b.rs", "x\n");
        d.write("docs/c.rs", "x\n");
        let o = SearchOptions { include: vec!["*.rs".into()], ..opts("x") };
        assert_eq!(rels(&run(&d, &o)), ["docs/c.rs", "src/a.rs", "src/gen/b.rs"]);
        let o = SearchOptions { include: vec!["src".into()], exclude: vec!["gen".into(), "*.ts".into()], ..opts("x") };
        assert_eq!(rels(&run(&d, &o)), ["src/a.rs"]);
        let o = SearchOptions { include: vec!["src/**/*.rs".into()], ..opts("x") };
        assert_eq!(rels(&run(&d, &o)), ["src/a.rs", "src/gen/b.rs"]);
    }

    #[test]
    fn binary_large_and_non_utf8_skipped() {
        let d = TempDir::new();
        d.write("bin.dat", b"needle\0\x01\x02");
        d.write("latin1.txt", b"needle \xe9\n");
        d.write("big.txt", format!("needle\n{}", "x".repeat(4096)));
        d.write("ok.txt", "needle\n");
        let o = SearchOptions { max_file_size: 1024, ..opts("needle") };
        assert_eq!(rels(&run(&d, &o)), ["ok.txt"]);
    }

    #[test]
    fn long_lines_are_windowed() {
        let d = TempDir::new();
        d.write("a.txt", format!("{}needle{}", "é".repeat(1000), "y".repeat(1000)));
        let r = run(&d, &opts("needle"));
        let lm = &r.files[0].matches[0];
        assert_eq!(lm.col, 1000);
        assert_eq!(lm.text.chars().count(), MAX_LINE_CHARS);
        let (s, e) = lm.ranges[0];
        assert_eq!(lm.text.chars().skip(s).take(e - s).collect::<String>(), "needle");
    }

    #[test]
    fn max_results_truncates() {
        let d = TempDir::new();
        for i in 0..20 {
            d.write(&format!("f{i}.txt"), "x x\n");
        }
        let o = SearchOptions { max_results: 5, ..opts("x") };
        let r = run(&d, &o);
        assert!(r.truncated);
        assert!(r.total_matches >= 5 && r.total_matches < 40, "{}", r.total_matches);
    }

    #[test]
    fn cancel_stops_the_search() {
        let d = TempDir::new();
        for i in 0..50 {
            d.write(&format!("f{i}.txt"), "needle\n");
        }
        let cancel = AtomicBool::new(true);
        let r = search_project(&d.0, &opts("needle"), &cancel).unwrap();
        assert!(r.cancelled);
        assert!(r.files.is_empty());
        // Cancelled from the callback: stops well before every file.
        let cancel = AtomicBool::new(false);
        let r = search_project_streaming(&d.0, &opts("needle"), &cancel, &|_| cancel.store(true, Ordering::Relaxed)).unwrap();
        assert!(r.cancelled && r.total_files < 50, "{}", r.total_files);
    }

    #[test]
    fn streaming_callback_sees_every_file() {
        let d = TempDir::new();
        d.write("a.txt", "x\n");
        d.write("b/c.txt", "x\n");
        let seen = Mutex::new(vec![]);
        let r = search_project_streaming(&d.0, &opts("x"), &AtomicBool::new(false), &|f| seen.lock().unwrap().push(f.rel.clone())).unwrap();
        let mut seen = seen.into_inner().unwrap();
        seen.sort();
        assert_eq!(seen, rels(&r));
    }

    #[test]
    fn replace_text_with_captures_and_literal() {
        let o = SearchOptions { regex: true, ..opts(r"(\w+)=(\d+)") };
        let (t, n) = replace_in_text("a=1, b=2\r\nc=3\n", &o, "${2}:$1").unwrap();
        assert_eq!((t.as_str(), n), ("1:a, 2:b\r\n3:c\n", 3));
        // Literal mode: `$1` is not expanded, regex chars are not special.
        let (t, n) = replace_in_text("a.b axb", &opts("a.b"), "$1").unwrap();
        assert_eq!((t.as_str(), n), ("$1 axb", 1));
        // Empty matches are not replacements.
        let o = SearchOptions { regex: true, ..opts("x*") };
        assert_eq!(replace_in_text("abxc", &o, "-").unwrap(), ("ab-c".to_string(), 1));
        assert!(replace_in_text("a", &SearchOptions { regex: true, ..opts("[") }, "b").is_err());
    }

    #[test]
    fn replace_in_files_preserves_crlf_and_respects_selection() {
        let d = TempDir::new();
        d.write("a.txt", "foo 1\r\nbar\r\nfoo 2\r\n");
        d.write("b.txt", "\u{feff}foo\nfoo\n");
        d.write("c.txt", "foo\n");
        let o = SearchOptions { regex: true, ..opts(r"foo (\d)") };
        let r = run(&d, &o);
        assert_eq!(rels(&r), ["a.txt"]);
        let rep = replace_in_files(&crate::pfs::LocalFs, &r.files, &o, "baz-$1").unwrap();
        assert_eq!((rep.files, rep.replacements), (1, 2));
        assert_eq!(d.read("a.txt"), "baz-1\r\nbar\r\nbaz-2\r\n");

        // A selection: drop c.txt and b.txt's second line.
        let o = opts("foo");
        let mut r = run(&d, &o);
        assert_eq!(rels(&r), ["b.txt", "c.txt"]);
        assert_eq!(r.files[0].matches[0].col, 0, "BOM is not a column");
        r.files.truncate(1);
        r.files[0].matches.truncate(1);
        let rep = replace_in_files(&crate::pfs::LocalFs, &r.files, &o, "qux").unwrap();
        assert_eq!((rep.files, rep.replacements), (1, 1));
        assert_eq!(d.read("b.txt"), "\u{feff}qux\nfoo\n");
        assert_eq!(d.read("c.txt"), "foo\n");
    }

    #[test]
    fn replace_skips_files_changed_since_search() {
        let d = TempDir::new();
        d.write("a.txt", "foo\n");
        d.write("b.txt", "foo\n");
        let o = opts("foo");
        let r = run(&d, &o);
        d.write("a.txt", "foo changed\n");
        let rep = replace_in_files(&crate::pfs::LocalFs, &r.files, &o, "bar").unwrap();
        assert_eq!((rep.files, rep.replacements), (1, 1));
        assert_eq!(rep.skipped, vec![d.0.join("a.txt")]);
        assert_eq!(d.read("a.txt"), "foo changed\n");
        assert_eq!(d.read("b.txt"), "bar\n");
    }

    #[test]
    fn globs_field() {
        let (i, e) = parse_globs(" src/**, !*.test.ts ,, ! ,lib");
        assert_eq!(i, vec!["src/**", "lib"]);
        assert_eq!(e, vec!["*.test.ts"]);
    }

    #[test]
    fn replace_on_some_lines() {
        let o = opts("a");
        let (t, n) = replace_in_text_lines("a\na\na\n", &o, "b", Some(&[0, 2]), &[]).unwrap();
        assert_eq!((t.as_str(), n), ("b\na\nb\n", 2));
        let (t, n) = replace_in_text_lines("a\r\na\r\na", &o, "b", None, &[1]).unwrap();
        assert_eq!((t.as_str(), n), ("b\r\na\r\nb", 2));
    }

    #[test]
    fn previews_regex_groups() {
        let o = SearchOptions { query: r"(\w+)=(\d)".into(), regex: true, ..Default::default() };
        assert_eq!(preview_replacement(&o, "x=1", "$2:$1"), "1:x");
        assert_eq!(preview_replacement(&opts("x"), "x", "$1"), "$1");
    }
}
