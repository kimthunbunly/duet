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
}
