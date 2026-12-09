//! .gitignore matching, directory listing and the project file walk (copane's `files/ignore.ts`
//! and `files/walk.ts`).

use ignore::gitignore::{Gitignore, GitignoreBuilder};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Always hidden, regardless of .gitignore.
pub const HARD_EXCLUDES: &[&str] = &[".git", "node_modules", ".DS_Store"];

pub fn is_hard_excluded(name: &str) -> bool {
    HARD_EXCLUDES.contains(&name)
}

/// Answers "is this path ignored?" honouring every .gitignore from the root down. Each folder's
/// rules are read once and cached.
pub struct IgnoreMatcher {
    root: PathBuf,
    /// The project is the home folder: its hidden entries belong to tools (see `tool_path`).
    is_home: bool,
    rules: HashMap<PathBuf, Option<Gitignore>>,
    ignored_dirs: HashMap<PathBuf, bool>,
}

impl IgnoreMatcher {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        let is_home = dirs::home_dir().is_some_and(|h| h == root);
        Self { root, is_home, rules: HashMap::new(), ignored_dirs: HashMap::new() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// With the home folder as the project, its hidden entries (.claude, .cache, .nvm, ...) and
    /// everything inside count as ignored: tools write there all the time.
    pub fn tool_path(&self, abs: &Path) -> bool {
        if !self.is_home {
            return false;
        }
        abs.strip_prefix(&self.root)
            .ok()
            .and_then(|r| r.components().next())
            .is_some_and(|c| {
                let s = c.as_os_str().to_string_lossy();
                s.len() > 1 && s.starts_with('.')
            })
    }

    fn rules_for(&mut self, dir: &Path) -> Option<&Gitignore> {
        if !self.rules.contains_key(dir) {
            let file = dir.join(".gitignore");
            let gi = if file.is_file() {
                let mut b = GitignoreBuilder::new(dir);
                b.add(&file);
                b.build().ok()
            } else {
                None
            };
            self.rules.insert(dir.to_path_buf(), gi);
        }
        self.rules.get(dir).and_then(|o| o.as_ref())
    }

    /// A folder was just listed: when it has no .gitignore there is nothing to read.
    pub fn note_listing(&mut self, dir: &Path, has_gitignore: bool) {
        if !has_gitignore {
            self.rules.entry(dir.to_path_buf()).or_insert(None);
        }
    }

    /// A .gitignore changed: forget its rules (or every folder's).
    pub fn invalidate(&mut self, dir: Option<&Path>) {
        match dir {
            Some(d) => {
                self.rules.remove(d);
            }
            None => self.rules.clear(),
        }
        self.ignored_dirs.clear();
    }

    /// A folder was deleted: drop what's cached for it and everything inside.
    pub fn forget(&mut self, dir: &Path) {
        self.rules.retain(|k, _| !k.starts_with(dir));
        self.ignored_dirs.retain(|k, _| !k.starts_with(dir));
    }

    /// `abs` must be inside the root.
    pub fn is_ignored(&mut self, abs: &Path, is_dir: bool) -> bool {
        let Ok(rel) = abs.strip_prefix(&self.root) else { return false };
        let parts: Vec<_> = rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
        if parts.is_empty() {
            return false;
        }
        if parts.iter().any(|p| is_hard_excluded(p)) || self.tool_path(abs) {
            return true;
        }
        if parts.len() > 1
            && let Some(parent) = abs.parent()
        {
            let hidden = match self.ignored_dirs.get(parent) {
                Some(&h) => h,
                None => {
                    let h = self.is_ignored(parent, true);
                    self.ignored_dirs.insert(parent.to_path_buf(), h);
                    h
                }
            };
            if hidden {
                return true;
            }
        }
        // The path against each ancestor's rules, relative to that folder.
        let mut dir = self.root.clone();
        for (i, part) in parts.iter().enumerate() {
            if let Some(gi) = self.rules_for(&dir) {
                let rel: PathBuf = parts[i..].iter().collect();
                if gi.matched(&rel, is_dir).is_ignore() {
                    return true;
                }
            }
            dir.push(part);
        }
        false
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    /// Matched by .gitignore: listed only when asked for (shown faded).
    pub ignored: bool,
}

/// Sorted, ignore-filtered entries of one folder: folders first, then files.
pub fn list_dir(dir: &Path, matcher: &mut IgnoreMatcher, with_ignored: bool) -> Vec<DirEntry> {
    let Ok(rd) = std::fs::read_dir(dir) else { return vec![] };
    let raw: Vec<_> = rd.filter_map(Result::ok).collect();
    matcher.note_listing(dir, raw.iter().any(|d| d.file_name() == ".gitignore"));
    let mut out = Vec::with_capacity(raw.len());
    for d in raw {
        let name = d.file_name().to_string_lossy().into_owned();
        if is_hard_excluded(&name) {
            continue;
        }
        let Ok(ft) = d.file_type() else { continue };
        // Symlinks: a folder when they point at one.
        let is_dir = ft.is_dir() || (ft.is_symlink() && d.path().is_dir());
        if !is_dir && !ft.is_file() && !ft.is_symlink() {
            continue;
        }
        let path = d.path();
        let ignored = matcher.is_ignored(&path, is_dir);
        if ignored && !with_ignored {
            continue;
        }
        out.push(DirEntry { name, path, is_dir, ignored });
    }
    out.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| natural_lower(&a.name).cmp(&natural_lower(&b.name))));
    out
}

