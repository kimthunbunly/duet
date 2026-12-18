//! The project's filesystem: where a project's files live. Every read, write and listing of
//! project files goes through a [`ProjectFs`], so the same tree, buffers and file operations work
//! on a local folder ([`LocalFs`]) and on a folder on a server over SSH (a remote
//! implementation that talks to `duet-remote`).
//!
//! Paths are always the files' own absolute paths on the machine that holds them: a remote
//! project's paths are the server's paths. Which machine that is comes from the `Fs` handle a
//! project carries, never from the path.
//!
//! Duet's own state (config, sessions, review snapshots, updates) is always local and keeps using
//! `std::fs` directly.

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

/// A shared handle to a project's filesystem.
pub type Fs = Arc<dyn ProjectFs>;

/// What a path is (`symlink_metadata` style when asked through `lstat`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Meta {
    pub is_dir: bool,
    pub is_file: bool,
    pub is_symlink: bool,
    pub len: u64,
    pub mtime: Option<SystemTime>,
}

/// One entry of a folder listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    /// A folder, or a symlink that points at one.
    pub is_dir: bool,
    pub is_file: bool,
    pub is_symlink: bool,
}

/// Every non-ignored file under a root, capped (quick open, the AI's file list).
#[derive(Debug, Clone, Default)]
pub struct WalkResult {
    /// Root-relative file paths with forward slashes.
    pub files: Vec<String>,
    pub truncated: bool,
}

/// Where a project's files live. Implementations must be cheap to call from the UI thread for
/// single files and listings; whole-tree work (`walk_files`) is called from a worker thread.
pub trait ProjectFs: Send + Sync {
    /// "Local", or the SSH host the files are on.
    fn host(&self) -> Option<&str> {
        None
    }

    fn is_local(&self) -> bool {
        self.host().is_none()
    }

    fn read(&self, path: &Path) -> io::Result<Vec<u8>>;

    /// Replace a file's contents, keeping its permissions when it exists.
    fn write(&self, path: &Path, data: &[u8]) -> io::Result<()>;

    /// Follows symlinks.
    fn stat(&self, path: &Path) -> io::Result<Meta>;

    /// A file's bytes and what it looked like when read: one round trip on a server.
    fn read_with_meta(&self, path: &Path) -> io::Result<(Vec<u8>, Meta)> {
        let bytes = self.read(path)?;
        Ok((bytes, self.stat(path)?))
    }

    /// Save a file: its folder made if missing, written in place, and what it looks like now
    /// (one round trip on a server).
    fn save(&self, path: &Path, data: &[u8]) -> io::Result<Meta> {
        if let Some(dir) = path.parent() {
            self.create_dir_all(dir)?;
        }
        self.write(path, data)?;
        self.stat(path)
    }

    /// Doesn't follow symlinks.
    fn lstat(&self, path: &Path) -> io::Result<Meta>;

    /// A folder's entries, unsorted (no "." or "..").
    fn read_dir(&self, path: &Path) -> io::Result<Vec<Entry>>;

    fn create_dir_all(&self, path: &Path) -> io::Result<()>;

    /// A new empty file; fails when something is already there.
    fn create_new(&self, path: &Path) -> io::Result<()>;

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()>;

    fn remove_file(&self, path: &Path) -> io::Result<()>;

    fn remove_dir_all(&self, path: &Path) -> io::Result<()>;

    /// Every non-ignored file under `root` (.gitignore aware, without .git, node_modules and,
    /// when `root` is the home folder, its hidden tool folders), capped at `limit`.
    fn walk_files(&self, root: &Path, limit: usize) -> WalkResult;

    /// The user's home folder on that machine.
    fn home_dir(&self) -> Option<PathBuf>;

    /// Watch `root` and everything under it (not `.git` or `node_modules`). Changed paths
    /// collect in the returned [`Watch`]; `wake` is called when there are some. Watching stops
    /// when the `Watch` is dropped.
    fn watch(&self, root: &Path, wake: Wake) -> io::Result<Watch>;

