//! Lazily loaded file tree (copane's `files/TreeModel.ts`). Synchronous: folder listings are
//! fast, and the app calls this from its UI thread between frames.

use crate::files::{DirEntry, IgnoreMatcher, list_dir};
use crate::pfs::Fs;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct TreeRow {
    pub entry: DirEntry,
    pub depth: usize,
    pub expanded: bool,
}

pub struct TreeModel {
    root: PathBuf,
    pub matcher: IgnoreMatcher,
    show_ignored: bool,
    children: HashMap<PathBuf, Vec<DirEntry>>,
    expanded: HashSet<PathBuf>,
    rows_cache: Option<Vec<TreeRow>>,
    pub selected: Option<PathBuf>,
    /// Bumped on every change, for views that cache.
    pub version: u64,
}

impl TreeModel {
    pub fn new(fs: Fs, root: impl Into<PathBuf>, show_ignored: bool) -> Self {
        let root = root.into();
        let mut expanded = HashSet::new();
        expanded.insert(root.clone());
        let mut t = Self {
            matcher: IgnoreMatcher::new(fs, &root),
            root,
            show_ignored,
            children: HashMap::new(),
            expanded,
            rows_cache: None,
            selected: None,
            version: 0,
        };
        let root = t.root.clone();
        t.load(&root);
        t
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The filesystem the project's files are on.
    pub fn fs(&self) -> &Fs {
        self.matcher.fs()
    }

    fn changed(&mut self, structural: bool) {
        if structural {
            self.rows_cache = None;
        }
        self.version += 1;
    }

    pub fn load(&mut self, dir: &Path) {
        let entries = list_dir(dir, &mut self.matcher, self.show_ignored);
        if dir == self.root && self.selected.is_none() {
            self.selected = entries.first().map(|e| e.path.clone());
        }
        self.children.insert(dir.to_path_buf(), entries);
        self.changed(true);
    }

    pub fn is_expanded(&self, path: &Path) -> bool {
        self.expanded.contains(path)
    }

    /// Flattened visible rows; rebuilt only when listings or expansion change.
    pub fn rows(&mut self) -> &[TreeRow] {
        if self.rows_cache.is_none() {
            let mut out = Vec::new();
            self.visit(&self.root.clone(), 0, &mut out);
            self.rows_cache = Some(out);
        }
        self.rows_cache.as_deref().unwrap()
    }

    fn visit(&self, dir: &Path, depth: usize, out: &mut Vec<TreeRow>) {
        for entry in self.children.get(dir).map(Vec::as_slice).unwrap_or(&[]) {
            let expanded = entry.is_dir && self.expanded.contains(&entry.path);
            out.push(TreeRow { entry: entry.clone(), depth, expanded });
            if expanded {
                self.visit(&entry.path, depth + 1, out);
            }
        }
    }

    pub fn toggle(&mut self, path: &Path) {
        if self.expanded.remove(path) {
            self.changed(true);
            return;
        }
        self.expanded.insert(path.to_path_buf());
        // Ignored folders aren't watched: read them again on every expand.
        if !self.children.contains_key(path) || self.is_ignored_dir(path) {
            self.load(path);
        } else {
            self.changed(true);
        }
    }

    pub fn expand(&mut self, path: &Path) {
        if !self.expanded.contains(path) {
            self.toggle(path);
        }
    }

    pub fn collapse(&mut self, path: &Path) {
        if self.expanded.remove(path) {
            self.changed(true);
        }
    }

    fn is_ignored_dir(&self, path: &Path) -> bool {
        path.parent()
            .and_then(|p| self.children.get(p))
            .and_then(|es| es.iter().find(|e| e.path == path))
            .is_some_and(|e| e.ignored)
    }

    /// Close every folder; a hidden selection moves to its top-level folder.
    pub fn collapse_all(&mut self) {
        self.expanded.clear();
        self.expanded.insert(self.root.clone());
        if let Some(sel) = &self.selected
            && let Ok(rel) = sel.strip_prefix(&self.root)
            && let Some(top) = rel.components().next()
        {
            self.selected = Some(self.root.join(top));
        }
        self.changed(true);
    }

    /// Read the root and every open folder again.
    pub fn refresh_all(&mut self) {
        // Every open folder (loaded or not), and the root.
        let fs = self.fs().clone();
        let mut dirs: Vec<PathBuf> = self.expanded.iter().filter(|d| fs.is_dir(d)).cloned().collect();
        if !dirs.contains(&self.root) {
            dirs.push(self.root.clone());
        }
        self.children.retain(|k, _| dirs.contains(k));
        for d in dirs {
            let l = list_dir(&d, &mut self.matcher, self.show_ignored);
            self.children.insert(d, l);
        }
        self.changed(true);
    }

    /// A path was renamed or moved: expanded folders under it follow, then the tree re-reads.
    pub fn renamed(&mut self, from: &Path, to: &Path) {
        let moved: Vec<PathBuf> = self.expanded.iter().filter(|p| p.starts_with(from)).cloned().collect();
        for p in moved {
            self.expanded.remove(&p);
            if let Ok(rest) = p.strip_prefix(from) {
                self.expanded.insert(if rest.as_os_str().is_empty() { to.to_path_buf() } else { to.join(rest) });
            }
        }
        self.children.retain(|k, _| !k.starts_with(from));
        self.refresh_all();
    }

    pub fn select(&mut self, path: Option<PathBuf>) {
        if self.selected != path {
            self.selected = path;
            self.changed(false);
        }
    }

    /// Move the selection by `delta` rows; returns the newly selected row.
    pub fn move_selection(&mut self, delta: isize) -> Option<TreeRow> {
        let selected = self.selected.clone();
        let rows = self.rows();
        if rows.is_empty() {
            return None;
        }
        let i = rows.iter().position(|r| Some(&r.entry.path) == selected.as_ref()).map_or(-1, |i| i as isize);
        let next = (i + delta).clamp(0, rows.len() as isize - 1) as usize;
        let row = rows[next].clone();
        self.select(Some(row.entry.path.clone()));
        Some(row)
    }

    /// Expand a file's ancestors and select it.
    pub fn reveal(&mut self, path: &Path) {
        let mut chain = vec![];
        let mut d = path.parent();
        while let Some(dir) = d {
            if dir == self.root || !dir.starts_with(&self.root) {
                break;
            }
            chain.push(dir.to_path_buf());
            d = dir.parent();
        }
        for dir in chain.into_iter().rev() {
            self.expanded.insert(dir.clone());
            if !self.children.contains_key(&dir) {
                let l = list_dir(&dir, &mut self.matcher, self.show_ignored);
                self.children.insert(dir, l);
            }
        }
        self.selected = Some(path.to_path_buf());
        self.changed(true);
    }

    /// Paths changed on disk: re-read each affected loaded folder once. Returns whether the set of
    /// files may have changed (added / removed), so the picker list can be rebuilt.
    pub fn on_fs_changes(&mut self, paths: &[PathBuf]) -> bool {
        let fs = self.fs().clone();
        let mut dirs: HashSet<PathBuf> = HashSet::new();
        let mut files_changed = false;
        for p in paths {
            if let Some(parent) = p.parent() {
                dirs.insert(parent.to_path_buf());
            }
            dirs.insert(p.clone());
            if p.file_name().is_some_and(|n| n == ".gitignore") {
                self.matcher.invalidate(p.parent());
                files_changed = true;
            }
            let meta = fs.stat(p);
            if meta.is_err() {
                files_changed = true;
                self.children.retain(|k, _| !k.starts_with(p));
                self.expanded.retain(|k| !k.starts_with(p) || *k == self.root);
                self.matcher.forget(p);
                dirs.remove(p);
            } else if meta.is_ok_and(|m| m.is_file) {
                let known = p.parent().and_then(|d| self.children.get(d)).is_some_and(|es| es.iter().any(|e| &e.path == p));
                if !known {
                    files_changed = true;
                }
            }
        }
        let mut any = false;
        for d in dirs {
            if self.children.contains_key(&d) {
                let l = list_dir(&d, &mut self.matcher, self.show_ignored);
                self.children.insert(d, l);
                any = true;
            }
        }
        if any {
            self.changed(true);
        }
        files_changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::tests::fixture;

    #[test]
    fn expand_reveal_move() {
        let d = fixture(&[("a/b/c.txt", ""), ("a/z.txt", ""), ("top.txt", "")]);
        let root = d.path();
        let mut t = TreeModel::new(crate::pfs::local(), root, true);
        assert_eq!(t.rows().len(), 2);
        assert_eq!(t.selected.as_deref(), Some(root.join("a").as_path()));
        t.toggle(&root.join("a"));
        let names: Vec<_> = t.rows().iter().map(|r| (r.entry.name.clone(), r.depth)).collect();
        assert_eq!(names, vec![("a".into(), 0), ("b".into(), 1), ("z.txt".into(), 1), ("top.txt".into(), 0)]);
        t.collapse_all();
        t.reveal(&root.join("a/b/c.txt"));
        assert_eq!(t.rows().len(), 5);
        let row = t.move_selection(1).unwrap();
        assert_eq!(row.entry.name, "z.txt");

        std::fs::write(root.join("a/new.txt"), "").unwrap();
        assert!(t.on_fs_changes(&[root.join("a/new.txt")]));
        assert_eq!(t.rows().len(), 6);
        std::fs::remove_dir_all(root.join("a/b")).unwrap();
        t.on_fs_changes(&[root.join("a/b")]);
        assert_eq!(t.rows().len(), 4);
    }
}
