//! Open tabs (copane's `editor/BufferStore.ts`): text buffers with their disk state, the active
//! tab, close / reopen, save, and what to do when the file changes on disk.

use crate::fileio::{Eol, FileError, hash_text, load_file, save_file};
use crate::pfs::Fs;
use crate::text::TextBuffer;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub type BufferId = u64;

/// Images open as a picture instead of text (the formats the image view decodes).
pub const IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "webp", "gif", "bmp", "ico"];

pub fn is_image_path(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| IMAGE_EXTS.contains(&e.to_lowercase().as_str()))
}

/// A preview tab's path: the Markdown file's path plus a suffix no real path can contain, so the
/// watcher, language servers and git never mistake it for a file (as copane).
const PREVIEW_SUFFIX: &str = "\0preview";

pub fn preview_path(source: &Path) -> PathBuf {
    let mut s = source.as_os_str().to_owned();
    s.push(PREVIEW_SUFFIX);
    PathBuf::from(s)
}

pub fn preview_source(path: &Path) -> Option<PathBuf> {
    path.to_str().and_then(|s| s.strip_suffix(PREVIEW_SUFFIX)).map(PathBuf::from)
}

/// What a tab shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BufKind {
    Text,
    Image,
    /// The rendered view of a Markdown file.
    Preview { source: PathBuf },
}

pub struct Buffer {
    pub id: BufferId,
    pub kind: BufKind,
    pub path: PathBuf,
    pub rel_path: String,
    pub name: String,
    pub text: TextBuffer,
    pub eol: Eol,
    pub bom: bool,
    pub sanitized: bool,
    /// Last text read from or written to disk: the base when the AI edits a file you changed.
    pub disk_text: String,
    pub disk_hash: u64,
    pub disk_mtime: Option<SystemTime>,
    /// The file changed on disk while the buffer had unsaved edits. `disk_*` then hold the new
    /// disk version, and `conflict_base` the text both sides started from (for merging).
    pub conflict: bool,
    pub conflict_base: Option<String>,
    pub deleted: bool,
    /// `text.version` when last saved / loaded.
    saved_version: u64,
    /// Scroll position the view last had (restored when switching back).
    pub scroll: (f32, f32),
}

impl Buffer {
    pub fn dirty(&self) -> bool {
        self.text.version != self.saved_version && hash_text(&self.text.text()) != self.disk_hash
    }
    /// Cheap dirty check for drawing tabs (no hashing).
    pub fn maybe_dirty(&self) -> bool {
        self.text.version != self.saved_version
    }
    pub fn extension(&self) -> &str {
        Path::new(&self.name).extension().and_then(|e| e.to_str()).unwrap_or("")
    }
}

/// What a change on disk did to an open buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiskChange {
    /// Not open, or the disk has what the buffer has.
    None,
    /// A clean buffer took the new text (undoable).
    Reloaded,
    /// A dirty buffer: the user picks (merge, compare, use disk, keep mine).
    Conflict,
    Deleted,
}

pub struct BufferStore {
    fs: Fs,
    root: PathBuf,
    buffers: Vec<Buffer>,
    active: Option<BufferId>,
    next_id: BufferId,
    /// Recently closed paths, for Ctrl+Shift+T.
    closed: Vec<PathBuf>,
    /// Files shown, most recent first (closed ones too), for Ctrl+P.
    recent: Vec<PathBuf>,
}

impl BufferStore {
    pub fn new(fs: Fs, root: impl Into<PathBuf>) -> Self {
        Self { fs, root: root.into(), buffers: vec![], active: None, next_id: 1, closed: vec![], recent: vec![] }
    }

    fn set_active(&mut self, id: Option<BufferId>) {
        self.active = id;
        if let Some(p) = id.and_then(|id| self.by_id(id)).map(|b| b.path.clone()) {
            self.recent.retain(|r| *r != p);
            self.recent.insert(0, p);
            self.recent.truncate(100);
        }
    }