    /// False once the connection to a remote machine is lost.
    fn connected(&self) -> bool {
        true
    }

    /// Run a program on that machine (git, a formatter) and wait for it. Blocks: call it off
    /// the UI thread.
    fn run(&self, spec: &RunSpec) -> io::Result<RunOutput>;

    /// Git repositories in the project's folders (see `git::scan_repos`).
    fn scan_repos(&self, root: &Path, depth: u8, submodules: bool) -> Vec<PathBuf>;

    /// The formatters for `path`, as `format::choose` picks them, looking at that machine's
    /// files.
    fn choose_formatters(&self, path: &Path, root: &Path, setting: crate::config::Formatter, lsp_can_format: bool) -> Vec<crate::format::Formatter>;

    /// A request only a server's helper answers ([`crate::remote::server::Ext`]); here, and
    /// for names it doesn't know, `Unsupported`.
    fn ext(&self, name: &str, _args: serde_json::Value) -> io::Result<serde_json::Value> {
        Err(io::Error::new(io::ErrorKind::Unsupported, format!("\"{name}\" runs only on a server")))
    }

    /// Search the project's files (see `project_search::search_project`). `cancel` is honoured
    /// on this machine; a server's search runs to the end.
    fn search(&self, root: &Path, opts: &crate::project_search::SearchOptions, cancel: &std::sync::atomic::AtomicBool) -> Result<crate::project_search::SearchResults, String>;

    // Conveniences on top of the above.

    fn exists(&self, path: &Path) -> bool {
        self.stat(path).is_ok()
    }

    /// Exists, even as a broken symlink.
    fn lexists(&self, path: &Path) -> bool {
        self.lstat(path).is_ok()
    }

    fn is_dir(&self, path: &Path) -> bool {
        self.stat(path).is_ok_and(|m| m.is_dir)
    }

    fn is_file(&self, path: &Path) -> bool {
        self.stat(path).is_ok_and(|m| m.is_file)
    }

    fn read_to_string(&self, path: &Path) -> io::Result<String> {
        String::from_utf8(self.read(path)?).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }
}

/// A program to run: on this machine, or on a server through `duet-remote`.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RunSpec {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    /// Written to its stdin (closed after); None: no stdin.
    pub stdin: Option<String>,
    pub env: Vec<(String, String)>,
    pub env_remove: Vec<String>,
    /// Killed after this long.
    pub timeout_ms: Option<u64>,
    /// With PATH as the user's login shell sets it (where npm, nvm or bun put tools). On this
    /// machine Duet already has it; on a server, commands ssh runs get only the system's.
    #[serde(default)]
    pub login_path: bool,
}

