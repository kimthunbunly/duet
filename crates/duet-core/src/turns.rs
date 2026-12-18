//! What the AI changed, prompt by prompt (copane's `ai/turns.ts`), so a whole turn, one file or
//! one change can be undone.
//!
//! A turn starts when you submit a prompt while the AI is idle and ends when it goes quiet. At the
//! start the working tree is snapshotted with `git stash create` plus the untracked files'
//! contents, so each changed file's "before" is exact; without git, an open tab's last disk text
//! is the fallback. Binary or huge files can't be undone.

use crate::diff::{hunks, revert_hunk};
use crate::fileio::hash_text;
use crate::git::GitRepo;
use crate::pfs::Fs;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

const MAX_TURNS: usize = 30;
const MAX_UNTRACKED_BYTES: u64 = 1_000_000;
const MAX_FILE_BYTES: usize = 1_000_000;

#[derive(Debug, Clone, PartialEq)]
pub struct TurnFile {
    pub path: PathBuf,
    /// Content before the turn; `None` when the file didn't exist.
    pub before: Option<String>,
    /// False when the content before is unknown (binary, ignored, no git): no undo.
    pub known: bool,
    /// Hash of the content when the turn ended, to tell whether it was edited since.
    pub after_hash: Option<Option<u64>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Turn {
    pub id: u64,
    pub started_at: SystemTime,
    pub ended: bool,
    pub prompt: String,
    pub files: Vec<TurnFile>,
}

struct Snapshot {
    sha: Option<String>,
    untracked: HashMap<PathBuf, Option<String>>,
}

pub struct TurnLog {
    fs: Fs,
    pub turns: Vec<Turn>,
    current: Option<Turn>,
    snapshot: Option<Snapshot>,
    next_id: u64,
    repo: Option<GitRepo>,
    /// Paths Duet itself just wrote (a save, an undo), with the content: not the AI's edits.
    own_writes: HashMap<PathBuf, (Option<u64>, Instant)>,
    /// Bumped on every change, for views that cache.
    pub version: u64,
}

fn read(fs: &Fs, path: &Path) -> Option<String> {
    fs.read_to_string(path).ok().map(|t| t.replace("\r\n", "\n"))
}

impl TurnLog {
    pub fn new(fs: Fs, root: &Path) -> Self {
        let repo = GitRepo::discover(&fs, root);
        Self::with_repo(fs, repo)
    }

    /// With the repository already found (opening a project finds it once for everything).
    pub fn with_repo(fs: Fs, repo: Option<GitRepo>) -> Self {
        Self {
            fs,
            turns: vec![],
            current: None,
            snapshot: None,
            next_id: 1,
            repo,
            own_writes: HashMap::new(),
            version: 0,
        }
    }

    pub fn is_open(&self) -> bool {
        self.current.is_some()
    }

    /// Files the running turn has changed so far.
    pub fn editing(&self) -> Vec<PathBuf> {
        self.current.as_ref().map(|t| t.files.iter().map(|f| f.path.clone()).collect()).unwrap_or_default()
    }

    /// You submitted a prompt: starts a turn unless one is running.
    pub fn begin(&mut self, prompt: &str) {
        if self.current.is_some() {
            return;
        }
        self.current = Some(Turn { id: self.next_id, started_at: SystemTime::now(), ended: false, prompt: prompt.trim().to_string(), files: vec![] });
        self.next_id += 1;
        self.snapshot = Some(self.take_snapshot());
    }

    /// The AI went quiet: the turn is over. Turns that changed nothing are dropped.
    pub fn end(&mut self) {
        let Some(mut turn) = self.current.take() else { return };
        self.snapshot = None;
        if turn.files.is_empty() {
            return;
        }
        turn.ended = true;
        for f in &mut turn.files {
            f.after_hash = Some(read(&self.fs, &f.path).map(|t| hash_text(&t)));
        }
        self.publish(Some(turn));
    }