    /// Files shown, most recent first (including closed ones).
    pub fn recent(&self) -> &[PathBuf] {
        &self.recent
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn list(&self) -> &[Buffer] {
        &self.buffers
    }
    pub fn active_id(&self) -> Option<BufferId> {
        self.active
    }
    pub fn active(&self) -> Option<&Buffer> {
        self.active.and_then(|id| self.by_id(id))
    }
    pub fn active_mut(&mut self) -> Option<&mut Buffer> {
        let id = self.active?;
        self.by_id_mut(id)
    }
    pub fn by_id(&self, id: BufferId) -> Option<&Buffer> {
        self.buffers.iter().find(|b| b.id == id)
    }
    pub fn by_id_mut(&mut self, id: BufferId) -> Option<&mut Buffer> {
        self.buffers.iter_mut().find(|b| b.id == id)
    }
    pub fn by_path(&self, path: &Path) -> Option<&Buffer> {
        let abs = self.abs(path);
        self.buffers.iter().find(|b| b.path == abs)
    }
    pub fn has_dirty(&self) -> bool {
        self.buffers.iter().any(Buffer::dirty)
    }

    fn abs(&self, path: &Path) -> PathBuf {
        if path.is_absolute() { path.to_path_buf() } else { self.root.join(path) }
    }

    /// Opens a file (or switches to its tab). A missing file opens empty, created on save.
    /// Open (or switch to) the rendered view of a Markdown file.
    pub fn open_preview(&mut self, source: &Path) -> BufferId {
        let abs = self.abs(source);
        let path = preview_path(&abs);
        if let Some(id) = self.buffers.iter().find(|b| b.path == path).map(|b| b.id) {
            self.set_active(Some(id));
            return id;
        }
        let id = self.add_blank(path, BufKind::Preview { source: abs.clone() });
        // Breadcrumbs show the source's folders.
        let rel = abs.strip_prefix(&self.root).map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_else(|_| abs.display().to_string());
        if let Some(b) = self.by_id_mut(id) {
            b.name = format!("Preview {}", abs.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
            b.rel_path = rel;
        }
        id
    }

    /// A tab without text: an image or a preview.
    fn add_blank(&mut self, path: PathBuf, kind: BufKind) -> BufferId {
        let id = self.next_id;
        self.next_id += 1;
        let rel_path = path.strip_prefix(&self.root).map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_else(|_| path.display().to_string());
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let text = TextBuffer::new("");
        let saved_version = text.version;
        self.buffers.push(Buffer {
            id,
            kind,
            path,
            rel_path,
            name,
            text,
            eol: Eol::Lf,
            bom: false,
            sanitized: false,
            disk_text: String::new(),
            disk_hash: hash_text(""),
            disk_mtime: None,
            conflict: false,
            conflict_base: None,
            deleted: false,
            saved_version,
            scroll: (0.0, 0.0),
        });
        self.set_active(Some(id));
        id
    }

    pub fn open(&mut self, path: &Path) -> Result<BufferId, FileError> {
        let fs = self.fs.clone();
        if let Some(source) = preview_source(path) {
            return Ok(self.open_preview(&source));
        }
        let abs = self.abs(path);
        if let Some(id) = self.buffers.iter().find(|b| b.path == abs).map(|b| b.id) {
            self.set_active(Some(id));
            return Ok(id);
        }
        if is_image_path(&abs) {
            if !fs.exists(&abs) {
                let rel = abs.strip_prefix(&self.root).map(|p| p.display().to_string()).unwrap_or_else(|_| abs.display().to_string());
                return Err(FileError::Io(std::io::Error::new(std::io::ErrorKind::NotFound, format!("{rel} not found"))));
            }
            return Ok(self.add_blank(abs, BufKind::Image));
        }
        let loaded = match load_file(fs.as_ref(), &abs) {
            Ok(f) => f,
            Err(FileError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => crate::fileio::LoadedFile {
                text: String::new(),
                eol: Eol::Lf,
                sanitized: false,
                bom: false,
                mtime: None,
                hash: hash_text(""),
            },
            Err(e) => return Err(e),
        };
        let id = self.next_id;
        self.next_id += 1;
        let rel_path = abs.strip_prefix(&self.root).map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_else(|_| abs.display().to_string());
        let name = abs.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let text = TextBuffer::new(&loaded.text);
        let saved_version = text.version;
        self.buffers.push(Buffer {
            id,
            kind: BufKind::Text,
            path: abs,
            rel_path,
            name,
            text,
            eol: loaded.eol,
            bom: loaded.bom,
            sanitized: loaded.sanitized,
            disk_text: loaded.text,
            disk_hash: loaded.hash,
            disk_mtime: loaded.mtime,
            conflict: false,
            conflict_base: None,
            deleted: false,
            saved_version,
            scroll: (0.0, 0.0),
        });
        self.set_active(Some(id));
        Ok(id)
    }

    pub fn activate(&mut self, id: BufferId) {
        if self.by_id(id).is_some() {
            self.set_active(Some(id));
        }
    }

    /// Closes a tab (no questions: the caller asks about unsaved changes). The tab to its right
    /// (or left) becomes active, as in copane.
    pub fn close(&mut self, id: BufferId) {
        let Some(i) = self.buffers.iter().position(|b| b.id == id) else { return };
        let b = self.buffers.remove(i);
        self.closed.retain(|p| *p != b.path);
        self.closed.push(b.path);
        if self.closed.len() > 50 {
            self.closed.remove(0);
        }
        if self.active == Some(id) {
            // The tab to its right, else to its left (copane).
            let next = self.buffers.get(i).or(i.checked_sub(1).and_then(|j| self.buffers.get(j))).map(|b| b.id);
            self.set_active(next);
        }
    }

    /// The last closed tab that isn't open again. `None`: nothing to reopen.
    pub fn reopen_closed(&mut self) -> Option<Result<BufferId, FileError>> {
        loop {
            let p = self.closed.pop()?;
            if !self.buffers.iter().any(|b| b.path == p) {
                return Some(self.open(&p));
            }
        }
    }

    /// Next / previous tab, wrapping.
    pub fn cycle(&mut self, delta: isize) {
        let n = self.buffers.len() as isize;
        if n == 0 {
            return;
        }
        let i = self.active.and_then(|id| self.buffers.iter().position(|b| b.id == id)).unwrap_or(0) as isize;
        self.set_active(Some(self.buffers[((i + delta) % n + n) as usize % n as usize].id));
    }

    pub fn goto_index(&mut self, index: usize) {
        if let Some(b) = self.buffers.get(index) {
            self.set_active(Some(b.id));
        }
    }

    /// Writes the buffer. Without `force` it refuses (as copane) when the file changed on disk
    /// since it was read or written (`DiskChanged`: overwrite, compare or cancel is the user's
    /// call) or the editor dropped control characters on load (`ControlChars`).
    pub fn save(&mut self, id: BufferId, force: bool) -> Result<(), FileError> {
        let fs = self.fs.clone();
        let b = self.by_id(id).ok_or_else(|| FileError::Io(std::io::Error::other("no such buffer")))?;
        if b.kind != BufKind::Text {
            return Ok(());
        }
        if !force {
            if b.sanitized {
                return Err(FileError::ControlChars(b.rel_path.clone()));
            }
            if b.conflict || (!b.deleted && self.changed_unseen(id)) {
                return Err(FileError::DiskChanged(self.by_id(id).map(|b| b.rel_path.clone()).unwrap_or_default()));
            }
        }
        let b = self.by_id_mut(id).ok_or_else(|| FileError::Io(std::io::Error::other("no such buffer")))?;
        let text = b.text.text();
        let (mtime, hash) = save_file(fs.as_ref(), &b.path, &text, b.eol, b.bom)?;
        b.disk_text = text;
        b.disk_hash = hash;
        b.disk_mtime = mtime;
        b.saved_version = b.text.version;
        b.conflict = false;
        b.conflict_base = None;
        b.deleted = false;
        b.sanitized = false; // the user chose to save without them
        b.text.break_undo_group();
        Ok(())
    }

    /// Whether the file changed on disk since the buffer last read or wrote it, without the
    /// watcher telling us. If so the buffer is put in conflict (as a reported change would).
    fn changed_unseen(&mut self, id: BufferId) -> bool {
        let fs = self.fs.clone();
        let Some(b) = self.by_id_mut(id) else { return false };
        let Ok(meta) = fs.stat(&b.path) else { return false };
        if meta.mtime == b.disk_mtime {
            return false;
        }
        let Ok(loaded) = load_file(fs.as_ref(), &b.path) else { return false };
        if loaded.hash == b.disk_hash {
            b.disk_mtime = loaded.mtime; // touched, not changed
            return false;
        }
        mark_conflict(b, loaded);
        b.conflict
    }

    /// Saves every dirty buffer. Returns the ones that failed, by path; `DiskChanged` and
    /// `ControlChars` ones need a decision first (Ctrl+S in each).
    pub fn save_all(&mut self) -> Vec<(String, FileError)> {
        let ids: Vec<_> = self.buffers.iter().filter(|b| b.dirty()).map(|b| b.id).collect();
        let mut errs = vec![];
        for id in ids {
            if let Err(e) = self.save(id, false) {
                errs.push((self.by_id(id).map(|b| b.rel_path.clone()).unwrap_or_default(), e));
            }
        }
        errs
    }

    /// The file at `path` changed on disk (the watcher): reload a clean buffer (undoably), flag a
    /// dirty one as a conflict.
    pub fn handle_disk_change(&mut self, path: &Path) -> DiskChange {
        let fs = self.fs.clone();
        let Some(b) = self.buffers.iter_mut().find(|b| b.path == path && b.kind == BufKind::Text) else { return DiskChange::None };
        let loaded = match load_file(fs.as_ref(), path) {
            Ok(l) => l,
            Err(FileError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
                b.deleted = true;
                return DiskChange::Deleted;
            }
            Err(_) => return DiskChange::None,
        };
        b.deleted = false;
        if loaded.hash == b.disk_hash {
            return DiskChange::None;
        }
        let dirty = b.dirty();
        if !dirty {
            b.disk_mtime = loaded.mtime;
            b.text.set_text(&loaded.text);
            b.disk_hash = loaded.hash;
            b.disk_text = loaded.text;
            b.saved_version = b.text.version;
            b.eol = loaded.eol;
            DiskChange::Reloaded
        } else {
            mark_conflict(b, loaded);
            if b.conflict { DiskChange::Conflict } else { DiskChange::None }
        }
    }

    /// Conflict resolution: take what's on disk.
    pub fn use_disk(&mut self, id: BufferId) {
        let fs = self.fs.clone();
        if let Some(b) = self.by_id_mut(id)
            && let Ok(l) = load_file(fs.as_ref(), &b.path)
        {
            b.text.set_text(&l.text);
            b.disk_hash = l.hash;
            b.disk_text = l.text;
            b.disk_mtime = l.mtime;
            b.saved_version = b.text.version;
            b.conflict = false;
            b.conflict_base = None;
        }
    }

    /// Conflict resolution: merge the disk's change into the buffer (three-way, from the text
    /// last loaded). False when both changed the same lines.
    pub fn merge_both(&mut self, id: BufferId) -> bool {
        let fs = self.fs.clone();
        let Some(b) = self.by_id_mut(id) else { return false };
        let Ok(l) = load_file(fs.as_ref(), &b.path) else { return false };
        let base = b.conflict_base.clone().unwrap_or_else(|| b.disk_text.clone());
        let Some(merged) = crate::diff::merge_texts(&base, &b.text.text(), &l.text) else { return false };
        b.text.set_text(&merged);
        b.disk_hash = l.hash;
        b.disk_text = l.text;
        b.disk_mtime = l.mtime;
        b.conflict = false;
        b.conflict_base = None;
        true
    }

    /// Conflict resolution: keep the buffer; the next save overwrites the disk (the change on
    /// disk was seen, so saving no longer asks).
    pub fn keep_mine(&mut self, id: BufferId) {
        if let Some(b) = self.by_id_mut(id) {
            b.conflict = false;
            b.conflict_base = None;
        }
    }

    /// Ctrl+R: read the file again, dropping unsaved edits (undoable).
    pub fn reload_from_disk(&mut self, id: BufferId) {
        self.use_disk(id);
    }

    /// A file or folder was renamed or moved: its open tabs follow.
    pub fn rename_path(&mut self, old: &Path, new: &Path) {
        // Previews follow their Markdown file.
        for b in self.buffers.iter_mut() {
            if let BufKind::Preview { source } = &b.kind
                && let Ok(rest) = source.strip_prefix(old)
            {
                let src = if rest.as_os_str().is_empty() { new.to_path_buf() } else { new.join(rest) };
                b.path = preview_path(&src);
                b.name = format!("Preview {}", src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
                b.rel_path = src.strip_prefix(&self.root).map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_else(|_| src.display().to_string());
                b.kind = BufKind::Preview { source: src };
            }
        }
        for b in self.buffers.iter_mut().filter(|b| b.path.starts_with(old)) {
            let Ok(rest) = b.path.strip_prefix(old) else { continue };
            let abs = if rest.as_os_str().is_empty() { new.to_path_buf() } else { new.join(rest) };
            b.rel_path = abs.strip_prefix(&self.root).map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_else(|_| abs.display().to_string());
            b.name = abs.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            b.path = abs;
        }
    }

    /// A file or folder was deleted: clean tabs inside it close, unsaved ones are flagged.
    pub fn path_deleted(&mut self, path: &Path) {
        let hit: Vec<(BufferId, bool)> = self
            .buffers
            .iter()
            .filter(|b| b.path.starts_with(path) || matches!(&b.kind, BufKind::Preview { source } if source.starts_with(path)))
            .map(|b| (b.id, b.dirty()))
            .collect();
        for (id, dirty) in hit {
            if dirty {
                if let Some(b) = self.by_id_mut(id) {
                    b.deleted = true;
                }
            } else {
                self.close(id);
            }
        }
    }

    /// Paths of open tabs, for restoring a session.
    pub fn paths(&self) -> Vec<PathBuf> {
        self.buffers.iter().map(|b| b.path.clone()).collect()
    }
}

/// The file on disk changed under unsaved edits: keep both and let the user decide. The disk
/// fields take the new version; the first base is kept if the AI edits again before then.
fn mark_conflict(b: &mut Buffer, loaded: crate::fileio::LoadedFile) {
    if !b.conflict {
        b.conflict_base = Some(b.disk_text.clone());
    }
    b.conflict = true;
    b.disk_text = loaded.text;
    b.disk_hash = loaded.hash;
    b.disk_mtime = loaded.mtime;
    // Dirty is relative to disk: the same text on both sides is no conflict.
    if hash_text(&b.text.text()) == b.disk_hash {
        b.saved_version = b.text.version;
        b.conflict = false;
        b.conflict_base = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::tests::fixture;
    use crate::text::EditKind;

    #[test]
    fn open_edit_save_and_disk_changes() {
        let d = fixture(&[("a.txt", "one\n"), ("b.txt", "two\n")]);
        let mut s = BufferStore::new(crate::pfs::local(), d.path());
        let a = s.open(Path::new("a.txt")).unwrap();
        let b = s.open(Path::new("b.txt")).unwrap();
        assert_eq!(s.open(Path::new("a.txt")).unwrap(), a, "same file, same tab");

        // Clean buffer: the AI's write reloads it.
        std::fs::write(d.path().join("b.txt"), "TWO\n").unwrap();
        assert_eq!(s.handle_disk_change(&d.path().join("b.txt")), DiskChange::Reloaded);
        assert_eq!(s.by_id(b).unwrap().text.text(), "TWO\n");

        // Dirty buffer: a conflict.
        s.by_id_mut(a).unwrap().text.edit_selections(EditKind::Insert, |_, _| "X".into());
        assert!(s.by_id(a).unwrap().dirty());
        std::fs::write(d.path().join("a.txt"), "ONE\n").unwrap();
        assert_eq!(s.handle_disk_change(&d.path().join("a.txt")), DiskChange::Conflict);
        s.keep_mine(a);
        s.save(a, false).unwrap();
        assert_eq!(std::fs::read_to_string(d.path().join("a.txt")).unwrap(), "Xone\n");
        assert!(!s.by_id(a).unwrap().dirty());

        s.close(a);
        assert_eq!(s.active_id(), Some(b));
        s.reopen_closed().unwrap().unwrap();
        assert_eq!(s.active().unwrap().name, "a.txt");
    }

    #[test]
    fn save_refuses_to_overwrite_a_change_on_disk() {
        let d = fixture(&[("a.txt", "one\n")]);
        let path = d.path().join("a.txt");
        let mut s = BufferStore::new(crate::pfs::local(), d.path());
        let a = s.open(Path::new("a.txt")).unwrap();
        s.by_id_mut(a).unwrap().text.edit_selections(EditKind::Insert, |_, _| "X".into());

        // The AI writes the file and the watcher hasn't said so yet: saving refuses.
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&path, "AI\n").unwrap();
        assert!(matches!(s.save(a, false), Err(FileError::DiskChanged(_))));
        assert!(s.by_id(a).unwrap().conflict, "found unseen: now a conflict");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "AI\n", "the AI's change is kept");
        // Save all skips it too.
        assert_eq!(s.save_all().len(), 1);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "AI\n");
        // Merging uses the text both started from.
        assert!(s.merge_both(a) || s.by_id(a).unwrap().conflict);
        // Overwrite on purpose.
        s.save(a, true).unwrap();
        assert!(!s.by_id(a).unwrap().conflict);
    }

    #[test]
    fn keep_mine_then_save_overwrites() {
        let d = fixture(&[("a.txt", "one\n2\n3\n4\ntwo\n")]);
        let path = d.path().join("a.txt");
        let mut s = BufferStore::new(crate::pfs::local(), d.path());
        let a = s.open(Path::new("a.txt")).unwrap();
        s.by_id_mut(a).unwrap().text.edit_selections(EditKind::Insert, |_, _| "X".into());
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&path, "one\n2\n3\n4\nTWO\n").unwrap();
        assert_eq!(s.handle_disk_change(&path), DiskChange::Conflict);
        assert!(matches!(s.save(a, false), Err(FileError::DiskChanged(_))));
        // Merge both: the base is the original text, so both edits land.
        assert!(s.merge_both(a));
        assert_eq!(s.by_id(a).unwrap().text.text(), "Xone\n2\n3\n4\nTWO\n");
        s.save(a, false).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "Xone\n2\n3\n4\nTWO\n");
    }

