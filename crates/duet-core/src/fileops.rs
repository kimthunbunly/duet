//! File-tree operations (port of copane's `files/fileOps.ts`). Each returns the affected path or
//! an error message for the user.

use crate::pfs::ProjectFs;
use std::path::{Path, PathBuf};

/// Problems with a typed name, or None. Names may contain "/" to create nested paths.
pub fn validate_name(name: &str) -> Option<&'static str> {
    let n = name.trim();
    if n.is_empty() {
        return Some("Name is empty");
    }
    if n.contains('\0') {
        return Some("Name contains a NUL character");
    }
    if Path::new(n).is_absolute() || n.starts_with('/') || n.starts_with('\\') {
        return Some("Use a name relative to the folder");
    }
    let parts: Vec<&str> = n.split(['/', '\\']).collect();
    if parts.contains(&"..") {
        return Some("Name cannot contain ..");
    }
    if parts.iter().all(|p| p.is_empty() || *p == ".") {
        return Some("Name is empty");
    }
    None
}

fn target(dir: &Path, name: &str) -> Result<PathBuf, String> {
    if let Some(e) = validate_name(name) {
        return Err(e.into());
    }
    Ok(dir.join(name.trim()))
}


fn io(e: std::io::Error) -> String {
    e.to_string()
}

/// A new empty file (missing parent folders are created).
pub fn create_file(fs: &dyn ProjectFs, dir: &Path, name: &str) -> Result<PathBuf, String> {
    let path = target(dir, name)?;
    if fs.lexists(&path) {
        return Err(format!("{} already exists", name.trim()));
    }
    if let Some(parent) = path.parent() {
        fs.create_dir_all(parent).map_err(io)?;
    }
    fs.create_new(&path).map_err(io)?;
    Ok(path)
}

pub fn create_folder(fs: &dyn ProjectFs, dir: &Path, name: &str) -> Result<PathBuf, String> {
    let path = target(dir, name)?;
    if fs.lexists(&path) {
        return Err(format!("{} already exists", name.trim()));
    }
    fs.create_dir_all(&path).map_err(io)?;
    Ok(path)
}

/// Where a rename would put `from` (same parent folder; a "/" in the name moves it deeper).
pub fn rename_target(from: &Path, to_name: &str) -> Result<PathBuf, String> {
    target(from.parent().unwrap_or(Path::new("/")), to_name)
}

/// Rename within the same parent folder (a "/" in the name moves it into a subfolder).
pub fn rename_path(fs: &dyn ProjectFs, from: &Path, to_name: &str) -> Result<PathBuf, String> {
    let to = rename_target(from, to_name)?;
    if to == from {
        return Ok(to);
    }
    // A case-only rename on a case-insensitive disk finds "itself": let it through.
    let same_file = to.to_string_lossy().to_lowercase() == from.to_string_lossy().to_lowercase();
    if fs.lexists(&to) && !same_file {
        return Err(format!("{} already exists", to_name.trim()));
    }
    if let Some(parent) = to.parent() {
        fs.create_dir_all(parent).map_err(io)?;
    }
    fs.rename(from, &to).map_err(io)?;
    Ok(to)
}

/// Move a file or folder into another folder, keeping its name (drag and drop in the tree).
pub fn move_path(fs: &dyn ProjectFs, from: &Path, to_dir: &Path) -> Result<PathBuf, String> {
    let name = from.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if to_dir == from || to_dir.starts_with(from) {
        return Err(format!("Cannot move {name} into itself"));
    }
    let to = to_dir.join(&name);
    if to == from {
        return Ok(to);
    }
    if fs.lexists(&to) {
        return Err(format!("{name} already exists there"));
    }
    fs.rename(from, &to).map_err(io)?;
    Ok(to)
}

/// Permanently delete a file or a folder with everything in it.
pub fn delete_path(fs: &dyn ProjectFs, path: &Path) -> Result<(), String> {
    let meta = fs.lstat(path).map_err(io)?;
    if meta.is_dir { fs.remove_dir_all(path) } else { fs.remove_file(path) }.map_err(io)
}

