//! The folder a server for a file runs in: its package in a monorepo (copane's `projectRoot.ts`).

use std::path::{Path, PathBuf};

/// Files that mark a project for each server family: the nearest folder with one is the
/// server's root. TypeScript goes by package, not tsconfig: the server finds each file's
/// tsconfig itself, and a package often has several (Nuxt's server/tsconfig.json).
pub fn markers(family: &str) -> &'static [&'static str] {
    match family {
        "typescript" | "vue" => &["package.json"],
        "go" => &["go.mod"],
        "python" => &[
            "pyproject.toml",
            "setup.py",
            "setup.cfg",
            "requirements.txt",
        ],
        "rust" => &["Cargo.toml"],
        _ => &[],
    }
}

/// The nearest folder between `file` and `root` holding one of `family`'s markers, else `root`.
/// Never above `root`, and `root` for files outside it.
pub fn project_root(family: &str, file: &Path, root: &Path) -> PathBuf {
    let markers = markers(family);
    if markers.is_empty() || !file.starts_with(root) {
        return root.to_owned();
    }
    let mut dir = file.parent();
    while let Some(d) = dir {
        if !d.starts_with(root) {
            break;
        }
        if markers.iter().any(|m| d.join(m).is_file()) {
            return d.to_owned();
        }
        if d == root {
            break;
        }
        dir = d.parent();
    }
    root.to_owned()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A temporary folder removed on drop (canonical, so macOS's /var → /private/var is settled).
    pub struct TempDir(pub PathBuf);
    impl TempDir {
        pub fn new() -> Self {
            static N: AtomicUsize = AtomicUsize::new(0);
            let p = std::env::temp_dir().join(format!(
                "duet-lsp-test-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(std::fs::canonicalize(&p).unwrap())
        }
        pub fn write(&self, rel: &str, text: &str) -> PathBuf {
            let p = self.0.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, text).unwrap();
            p
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn nearest_package_within_root() {
        let t = TempDir::new();
        let root = &t.0;
        t.write("package.json", "{}");
        t.write("packages/api/package.json", "{}");
        let f = t.write("packages/api/src/deep/a.ts", "");
        let g = t.write("packages/web/src/b.ts", "");
        assert_eq!(
            project_root("typescript", &f, root),
            root.join("packages/api")
        );
        assert_eq!(project_root("typescript", &g, root), *root);
        // Other families have other markers.
        assert_eq!(project_root("rust", &f, root), *root);
        let c = t.write("crates/x/Cargo.toml", "");
        assert_eq!(
            project_root("rust", &c.parent().unwrap().join("src/lib.rs"), root),
            root.join("crates/x")
        );
        assert_eq!(project_root("c", &f, root), *root);
    }

    #[test]
    fn never_above_root_and_root_for_outside_files() {
        let t = TempDir::new();
        t.write("package.json", "{}");
        let root = t.0.join("sub");
        let f = t.write("sub/x/a.ts", "");
        assert_eq!(project_root("typescript", &f, &root), root);
        assert_eq!(
            project_root("typescript", Path::new("/elsewhere/a.ts"), &root),
            root
        );
    }

    #[test]
    fn python_markers() {
        let t = TempDir::new();
        t.write("svc/pyproject.toml", "");
        let f = t.write("svc/pkg/m.py", "");
        assert_eq!(project_root("python", &f, &t.0), t.0.join("svc"));
    }
}