fn natural_lower(s: &str) -> String {
    s.to_lowercase()
}

#[derive(Debug, Clone, Default)]
pub struct WalkResult {
    /// Root-relative file paths with forward slashes.
    pub files: Vec<String>,
    pub truncated: bool,
}

/// Every non-ignored file under root (ripgrep's walker: .gitignore aware, parallel), capped.
pub fn walk_files(root: &Path, limit: usize) -> WalkResult {
    use std::sync::{Arc, Mutex};
    let files = Arc::new(Mutex::new(Vec::<String>::new()));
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
            if is_hard_excluded(&name) {
                return false;
            }
            // Home as the project: skip its hidden tool folders.
            !(is_home && e.depth() == 1 && name.starts_with('.'))
        })
        .build_parallel();
    let root_buf = root.to_path_buf();
    walker.run(|| {
        let files = Arc::clone(&files);
        let root = root_buf.clone();
        Box::new(move |res| {
            let Ok(entry) = res else { return ignore::WalkState::Continue };
            if entry.file_type().is_some_and(|t| t.is_file() || t.is_symlink())
                && let Ok(rel) = entry.path().strip_prefix(&root)
            {
                let mut f = files.lock().unwrap();
                if f.len() >= limit {
                    return ignore::WalkState::Quit;
                }
                f.push(rel.to_string_lossy().replace('\\', "/"));
            }
            ignore::WalkState::Continue
        })
    });
    let mut files = Arc::try_unwrap(files).map(|m| m.into_inner().unwrap()).unwrap_or_default();
    // A stable order: shallow paths first, then alphabetical (as copane's breadth-first walk).
    files.sort_by(|a, b| a.matches('/').count().cmp(&b.matches('/').count()).then_with(|| a.cmp(b)));
    let truncated = files.len() >= limit;
    WalkResult { files, truncated }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::fs;

    pub fn fixture(files: &[(&str, &str)]) -> tempdir::Dir {
        let d = tempdir::Dir::new();
        for (p, text) in files {
            let path = d.path().join(p);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        d
    }

    /// A tiny temp-dir helper (no extra dependency).
    pub mod tempdir {
        use std::path::{Path, PathBuf};
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        pub struct Dir(PathBuf);
        impl Dir {
            pub fn new() -> Self {
                let p = std::env::temp_dir().join(format!(
                    "copane-test-{}-{}",
                    std::process::id(),
                    N.fetch_add(1, Ordering::Relaxed)
                ));
                std::fs::create_dir_all(&p).unwrap();
                Dir(p.canonicalize().unwrap())
            }
            pub fn path(&self) -> &Path {
                &self.0
            }
        }
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    #[test]
    fn gitignore_nested_and_hard_excludes() {
        let d = fixture(&[
            (".gitignore", "dist/\n*.log\n"),
            ("src/a.ts", ""),
            ("src/.gitignore", "gen.ts\n"),
            ("src/gen.ts", ""),
            ("dist/out.js", ""),
            ("x.log", ""),
            ("node_modules/p/index.js", ""),
        ]);
        let root = d.path();
        let mut m = IgnoreMatcher::new(root);
        assert!(m.is_ignored(&root.join("dist"), true));
        assert!(m.is_ignored(&root.join("dist/out.js"), false));
        assert!(m.is_ignored(&root.join("x.log"), false));
        assert!(m.is_ignored(&root.join("src/gen.ts"), false));
        assert!(!m.is_ignored(&root.join("src/a.ts"), false));
        assert!(m.is_ignored(&root.join("node_modules/p/index.js"), false));

        let top = list_dir(root, &mut m, true);
        let names: Vec<_> = top.iter().map(|e| (e.name.as_str(), e.ignored)).collect();
        assert_eq!(names, vec![("dist", true), ("src", false), (".gitignore", false), ("x.log", true)]);
        assert_eq!(list_dir(root, &mut m, false).len(), 2);

        let w = walk_files(root, 1000);
        assert_eq!(w.files, vec![".gitignore", "src/.gitignore", "src/a.ts"]);
    }
}