/// Number of files and folders inside a folder (for the delete question), capped.
pub fn count_entries(fs: &dyn ProjectFs, dir: &Path, cap: usize) -> usize {
    let mut n = 0;
    let mut queue = vec![dir.to_path_buf()];
    while let Some(d) = queue.pop() {
        if n >= cap {
            break;
        }
        let Ok(entries) = fs.read_dir(&d) else { continue };
        for e in entries {
            n += 1;
            if e.is_dir && !e.is_symlink {
                queue.push(d.join(&e.name));
            }
        }
    }
    n.min(cap)
}

// ---- files dropped in from outside ----

/// Most files and bytes one drop copies: a stray drop of a huge folder stops before it starts.
pub const IMPORT_MAX_FILES: usize = 5_000;
pub const IMPORT_MAX_BYTES: u64 = 512 * 1024 * 1024;

/// What a drop copied.
#[derive(Debug, Default, PartialEq)]
pub struct Imported {
    /// The dropped files and folders as they're named in the project now.
    pub top: Vec<PathBuf>,
    pub files: usize,
    pub bytes: u64,
    /// Links left out (they could point anywhere on this machine).
    pub skipped_links: usize,
}

/// `name` in `dir`, or `name 2`, `name 3`… (before the extension) when it's taken.
pub fn free_name(fs: &dyn ProjectFs, dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !fs.lexists(&first) {
        return first;
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    (2..).map(|n| dir.join(format!("{stem} {n}{ext}"))).find(|p| !fs.lexists(p)).expect("a free name")
}

/// Files and bytes under `sources` (on this machine), links skipped; Err past the limits.
fn import_size(sources: &[PathBuf]) -> Result<(usize, u64), String> {
    let (mut files, mut bytes) = (0usize, 0u64);
    let mut queue: Vec<PathBuf> = sources.to_vec();
    while let Some(p) = queue.pop() {
        let Ok(meta) = std::fs::symlink_metadata(&p) else { continue };
        if meta.is_dir() {
            if let Ok(rd) = std::fs::read_dir(&p) {
                queue.extend(rd.flatten().map(|e| e.path()));
            }
        } else if meta.is_file() {
            files += 1;
            bytes += meta.len();
        }
        if files > IMPORT_MAX_FILES || bytes > IMPORT_MAX_BYTES {
            return Err(format!("That's more than {IMPORT_MAX_FILES} files or {} MB: copy it another way", IMPORT_MAX_BYTES / 1024 / 1024));
        }
    }
    Ok((files, bytes))
}

/// Copy files and folders from this machine into `dest` in the project (on this machine or a
/// server): a taken name gets a number. Links are left out. `progress(done, total)` is called
/// after each file.
pub fn import_paths(fs: &dyn ProjectFs, sources: &[PathBuf], dest: &Path, progress: &dyn Fn(usize, usize)) -> Result<Imported, String> {
    let (total, _) = import_size(sources)?;
    let mut out = Imported::default();
    for src in sources {
        let Some(name) = src.file_name().map(|n| n.to_string_lossy().into_owned()) else { continue };
        let meta = std::fs::symlink_metadata(src).map_err(|e| format!("{}: {e}", src.display()))?;
        if meta.file_type().is_symlink() {
            out.skipped_links += 1;
            continue;
        }
        let to = free_name(fs, dest, &name);
        // Folder by folder: (from here, to there).
        let mut queue = vec![(src.clone(), to.clone())];
        while let Some((from, to)) = queue.pop() {
            let meta = std::fs::symlink_metadata(&from).map_err(|e| format!("{}: {e}", from.display()))?;
            if meta.file_type().is_symlink() {
                out.skipped_links += 1;
            } else if meta.is_dir() {
                fs.create_dir_all(&to).map_err(io)?;
                let rd = std::fs::read_dir(&from).map_err(|e| format!("{}: {e}", from.display()))?;
                for e in rd.flatten() {
                    queue.push((e.path(), to.join(e.file_name())));
                }
            } else {
                let data = std::fs::read(&from).map_err(|e| format!("{}: {e}", from.display()))?;
                fs.save(&to, &data).map_err(io)?;
                out.files += 1;
                out.bytes += data.len() as u64;
                progress(out.files, total);
            }
        }
        out.top.push(to);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::tests::fixture;
    use crate::pfs::LocalFs;

    #[test]
    fn names_are_checked() {
        assert_eq!(validate_name("  "), Some("Name is empty"));
        assert_eq!(validate_name("/etc/x"), Some("Use a name relative to the folder"));
        assert_eq!(validate_name("a/../b"), Some("Name cannot contain .."));
        assert_eq!(validate_name("./"), Some("Name is empty"));
        assert_eq!(validate_name("src/new.rs"), None);
    }

    #[test]
    fn create_rename_move_delete() {
        let d = fixture(&[("a.txt", "a"), ("dir/b.txt", "b")]);
        let root = d.path();
        // Nested names make folders.
        let f = create_file(&LocalFs, root, "x/y/new.rs").unwrap();
        assert!(f.is_file());
        assert_eq!(create_file(&LocalFs, root, "a.txt").unwrap_err(), "a.txt already exists");
        let folder = create_folder(&LocalFs, root, "made/deep").unwrap();
        assert!(folder.is_dir());

        let r = rename_path(&LocalFs, &root.join("a.txt"), "c.txt").unwrap();
        assert!(r.is_file() && !root.join("a.txt").exists());
        assert_eq!(rename_path(&LocalFs, &r, "dir").unwrap_err(), "dir already exists");
        // Same name: nothing to do.
        assert_eq!(rename_path(&LocalFs, &r, "c.txt").unwrap(), r);

        let m = move_path(&LocalFs, &r, &root.join("dir")).unwrap();
        assert_eq!(m, root.join("dir/c.txt"));
        assert!(move_path(&LocalFs, &root.join("dir"), &root.join("dir/sub")).unwrap_err().contains("into itself"));

        assert_eq!(count_entries(&LocalFs, &root.join("dir"), 100), 2);
        delete_path(&LocalFs, &root.join("dir")).unwrap();
        assert!(!root.join("dir").exists());
        delete_path(&LocalFs, &f).unwrap();
        assert!(!f.exists());
    }

    #[test]
    fn dropped_files_and_folders_are_copied_in() {
        let from = fixture(&[("photo.png", "png"), ("notes/a.md", "a"), ("notes/deep/b.md", "b")]);
        std::os::unix::fs::symlink("/etc/passwd", from.path().join("notes/link")).unwrap();
        let to = fixture(&[("photo.png", "taken"), ("docs/x", "")]);
        let fs = LocalFs;
        let calls = std::sync::Mutex::new(vec![]);
        let got = import_paths(&fs, &[from.path().join("photo.png"), from.path().join("notes")], &to.path().join("docs"), &|d, t| calls.lock().unwrap().push((d, t))).unwrap();
        assert_eq!(got.top, vec![to.path().join("docs/photo.png"), to.path().join("docs/notes")]);
        assert_eq!((got.files, got.skipped_links), (3, 1));
        assert_eq!(std::fs::read_to_string(to.path().join("docs/notes/deep/b.md")).unwrap(), "b");
        assert!(!to.path().join("docs/notes/link").exists(), "links stay out");
        assert_eq!(calls.lock().unwrap().last(), Some(&(3, 3)));
        // Again into the root: the taken name gets a number.
        let got = import_paths(&fs, &[from.path().join("photo.png")], to.path(), &|_, _| {}).unwrap();
        assert_eq!(got.top, vec![to.path().join("photo 2.png")]);
        assert_eq!(std::fs::read_to_string(to.path().join("photo.png")).unwrap(), "taken");
        assert_eq!(free_name(&fs, to.path(), "docs"), to.path().join("docs 2"));
    }
}