impl RunSpec {
    pub fn new(program: impl Into<String>, args: &[&str], cwd: &Path) -> Self {
        Self { program: program.into(), args: args.iter().map(|a| a.to_string()).collect(), cwd: cwd.to_path_buf(), ..Default::default() }
    }
}

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RunOutput {
    /// None when it was killed (timed out, or a signal).
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl RunOutput {
    pub fn ok(&self) -> bool {
        self.code == Some(0)
    }
}

/// Run `spec` here: stdin written and stdout/stderr read on threads (a big input can't
/// deadlock), killed after its timeout.
pub fn run_local(spec: &RunSpec) -> io::Result<RunOutput> {
    use std::io::{Read, Write};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args).current_dir(&spec.cwd);
    for (k, v) in &spec.env {
        cmd.env(k, v);
    }
    for k in &spec.env_remove {
        cmd.env_remove(k);
    }
    let mut child = cmd.stdin(if spec.stdin.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let mut stdin = child.stdin.take();
    let input = spec.stdin.clone().unwrap_or_default().into_bytes();
    let writer = std::thread::spawn(move || {
        if let Some(s) = stdin.as_mut() {
            let _ = s.write_all(&input);
        }
        // Dropping stdin closes it.
    });
    let reader = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut p) = pipe {
                let _ = p.read_to_end(&mut buf);
            }
            String::from_utf8_lossy(&buf).into_owned()
        })
    };
    let out = reader(child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let err = reader(child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let status = match spec.timeout_ms.map(Duration::from_millis) {
        None => Some(child.wait()?),
        Some(timeout) => {
            let start = Instant::now();
            loop {
                if let Some(status) = child.try_wait()? {
                    break Some(status);
                }
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    };
    let _ = writer.join();
    let stdout = out.join().unwrap_or_default();
    let stderr = err.join().unwrap_or_default();
    Ok(RunOutput { code: status.and_then(|s| s.code()), stdout, stderr })
}

/// Called from a watcher's thread when changes are waiting.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// Paths changed under a watched folder, taken by the UI with [`Watch::drain`].
pub struct Watch {
    pending: Arc<Mutex<BTreeSet<PathBuf>>>,
    /// What keeps the watching going (a watcher, or a remote watch's handle).
    _guard: Box<dyn Send>,
}

impl Watch {
    pub fn new(pending: Arc<Mutex<BTreeSet<PathBuf>>>, guard: Box<dyn Send>) -> Self {
        Self { pending, _guard: guard }
    }

    /// Paths changed since the last call.
    pub fn drain(&self) -> Vec<PathBuf> {
        std::mem::take(&mut *self.pending.lock().unwrap()).into_iter().collect()
    }
}

/// Changes in these folders are tools' churn, not the project's.
pub fn is_churn(path: &Path) -> bool {
    path.components().any(|c| matches!(c.as_os_str().to_str(), Some(".git" | "node_modules")))
}

/// The machine Duet runs on.
#[derive(Debug, Default)]
pub struct LocalFs;

/// The shared local filesystem handle.
pub fn local() -> Fs {
    static LOCAL: OnceLock<Fs> = OnceLock::new();
    LOCAL.get_or_init(|| Arc::new(LocalFs)).clone()
}

fn meta_of(m: &std::fs::Metadata) -> Meta {
    Meta { is_dir: m.is_dir(), is_file: m.is_file(), is_symlink: m.file_type().is_symlink(), len: m.len(), mtime: m.modified().ok() }
}

impl ProjectFs for LocalFs {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        std::fs::read(path)
    }

    fn write(&self, path: &Path, data: &[u8]) -> io::Result<()> {
        std::fs::write(path, data)
    }

    fn stat(&self, path: &Path) -> io::Result<Meta> {
        std::fs::metadata(path).map(|m| meta_of(&m))
    }

    fn lstat(&self, path: &Path) -> io::Result<Meta> {
        std::fs::symlink_metadata(path).map(|m| meta_of(&m))
    }

    fn read_dir(&self, path: &Path) -> io::Result<Vec<Entry>> {
        let mut out = vec![];
        for d in std::fs::read_dir(path)?.filter_map(Result::ok) {
            let Ok(ft) = d.file_type() else { continue };
            let is_symlink = ft.is_symlink();
            out.push(Entry {
                name: d.file_name().to_string_lossy().into_owned(),
                is_dir: ft.is_dir() || (is_symlink && d.path().is_dir()),
                is_file: ft.is_file() || (is_symlink && d.path().is_file()),
                is_symlink,
            });
        }
        Ok(out)
    }

    fn create_dir_all(&self, path: &Path) -> io::Result<()> {
        std::fs::create_dir_all(path)
    }

    fn create_new(&self, path: &Path) -> io::Result<()> {
        std::fs::File::create_new(path).map(|_| ())
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        std::fs::rename(from, to)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        std::fs::remove_file(path)
    }

    fn remove_dir_all(&self, path: &Path) -> io::Result<()> {
        std::fs::remove_dir_all(path)
    }

    fn walk_files(&self, root: &Path, limit: usize) -> WalkResult {
        walk_local(root, limit, dirs::home_dir().is_some_and(|h| h == root))
    }

    fn home_dir(&self) -> Option<PathBuf> {
        dirs::home_dir()
    }

    fn watch(&self, root: &Path, wake: Wake) -> io::Result<Watch> {
        use notify::{RecursiveMode, Watcher};
        let pending: Arc<Mutex<BTreeSet<PathBuf>>> = Arc::default();
        let p = Arc::clone(&pending);
        let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            let Ok(ev) = res else { return };
            if matches!(ev.kind, notify::EventKind::Access(_)) {
                return;
            }
            let mut any = false;
            {
                let mut set = p.lock().unwrap();
                for path in ev.paths.into_iter().filter(|p| !is_churn(p)) {
                    set.insert(path);
                    any = true;
                }
            }
            if any {
                wake();
            }
        })
        .map_err(io::Error::other)?;
        watcher.watch(root, RecursiveMode::Recursive).map_err(io::Error::other)?;
        Ok(Watch::new(pending, Box::new(watcher)))
    }

    fn run(&self, spec: &RunSpec) -> io::Result<RunOutput> {
        run_local(spec)
    }

    fn scan_repos(&self, root: &Path, depth: u8, submodules: bool) -> Vec<PathBuf> {
        crate::git::scan_repos(root, depth, submodules)
    }

    fn choose_formatters(&self, path: &Path, root: &Path, setting: crate::config::Formatter, lsp_can_format: bool) -> Vec<crate::format::Formatter> {
        crate::format::choose(path, root, setting, lsp_can_format)
    }

    fn search(&self, root: &Path, opts: &crate::project_search::SearchOptions, cancel: &std::sync::atomic::AtomicBool) -> Result<crate::project_search::SearchResults, String> {
        crate::project_search::search_project(root, opts, cancel)
    }
}