    /// Duet is about to write this content (a save or an undo): when the watcher reports it, it
    /// isn't the AI's. Forgotten after 10 s.
    pub fn expect_own_write(&mut self, path: &Path, content: Option<&str>) {
        self.own_writes.insert(path.to_path_buf(), (content.map(hash_text), Instant::now()));
    }

    /// A file changed on disk. `hint`: an open tab's last known disk text, for when git can't say
    /// what the file held before. Returns whether the turn took it.
    pub fn file_changed(&mut self, path: &Path, hint: Option<&str>) -> bool {
        self.own_writes.retain(|_, (_, at)| at.elapsed() < Duration::from_secs(10));
        if let Some((expected, _)) = self.own_writes.get(path)
            && read(&self.fs, path).map(|t| hash_text(&t)) == *expected
        {
            self.own_writes.remove(path);
            return false;
        }
        let Some(turn) = &self.current else { return false };
        if turn.files.iter().any(|f| f.path == path) {
            return false; // the first "before" is the one that counts
        }
        let file = self.before(path, hint);
        // Neither there before nor now (a temp file of an atomic save): nothing to undo.
        if file.known && file.before.is_none() && !self.fs.exists(path) {
            return false;
        }
        self.current.as_mut().unwrap().files.push(file);
        self.publish(None);
        true
    }

    /// Files of a turn changed since it ended: undoing would drop those edits.
    pub fn edited_since(&self, turn: &Turn) -> Vec<PathBuf> {
        turn.files
            .iter()
            .filter(|f| f.after_hash.is_some_and(|h| read(&self.fs, &f.path).map(|t| hash_text(&t)) != h))
            .map(|f| f.path.clone())
            .collect()
    }

    /// Put files back as they were before the turn (all, or `paths`). Returns how many.
    pub fn undo(&mut self, turn_id: u64, paths: Option<&[PathBuf]>) -> usize {
        let Some(turn) = self.turns.iter().find(|t| t.id == turn_id).cloned() else { return 0 };
        let fs = self.fs.clone();
        let mut n = 0;
        for f in &turn.files {
            if !f.known || paths.is_some_and(|p| !p.contains(&f.path)) {
                continue;
            }
            self.expect_own_write(&f.path, f.before.as_deref());
            let ok = match &f.before {
                None => fs.remove_file(&f.path).is_ok() || !fs.exists(&f.path),
                Some(text) => f.path.parent().is_some_and(|d| fs.create_dir_all(d).is_ok()) && fs.write(&f.path, text.as_bytes()).is_ok(),
            };
            if ok {
                n += 1;
            }
        }
        n
    }

    /// Undo one change (hunk) of a turn's file.
    pub fn undo_hunk(&mut self, turn_id: u64, path: &Path, index: usize) -> bool {
        let Some(f) = self.turns.iter().find(|t| t.id == turn_id).and_then(|t| t.files.iter().find(|f| f.path == path)).cloned() else { return false };
        let (Some(before), true) = (&f.before, f.known) else { return false };
        let Some(now) = read(&self.fs, path) else { return false };
        let Some(h) = hunks(before, &now).into_iter().nth(index) else { return false };
        let next = revert_hunk(&now, &h);
        self.expect_own_write(path, Some(&next));
        self.fs.write(path, next.as_bytes()).is_ok()
    }

    fn publish(&mut self, ended: Option<Turn>) {
        if let Some(t) = ended {
            self.turns.retain(|x| x.id != t.id);
            self.turns.push(t);
        } else if let Some(cur) = &self.current {
            // The running turn shows in the list too, with what it changed so far.
            self.turns.retain(|x| x.id != cur.id);
            self.turns.push(cur.clone());
        }
        let excess = self.turns.len().saturating_sub(MAX_TURNS);
        self.turns.drain(..excess);
        self.version += 1;
    }

