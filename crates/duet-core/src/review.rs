//! Reviewing the AI's edits (copane's `ai/review.ts`). Every file an AI turn changed keeps a
//! review base: the text as you last accepted it (at first, the file before the turn). What
//! differs from the base is an unreviewed AI change: marked in the gutter, stepped through with
//! Alt+N, accepted (the base takes the change) or undone (the buffer takes the base lines). A file
//! that matches its base again drops out. Kept across restarts in the state folder.

use crate::diff::{Hunk, apply_hunk, hunks};
use crate::turns::TurnLog;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

const MAX_SAVED_FILE: usize = 1_000_000;
const MAX_SAVED_TOTAL: usize = 20_000_000;

#[derive(Default)]
pub struct AiReview {
    /// Review base per path, in the order files were first changed.
    bases: Vec<(PathBuf, String)>,
    /// turn id + path already taken in.
    seen: HashSet<(u64, PathBuf)>,
    /// Bumped on every change, for views that cache.
    pub version: u64,
    /// Bases changed since the last save.
    pub dirty: bool,
}

/// `$XDG_STATE_HOME/duet/review/<hash>.json`, else `~/.local/state/duet/review/<hash>.json`.
pub fn review_state_path(root: &Path) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let base = std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".local").join("state")))
        .unwrap_or_else(|| PathBuf::from("."));
    let mut h = std::collections::hash_map::DefaultHasher::new();
    root.hash(&mut h);
    base.join("duet").join("review").join(format!("{:x}.json", h.finish()))
}

fn lf(s: &str) -> String {
    s.replace("\r\n", "\n")
}

impl AiReview {
    fn bump(&mut self) {
        self.version += 1;
        self.dirty = true;
    }

    /// Take in the files of AI turns as they are recorded. The earliest unreviewed turn's
    /// "before" stays the base: later turns add to the change.
    pub fn take(&mut self, turns: &TurnLog) {
        let mut changed = false;
        for t in &turns.turns {
            for f in &t.files {
                if !f.known || !self.seen.insert((t.id, f.path.clone())) {
                    continue;
                }
                if !self.has(&f.path) {
                    self.bases.push((f.path.clone(), lf(f.before.as_deref().unwrap_or(""))));
                    changed = true;
                }
            }
        }
        if changed {
            self.bump();
        }
    }

    pub fn files(&self) -> Vec<PathBuf> {
        self.bases.iter().map(|(p, _)| p.clone()).collect()
    }
    pub fn len(&self) -> usize {
        self.bases.len()
    }
    pub fn is_empty(&self) -> bool {
        self.bases.is_empty()
    }
    pub fn has(&self, path: &Path) -> bool {
        self.bases.iter().any(|(p, _)| p == path)
    }
    pub fn base(&self, path: &Path) -> Option<&str> {
        self.bases.iter().find(|(p, _)| p == path).map(|(_, b)| b.as_str())
    }

    /// Unreviewed changes of a file against `current`.
    pub fn changes(&self, path: &Path, current: &str) -> Vec<Hunk> {
        match self.base(path) {
            Some(b) if b != current => hunks(b, current),
            _ => vec![],
        }
    }

    /// The change becomes part of the base.
    pub fn accept(&mut self, path: &Path, h: &Hunk, current: &str) {
        if let Some((_, base)) = self.bases.iter_mut().find(|(p, _)| p == path) {
            *base = apply_hunk(base, h);
            self.bump();
        }
        self.check(path, Some(current));
    }

    pub fn accept_file(&mut self, path: &Path) {
        let n = self.bases.len();
        self.bases.retain(|(p, _)| p != path);
        if self.bases.len() != n {
            self.bump();
        }
    }

    /// Accept every file under a folder; returns how many.
    pub fn accept_under(&mut self, dir: &Path) -> usize {
        let n = self.bases.len();
        self.bases.retain(|(p, _)| !p.starts_with(dir));
        let removed = n - self.bases.len();
        if removed > 0 {
            self.bump();
        }
        removed
    }

    pub fn accept_all(&mut self) {
        if !self.bases.is_empty() {
            self.bases.clear();
            self.bump();
        }
    }

    /// Drop the file once it matches its base again (or is gone: `now` is `None`).
    pub fn check(&mut self, path: &Path, now: Option<&str>) {
        let Some(base) = self.base(path) else { return };
        if now.is_none_or(|t| lf(t) == base) {
            self.accept_file(path);
        }
    }

    /// Bring back what was left to review last session.
    pub fn load(&mut self, state: &Path) {
        let Ok(text) = std::fs::read_to_string(state) else { return };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else { return };
        let Some(files) = v.get("files").and_then(|f| f.as_array()) else { return };
        for entry in files {
            if let (Some(p), Some(b)) = (entry.get(0).and_then(|x| x.as_str()), entry.get(1).and_then(|x| x.as_str()))
                && !self.has(Path::new(p))
            {
                self.bases.push((PathBuf::from(p), b.to_string()));
            }
        }
        self.version += 1;
    }

    /// Write the bases (or delete the file when nothing is left).
    pub fn save(&mut self, state: &Path, root: &Path) {
        self.dirty = false;
        if self.bases.is_empty() {
            let _ = std::fs::remove_file(state);
            return;
        }
        let mut total = 0;
        let mut files = vec![];
        for (p, b) in &self.bases {
            if b.len() > MAX_SAVED_FILE || total + b.len() > MAX_SAVED_TOTAL {
                continue;
            }
            total += b.len();
            files.push(serde_json::json!([p.to_string_lossy(), b]));
        }
        let json = serde_json::json!({ "root": root.to_string_lossy(), "files": files });
        if let Some(d) = state.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::write(state, json.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::tests::repo;

    #[test]
    fn review_flow() {
        let d = repo(&[("a.txt", "1\n2\n3\n4\n5\n")]);
        let p = d.path().join("a.txt");
        let mut log = TurnLog::new(crate::pfs::local(), d.path());
        log.begin("go");
        std::fs::write(&p, "1\nX\n3\n4\nY\n").unwrap();
        log.file_changed(&p, None);
        log.end();
        let mut r = AiReview::default();
        r.take(&log);
        r.take(&log);
        assert_eq!(r.files(), vec![p.clone()]);
        let now = std::fs::read_to_string(&p).unwrap();
        let hs = r.changes(&p, &now);
        assert_eq!(hs.len(), 2);
        r.accept(&p, &hs[0], &now);
        assert_eq!(r.changes(&p, &now).len(), 1);
        // Undoing the other change by hand brings the file back to its base: it drops out.
        r.check(&p, Some("1\nX\n3\n4\n5\n"));
        assert!(r.is_empty());

        // Saved and loaded again.
        r.take(&log); // already seen: nothing comes back
        assert!(r.is_empty());
        let mut r2 = AiReview::default();
        r2.bases.push((p.clone(), "base".into()));
        let state = d.path().join("state.json");
        r2.save(&state, d.path());
        let mut r3 = AiReview::default();
        r3.load(&state);
        assert_eq!(r3.base(&p), Some("base"));
    }
}