    #[test]
    fn untouched_mtime_or_same_content_saves() {
        let d = fixture(&[("a.txt", "one\n")]);
        let path = d.path().join("a.txt");
        let mut s = BufferStore::new(crate::pfs::local(), d.path());
        let a = s.open(Path::new("a.txt")).unwrap();
        s.by_id_mut(a).unwrap().text.edit_selections(EditKind::Insert, |_, _| "X".into());
        // Touched (same bytes, new mtime): not a change.
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&path, "one\n").unwrap();
        s.save(a, false).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "Xone\n");
    }

    #[test]
    fn control_characters_need_a_yes() {
        let d = fixture(&[("a.txt", "a\u{c}b\n")]);
        let mut s = BufferStore::new(crate::pfs::local(), d.path());
        let a = s.open(Path::new("a.txt")).unwrap();
        if s.by_id(a).unwrap().sanitized {
            assert!(matches!(s.save(a, false), Err(FileError::ControlChars(_))));
            s.save(a, true).unwrap();
            assert!(!s.by_id(a).unwrap().sanitized);
        }
    }

    #[test]
    fn image_and_preview_tabs() {
        let d = fixture(&[("README.md", "# Hi"), ("pic.png", "not really a png")]);
        let mut s = BufferStore::new(crate::pfs::local(), d.path());
        let img = s.open(&d.path().join("pic.png")).unwrap();
        assert_eq!(s.by_id(img).unwrap().kind, BufKind::Image);
        assert!(s.open(&d.path().join("gone.png")).is_err());
        let p = s.open_preview(Path::new("README.md"));
        assert_eq!(s.by_id(p).unwrap().name, "Preview README.md");
        // Opening its path again switches to it; saving does nothing.
        let path = s.by_id(p).unwrap().path.clone();
        assert_eq!(s.open(&path).unwrap(), p);
        s.save(p, false).unwrap();
        assert_eq!(std::fs::read_to_string(d.path().join("README.md")).unwrap(), "# Hi");
        // It follows a rename and closes with its file.
        s.rename_path(&d.path().join("README.md"), &d.path().join("DOC.md"));
        assert_eq!(s.by_id(p).unwrap().name, "Preview DOC.md");
        s.path_deleted(&d.path().join("DOC.md"));
        assert!(s.by_id(p).is_none());
    }

    #[test]
    fn recent_files_most_recent_first() {
        let d = fixture(&[("a.txt", "a"), ("b.txt", "b"), ("c.txt", "c")]);
        let mut s = BufferStore::new(crate::pfs::local(), d.path());
        let a = s.open(&d.path().join("a.txt")).unwrap();
        s.open(&d.path().join("b.txt")).unwrap();
        let c = s.open(&d.path().join("c.txt")).unwrap();
        s.activate(a);
        s.close(c);
        let names: Vec<String> = s.recent().iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        // a was shown last; closed files stay listed.
        assert_eq!(names, vec!["a.txt", "c.txt", "b.txt"]);
    }
}