    fn take_snapshot(&self) -> Snapshot {
        let Some(repo) = &self.repo else { return Snapshot { sha: None, untracked: HashMap::new() } };
        let sha = repo.snapshot();
        let mut untracked = HashMap::new();
        let mut total = 0u64;
        for p in repo.untracked() {
            let size = self.fs.stat(&p).map(|m| m.len).unwrap_or(0);
            if total + size > MAX_UNTRACKED_BYTES {
                untracked.insert(p, None);
                continue;
            }
            total += size;
            let text = self.fs.read(&p).ok().filter(|b| !b.contains(&0)).and_then(|b| String::from_utf8(b).ok());
            untracked.insert(p, text);
        }
        Snapshot { sha, untracked }
    }

    fn before(&self, path: &Path, hint: Option<&str>) -> TurnFile {
        let unknown = TurnFile { path: path.to_path_buf(), before: None, known: false, after_hash: None };
        let known = |before: Option<String>| TurnFile { path: path.to_path_buf(), before, known: true, after_hash: None };
        let snap = self.snapshot.as_ref();
        if let (Some(repo), Some(snap)) = (&self.repo, snap)
            && path.starts_with(&repo.top)
        {
            if let Some(text) = snap.untracked.get(path) {
                return match text {
                    Some(t) => known(Some(t.clone())),
                    None => unknown,
                };
            }
            if let Some(sha) = &snap.sha {
                if let Some(at_start) = repo.show_at(sha, path) {
                    return if at_start.contains('\0') || at_start.len() > MAX_FILE_BYTES { unknown } else { known(Some(at_start)) };
                }
                // Not tracked, not untracked: new in this turn, unless git ignores it.
                if repo.is_ignored(path) {
                    return match hint {
                        Some(h) => known(Some(h.to_string())),
                        None => unknown,
                    };
                }
                return known(None);
            }
        }
        match hint {
            Some(h) if !h.contains('\0') && h.len() <= MAX_FILE_BYTES => known(Some(h.to_string())),
            _ => unknown,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::tests::repo;

    #[test]
    fn records_and_undoes_a_turn() {
        let d = repo(&[("a.txt", "one\ntwo\n"), ("b.txt", "b\n")]);
        let root = d.path();
        std::fs::write(root.join("u.txt"), "untracked\n").unwrap();
        let mut log = TurnLog::new(crate::pfs::local(), root);
        log.begin("fix it");
        // The AI edits a tracked file, an untracked one, and creates a new one.
        std::fs::write(root.join("a.txt"), "one\nTWO\n").unwrap();
        std::fs::write(root.join("u.txt"), "changed\n").unwrap();
        std::fs::write(root.join("new.txt"), "new\n").unwrap();
        for p in ["a.txt", "u.txt", "new.txt"] {
            assert!(log.file_changed(&root.join(p), None));
        }
        // Our own save isn't the AI's.
        log.expect_own_write(&root.join("b.txt"), Some("mine\n"));
        std::fs::write(root.join("b.txt"), "mine\n").unwrap();
        assert!(!log.file_changed(&root.join("b.txt"), None));
        log.end();
        let t = log.turns.last().unwrap().clone();
        assert_eq!(t.prompt, "fix it");
        assert_eq!(t.files.len(), 3);
        assert_eq!(t.files[0].before.as_deref(), Some("one\ntwo\n"));
        assert_eq!(t.files[1].before.as_deref(), Some("untracked\n"));
        assert_eq!(t.files[2].before, None);
        assert!(log.edited_since(&t).is_empty());
        assert_eq!(log.undo(t.id, None), 3);
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "one\ntwo\n");
        assert_eq!(std::fs::read_to_string(root.join("u.txt")).unwrap(), "untracked\n");
        assert!(!root.join("new.txt").exists());
    }

    #[test]
    fn empty_turns_are_dropped() {
        let d = repo(&[("a.txt", "x")]);
        let mut log = TurnLog::new(crate::pfs::local(), d.path());
        log.begin("hi");
        log.end();
        assert!(log.turns.is_empty());
    }
}