/// ripgrep's walker over a folder on this machine: .gitignore aware, parallel, capped. Also what
/// `duet-remote` runs on the server.
pub fn walk_local(root: &Path, limit: usize, is_home: bool) -> WalkResult {
    use std::sync::Mutex;
    let files = Arc::new(Mutex::new(Vec::<String>::new()));
    let walker = ignore::WalkBuilder::new(root)
        .hidden(false)
        .git_ignore(true)
        .git_global(false)
        .git_exclude(false)
        .require_git(false)
        .parents(false)
        .filter_entry(move |e| {
            let name = e.file_name().to_string_lossy();
            if crate::files::is_hard_excluded(&name) {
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
mod tests {
    use super::*;

    #[test]
    fn local_basics() {
        let d = tempfile::tempdir().unwrap();
        let fs = local();
        let a = d.path().join("x/a.txt");
        fs.create_dir_all(a.parent().unwrap()).unwrap();
        fs.create_new(&a).unwrap();
        assert!(fs.create_new(&a).is_err(), "create_new refuses an existing file");
        fs.write(&a, b"hi").unwrap();
        assert_eq!(fs.read_to_string(&a).unwrap(), "hi");
        let m = fs.stat(&a).unwrap();
        assert!(m.is_file && !m.is_dir && m.len == 2 && m.mtime.is_some());
        assert!(fs.is_dir(&d.path().join("x")));
        let es = fs.read_dir(&d.path().join("x")).unwrap();
        assert_eq!(es, vec![Entry { name: "a.txt".into(), is_dir: false, is_file: true, is_symlink: false }]);
        let b = d.path().join("x/b.txt");
        fs.rename(&a, &b).unwrap();
        assert!(!fs.exists(&a) && fs.exists(&b));
        fs.remove_file(&b).unwrap();
        fs.remove_dir_all(&d.path().join("x")).unwrap();
        assert!(!fs.exists(&d.path().join("x")));
        assert!(fs.is_local());
    }
}
