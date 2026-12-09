//! The `git` commands the AI loop needs (a subset of copane's `git/repo.ts`; phase 6 grows it).
//! Read-only commands pass `--no-optional-locks`, so they never fight a running git for the index.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, Clone)]
pub struct GitRepo {
    /// The working tree's top folder.
    pub top: PathBuf,
}

pub struct Run {
    pub ok: bool,
    pub out: String,
    pub err: String,
}

pub fn run_git(cwd: &Path, args: &[&str]) -> Run {
    match Command::new("git").args(args).current_dir(cwd).env("GIT_TERMINAL_PROMPT", "0").stdin(Stdio::null()).output() {
        Ok(o) => Run { ok: o.status.success(), out: String::from_utf8_lossy(&o.stdout).into_owned(), err: String::from_utf8_lossy(&o.stderr).into_owned() },
        Err(e) => Run { ok: false, out: String::new(), err: e.to_string() },
    }
}

impl GitRepo {
    /// The repository a folder is in, if any.
    pub fn discover(dir: &Path) -> Option<GitRepo> {
        let r = run_git(dir, &["rev-parse", "--show-toplevel"]);
        if !r.ok {
            return None;
        }
        let top = PathBuf::from(r.out.trim());
        Some(GitRepo { top: top.canonicalize().unwrap_or(top) })
    }

    fn git(&self, args: &[&str]) -> Run {
        run_git(&self.top, args)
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

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::files::tests::fixture;

    pub fn git(dir: &Path, args: &[&str]) {
        let ok = Command::new("git")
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
        git(d.path(), &["add", "-A"]);
        git(d.path(), &["commit", "-qm", "init"]);
        d
    }

    #[test]
    fn snapshot_and_show() {
        let d = repo(&[("a.txt", "one\n")]);
        let r = GitRepo::discover(d.path()).unwrap();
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
