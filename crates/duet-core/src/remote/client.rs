//! Duet's side of a connection to `duet-remote`, and the [`RemoteFs`] built on it.

use super::proto::{self, Event, Hello, Req, Request, Response, WireEntry, WireMeta, WireWalk};
use crate::pfs::{Entry, Meta, ProjectFs, RunOutput, RunSpec, WalkResult, Wake, Watch};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

type Reply = Result<Value, proto::WireError>;

/// Where a watch's changes go.
type OnChange = Box<dyn Fn(Vec<PathBuf>) + Send>;

/// How long one request may take before Duet gives up on it (a walk of a big tree included).
const TIMEOUT: Duration = Duration::from_secs(60);

/// A live connection: requests go out on `writer`, a reader thread hands each answer to whoever
/// asked. Usable from any thread.
pub struct Conn {
    writer: Mutex<Box<dyn Write + Send>>,
    pending: Arc<Mutex<HashMap<u64, Sender<Reply>>>>,
    /// Watches by id: the helper's change events go to them.
    watches: Arc<Mutex<HashMap<u64, OnChange>>>,
    next: AtomicU64,
    alive: Arc<AtomicBool>,
    /// The ssh process, stopped when the connection is dropped.
    child: Mutex<Option<Child>>,
    /// What the other side last wrote on stderr (ssh's own errors), for messages.
    stderr: Arc<Mutex<String>>,
}

fn lost() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "the connection to the server was lost")
}

impl Conn {
    pub fn new(reader: impl Read + Send + 'static, writer: impl Write + Send + 'static) -> Self {
        let pending: Arc<Mutex<HashMap<u64, Sender<Reply>>>> = Arc::default();
        let watches: Arc<Mutex<HashMap<u64, OnChange>>> = Arc::default();
        let alive = Arc::new(AtomicBool::new(true));
        {
            let pending = Arc::clone(&pending);
            let watches = Arc::clone(&watches);
            let alive = Arc::clone(&alive);
            std::thread::spawn(move || {
                for line in BufReader::new(reader).lines() {
                    let Ok(line) = line else { break };
                    if line.starts_with("{\"event\"") {
                        if let Ok(ev) = serde_json::from_str::<Event>(&line)
                            && let Some(on) = watches.lock().unwrap().get(&ev.watch)
                        {
                            on(ev.paths);
                        }
                        continue;
                    }
                    let Ok(resp) = serde_json::from_str::<Response>(&line) else { continue };
                    let reply = match resp.err {
                        Some(e) => Err(e),
                        None => Ok(resp.ok.unwrap_or(Value::Null)),
                    };
                    if let Some(tx) = pending.lock().unwrap().remove(&resp.id) {
                        let _ = tx.send(reply);
                    }
                }
                alive.store(false, Ordering::SeqCst);
                // Wake everyone still waiting: dropping their senders ends their wait.
                pending.lock().unwrap().clear();
            });
        }
        Self {
            writer: Mutex::new(Box::new(writer)),
            pending,
            watches,
            next: AtomicU64::new(1),
            alive,
            child: Mutex::new(None),
            stderr: Arc::default(),
        }
    }

    /// A connection over a child process's stdin and stdout (ssh running the helper). Its
    /// stderr is kept for error messages.
    pub fn spawn(mut child: Child) -> io::Result<Self> {
        let stdin = child.stdin.take().ok_or_else(|| io::Error::other("no stdin"))?;
        let stdout = child.stdout.take().ok_or_else(|| io::Error::other("no stdout"))?;
        let conn = Self::new(stdout, stdin);
        if let Some(mut err) = child.stderr.take() {
            let keep = Arc::clone(&conn.stderr);
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                while let Ok(n) = err.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    let mut s = keep.lock().unwrap();
                    s.push_str(&String::from_utf8_lossy(&buf[..n]));
                    // Only the tail matters.
                    if s.len() > 8192 {
                        let cut = s.len() - 4096;
                        let cut = (cut..s.len()).find(|i| s.is_char_boundary(*i)).unwrap_or(cut);
                        s.drain(..cut);
                    }
                }
            });
        }
        *conn.child.lock().unwrap() = Some(child);
        Ok(conn)
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    /// What the server side printed on stderr (ssh errors), trimmed.
    pub fn stderr_text(&self) -> String {
        self.stderr.lock().unwrap().trim().to_string()
    }

    /// The stderr text, still readable after the connection is gone.
    pub fn stderr_handle(&self) -> Arc<Mutex<String>> {
        Arc::clone(&self.stderr)
    }

    /// Send a request and wait for its answer.
    /// Requests made so far (to count round trips).
    pub fn requests(&self) -> u64 {
        self.next.load(Ordering::Relaxed)
    }

    pub fn call(&self, req: Req) -> io::Result<Value> {
        if !self.is_alive() {
            return Err(lost());
        }
        // DUET_REMOTE_TRACE=1: each request, its time, and whether the UI thread waited on it.
        let trace = std::env::var_os("DUET_REMOTE_TRACE").map(|_| {
            let op = serde_json::to_value(&req).ok().and_then(|v| v.get("op")?.as_str().map(str::to_string)).unwrap_or_default();
            (op, std::time::Instant::now())
        });
        let r = self.call_inner(req);
        if let Some((op, t)) = trace {
            let thread = std::thread::current().name().unwrap_or("?").to_string();
            eprintln!("[remote] {op:<18} {:>7.1} ms  {}", t.elapsed().as_secs_f64() * 1000.0, if thread == "main" { "UI THREAD" } else { "" });
        }
        r
    }

    fn call_inner(&self, req: Req) -> io::Result<Value> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = channel();
        self.pending.lock().unwrap().insert(id, tx);
        let line = serde_json::to_string(&Request { id, req }).map_err(io::Error::other)?;
        {
            let mut w = self.writer.lock().unwrap();
            if writeln!(w, "{line}").and_then(|_| w.flush()).is_err() {
                self.pending.lock().unwrap().remove(&id);
                return Err(lost());
            }
        }
        match rx.recv_timeout(TIMEOUT) {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(e)) => Err(proto::error_from_wire(e)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                self.pending.lock().unwrap().remove(&id);
                Err(io::Error::new(io::ErrorKind::TimedOut, "the server took too long to answer"))
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(lost()),
        }
    }

    /// Send a request without waiting for its answer (stopping a watch).
    pub fn send(&self, req: Req) {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        if let Ok(line) = serde_json::to_string(&Request { id, req }) {
            let mut w = self.writer.lock().unwrap();
            let _ = writeln!(w, "{line}").and_then(|_| w.flush());
        }
    }

    pub fn call_as<T: DeserializeOwned>(&self, req: Req) -> io::Result<T> {
        serde_json::from_value(self.call(req)?).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.lock().unwrap().take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// A project folder on a server, read and written through `duet-remote`.
pub struct RemoteFs {
    host: String,
    /// Replaced when Duet reconnects ([`RemoteFs::adopt`]).
    conn: std::sync::RwLock<Arc<Conn>>,
    hello: Hello,
}

/// Keeps a remote watch going; dropping it stops the watch on the server.
struct RemoteWatch {
    conn: Arc<Conn>,
    id: u64,
}

impl Drop for RemoteWatch {
    fn drop(&mut self) {
        self.conn.watches.lock().unwrap().remove(&self.id);
        if self.conn.is_alive() {
            self.conn.send(Req::Unwatch { watch: self.id });
        }
    }
}

impl RemoteFs {
    /// Greet the helper and check it speaks this protocol.
    pub fn new(host: impl Into<String>, conn: Conn) -> io::Result<Self> {
        let hello: Hello = conn.call_as(Req::Hello)?;
        if hello.protocol != proto::PROTOCOL {
            return Err(io::Error::other(format!(
                "the helper on the server speaks protocol {}, this Duet speaks {}",
                hello.protocol,
                proto::PROTOCOL
            )));
        }
        Ok(Self { host: host.into(), conn: std::sync::RwLock::new(Arc::new(conn)), hello })
    }

    pub fn hello(&self) -> &Hello {
        &self.hello
    }

    /// The connection in use now.
    pub fn conn(&self) -> Arc<Conn> {
        self.conn.read().unwrap().clone()
    }

    /// Use `fresh`'s connection from now on (a reconnect to the same host): every holder of
    /// this RemoteFs follows. Watches made on the old one end with it: start them again.
    pub fn adopt(&self, fresh: &RemoteFs) {
        *self.conn.write().unwrap() = fresh.conn();
    }

    fn unit(&self, req: Req) -> io::Result<()> {
        self.conn().call(req).map(|_| ())
    }
}

impl ProjectFs for RemoteFs {
    fn host(&self) -> Option<&str> {
        Some(&self.host)
    }

    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        let data: String = self.conn().call_as(Req::Read { path: path.into() })?;
        proto::decode_bytes(&data)
    }

    fn write(&self, path: &Path, data: &[u8]) -> io::Result<()> {
        self.unit(Req::Write { path: path.into(), data: proto::encode_bytes(data) })
    }

    fn read_with_meta(&self, path: &Path) -> io::Result<(Vec<u8>, Meta)> {
        #[derive(serde::Deserialize)]
        struct Got {
            data: String,
            meta: WireMeta,
        }
        let got: Got = self.conn().call_as(Req::ReadMeta { path: path.into() })?;
        Ok((proto::decode_bytes(&got.data)?, got.meta.into()))
    }

    fn save(&self, path: &Path, data: &[u8]) -> io::Result<Meta> {
        self.conn().call_as::<WireMeta>(Req::Save { path: path.into(), data: proto::encode_bytes(data) }).map(Into::into)
    }

    fn stat(&self, path: &Path) -> io::Result<Meta> {
        self.conn().call_as::<WireMeta>(Req::Stat { path: path.into() }).map(Into::into)
    }

    fn lstat(&self, path: &Path) -> io::Result<Meta> {
        self.conn().call_as::<WireMeta>(Req::Lstat { path: path.into() }).map(Into::into)
    }

    fn read_dir(&self, path: &Path) -> io::Result<Vec<Entry>> {
        let es: Vec<WireEntry> = self.conn().call_as(Req::ReadDir { path: path.into() })?;
        Ok(es.into_iter().map(|e| Entry { name: e.name, is_dir: e.is_dir, is_file: e.is_file, is_symlink: e.is_symlink }).collect())
    }

    fn create_dir_all(&self, path: &Path) -> io::Result<()> {
        self.unit(Req::CreateDirAll { path: path.into() })
    }

    fn create_new(&self, path: &Path) -> io::Result<()> {
        self.unit(Req::CreateNew { path: path.into() })
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.unit(Req::Rename { from: from.into(), to: to.into() })
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        self.unit(Req::RemoveFile { path: path.into() })
    }

    fn remove_dir_all(&self, path: &Path) -> io::Result<()> {
        self.unit(Req::RemoveDirAll { path: path.into() })
    }

    fn walk_files(&self, root: &Path, limit: usize) -> WalkResult {
        let w: WireWalk = self.conn().call_as(Req::Walk { root: root.into(), limit }).unwrap_or_default();
        WalkResult { files: w.files, truncated: w.truncated }
    }

    fn home_dir(&self) -> Option<PathBuf> {
        self.hello.home.clone()
    }

    fn watch(&self, root: &Path, wake: Wake) -> io::Result<Watch> {
        let conn = self.conn();
        let id: u64 = conn.call_as(Req::Watch { root: root.into() })?;
        let pending: Arc<Mutex<std::collections::BTreeSet<PathBuf>>> = Arc::default();
        let p = Arc::clone(&pending);
        conn.watches.lock().unwrap().insert(
            id,
            Box::new(move |paths| {
                p.lock().unwrap().extend(paths);
                wake();
            }),
        );
        Ok(Watch::new(pending, Box::new(RemoteWatch { conn, id })))
    }

    fn connected(&self) -> bool {
        self.conn().is_alive()
    }

    fn run(&self, spec: &RunSpec) -> io::Result<RunOutput> {
        self.conn().call_as(Req::Run { spec: spec.clone() })
    }

    fn scan_repos(&self, root: &Path, depth: u8, submodules: bool) -> Vec<PathBuf> {
        self.conn().call_as(Req::ScanRepos { root: root.into(), depth, submodules }).unwrap_or_default()
    }

    fn choose_formatters(&self, path: &Path, root: &Path, setting: crate::config::Formatter, lsp: bool) -> Vec<crate::format::Formatter> {
        self.conn().call_as(Req::ChooseFormatters { path: path.into(), root: root.into(), setting, lsp }).unwrap_or_default()
    }

    fn ext(&self, name: &str, args: serde_json::Value) -> io::Result<serde_json::Value> {
        self.conn().call(Req::Ext { name: name.into(), args })
    }

    fn search(&self, root: &Path, opts: &crate::project_search::SearchOptions, _cancel: &std::sync::atomic::AtomicBool) -> Result<crate::project_search::SearchResults, String> {
        self.conn().call_as(Req::Search { root: root.into(), opts: opts.clone() }).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::server;

    /// A helper served on a thread over pipes, as ssh would carry it.
    fn connect() -> RemoteFs {
        let (to_server_r, to_server_w) = io::pipe().unwrap();
        let (from_server_r, from_server_w) = io::pipe().unwrap();
        std::thread::spawn(move || server::serve(BufReader::new(to_server_r), from_server_w, "test"));
        RemoteFs::new("box", Conn::new(from_server_r, to_server_w)).unwrap()
    }

    #[test]
    fn files_over_the_protocol() {
        let d = tempfile::tempdir().unwrap();
        let fs = connect();
        assert_eq!(fs.host(), Some("box"));
        assert!(!fs.is_local());
        assert_eq!(fs.hello().version, "test");

        let a = d.path().join("src/a.txt");
        fs.create_dir_all(a.parent().unwrap()).unwrap();
        fs.create_new(&a).unwrap();
        assert_eq!(fs.create_new(&a).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        fs.write(&a, b"\xef\xbb\xbfhello\r\n").unwrap();
        assert_eq!(fs.read(&a).unwrap(), b"\xef\xbb\xbfhello\r\n");
        let m = fs.stat(&a).unwrap();
        assert!(m.is_file && m.len == 10);
        assert_eq!(m.mtime, std::fs::metadata(&a).unwrap().modified().ok(), "exact mtime");
        assert_eq!(fs.read(&d.path().join("nope")).unwrap_err().kind(), io::ErrorKind::NotFound);

        let es = fs.read_dir(&d.path().join("src")).unwrap();
        assert_eq!(es.len(), 1);
        assert_eq!(es[0].name, "a.txt");

        let w = fs.walk_files(d.path(), 100);
        assert_eq!(w.files, vec!["src/a.txt"]);

        let b = d.path().join("src/b.txt");
        fs.rename(&a, &b).unwrap();
        assert!(!fs.exists(&a) && fs.is_file(&b));
        fs.remove_file(&b).unwrap();
        fs.remove_dir_all(&d.path().join("src")).unwrap();
        assert!(!fs.exists(&d.path().join("src")));
    }

    #[test]
    fn a_watch_reports_changes_and_stops() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("node_modules/x")).unwrap();
        let fs = connect();
        let woke = Arc::new(AtomicBool::new(false));
        let w2 = Arc::clone(&woke);
        let watch = fs.watch(&root, Arc::new(move || w2.store(true, Ordering::SeqCst))).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        std::fs::write(root.join("src/a.rs"), "x").unwrap();
        std::fs::write(root.join("node_modules/x/i.js"), "x").unwrap();
        // A folder made after the watch began, and a file in it.
        std::fs::create_dir_all(root.join("src/new")).unwrap();
        std::thread::sleep(Duration::from_millis(600));
        std::fs::write(root.join("src/new/b.rs"), "x").unwrap();
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..40 {
            std::thread::sleep(Duration::from_millis(100));
            seen.extend(watch.drain());
            if seen.contains(&root.join("src/a.rs")) && seen.contains(&root.join("src/new/b.rs")) {
                break;
            }
        }
        assert!(woke.load(Ordering::SeqCst));
        assert!(seen.contains(&root.join("src/a.rs")), "{seen:?}");
        assert!(seen.contains(&root.join("src/new/b.rs")), "a new folder is watched: {seen:?}");
        assert!(!seen.iter().any(|p| p.starts_with(root.join("node_modules"))), "node_modules is skipped: {seen:?}");
        drop(watch);
        std::thread::sleep(Duration::from_millis(300));
        std::fs::write(root.join("src/c.rs"), "x").unwrap();
        std::thread::sleep(Duration::from_millis(400));
        assert!(fs.conn().watches.lock().unwrap().is_empty());
    }

    /// Git, search, the repository scan and formatters run on the server's side.
    #[test]
    fn git_search_and_formatters_over_the_connection() {
        use crate::git::GitRepo;
        use crate::pfs::Fs;
        use crate::project_search::{SearchOptions, replace_in_files};
        let d = crate::git::tests::repo(&[("a.txt", "one\ntwo\n"), ("web/package.json", "{\"prettier\": {}}\n")]);
        let root = d.path().canonicalize().unwrap();
        crate::git::tests::git(&root.join("web"), &["init", "-q"]);
        std::fs::write(root.join("a.txt"), "one\nTWO\n").unwrap();
        let fs: Fs = Arc::new(connect());

        let repo = GitRepo::discover(&fs, &root).expect("a repository over the connection");
        assert_eq!(repo.top, root);
        let (branch, entries) = repo.status().unwrap();
        assert!(branch.is_some());
        assert!(entries.iter().any(|e| e.rel == "a.txt" && e.y == 'M'), "{entries:?}");
        assert!(repo.diff(&root.join("a.txt"), false, false).contains("+TWO"));
        repo.stage(&[root.join("a.txt")]).unwrap();
        repo.commit("Shout two", false).unwrap();
        assert_eq!(repo.last_message(), "Shout two");
        assert_eq!(repo.head_text(&root.join("a.txt")).as_deref(), Some("one\nTWO\n"));
        assert_eq!(fs.scan_repos(&root, 2, false), vec![root.join("web")]);

        let never = std::sync::atomic::AtomicBool::new(false);
        let opts = SearchOptions { query: "TWO".into(), ..Default::default() };
        let found = fs.search(&root, &opts, &never).unwrap();
        assert_eq!(found.total_matches, 1);
        assert_eq!(found.files[0].rel, "a.txt");
        let rep = replace_in_files(fs.as_ref(), &found.files, &opts, "2").unwrap();
        assert_eq!(rep.replacements, 1, "the stamp from the server's search matches");
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "one\n2\n");

        let chain = fs.choose_formatters(&root.join("web/x.md"), &root, crate::config::Formatter::Auto, false);
        assert!(!chain.is_empty());
        let r = fs.run(&crate::pfs::RunSpec { stdin: Some("hi".into()), login_path: true, ..crate::pfs::RunSpec::new("cat", &[], &root) }).unwrap();
        assert_eq!((r.code, r.stdout.as_str()), (Some(0), "hi"));
        let missing = fs.run(&crate::pfs::RunSpec::new("no-such-tool-here", &[], &root)).unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound, "bun fmt treats a missing tool as no formatter");
    }

    /// Files dropped from this machine are uploaded into the server's folder.
    #[test]
    fn dropped_files_upload_to_the_server() {
        let here = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(here.path().join("assets/icons")).unwrap();
        std::fs::write(here.path().join("assets/icons/a.svg"), "<svg/>").unwrap();
        std::fs::write(here.path().join("logo.png"), [0u8, 1, 2, 255]).unwrap();
        let server = tempfile::tempdir().unwrap();
        let fs = connect();
        let got = crate::fileops::import_paths(&fs, &[here.path().join("assets"), here.path().join("logo.png")], server.path(), &|_, _| {}).unwrap();
        assert_eq!(got.files, 2);
        assert_eq!(std::fs::read(server.path().join("logo.png")).unwrap(), [0u8, 1, 2, 255], "bytes as they were");
        assert_eq!(std::fs::read_to_string(server.path().join("assets/icons/a.svg")).unwrap(), "<svg/>");
    }

    /// The tree and the editor's buffers work on a server's folder as on a local one.
    #[test]
    fn tree_and_buffers_over_the_connection() {
        use crate::buffers::BufferStore;
        use crate::pfs::Fs;
        use crate::tree::TreeModel;
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join(".gitignore"), "dist/\n").unwrap();
        std::fs::create_dir_all(root.join("dist")).unwrap();
        std::fs::write(root.join("src/main.rs"), "fn main() {}\r\n").unwrap();
        let fs: Fs = Arc::new(connect());

        let mut tree = TreeModel::new(fs.clone(), &root, false);
        let names: Vec<String> = tree.rows().iter().map(|r| r.entry.name.clone()).collect();
        assert_eq!(names, vec!["src", ".gitignore"], "dist is ignored");
        tree.expand(&root.join("src"));
        assert!(tree.rows().iter().any(|r| r.entry.name == "main.rs"));

        let mut bufs = BufferStore::new(fs.clone(), &root);
        let id = bufs.open(&root.join("src/main.rs")).unwrap();
        let b = bufs.by_id(id).unwrap();
        assert_eq!(b.text.text(), "fn main() {}\n");
        bufs.by_id_mut(id).unwrap().text.set_text("fn main() { todo!() }\n");
        bufs.save(id, false).unwrap();
        assert_eq!(std::fs::read_to_string(root.join("src/main.rs")).unwrap(), "fn main() { todo!() }\r\n", "line endings kept");

        // Changed on the server: a clean buffer takes it.
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(root.join("src/main.rs"), "fn main() { 1 }\r\n").unwrap();
        assert_eq!(bufs.handle_disk_change(&root.join("src/main.rs")), crate::buffers::DiskChange::Reloaded);

        let made = crate::fileops::create_file(fs.as_ref(), &root.join("src"), "lib.rs").unwrap();
        assert!(made.is_file());
        tree.on_fs_changes(std::slice::from_ref(&made));
        assert!(tree.rows().iter().any(|r| r.entry.name == "lib.rs"));
    }

    #[test]
    fn many_threads_share_one_connection() {
        let d = tempfile::tempdir().unwrap();
        let fs = Arc::new(connect());
        let hs: Vec<_> = (0..16)
            .map(|i| {
                let fs = Arc::clone(&fs);
                let p = d.path().join(format!("f{i}"));
                std::thread::spawn(move || {
                    fs.write(&p, format!("{i}").as_bytes()).unwrap();
                    assert_eq!(fs.read_to_string(&p).unwrap(), format!("{i}"));
                })
            })
            .collect();
        for h in hs {
            h.join().unwrap();
        }
    }

    /// A writer the test can cut: the helper then sees its input end, and stops.
    struct Cuttable(Arc<Mutex<Option<io::PipeWriter>>>);

    impl Write for Cuttable {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            match self.0.lock().unwrap().as_mut() {
                Some(w) => w.write(buf),
                None => Err(io::ErrorKind::BrokenPipe.into()),
            }
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_reconnect_carries_on_for_everyone_holding_the_project() {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().join("a.txt");
        std::fs::write(&a, "one").unwrap();
        let (to_server_r, to_server_w) = io::pipe().unwrap();
        let (from_server_r, from_server_w) = io::pipe().unwrap();
        std::thread::spawn(move || server::serve(BufReader::new(to_server_r), from_server_w, "test"));
        let cut = Arc::new(Mutex::new(Some(to_server_w)));
        // As the app keeps it: the RemoteFs, and the project's files (the same) everywhere.
        let remote = Arc::new(RemoteFs::new("box", Conn::new(from_server_r, Cuttable(cut.clone()))).unwrap());
        let held: crate::pfs::Fs = remote.clone();
        assert_eq!(held.read(&a).unwrap(), b"one");

        // The network goes: calls fail at once, nothing hangs.
        cut.lock().unwrap().take();
        for _ in 0..50 {
            if !held.connected() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!held.connected());
        assert!(held.read(&a).is_err());

        // Connected again: the same project (every holder of it) works on the new connection.
        let fresh = connect();
        remote.adopt(&fresh);
        drop(fresh);
        assert!(held.connected());
        held.write(&a, b"two").unwrap();
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "two");
    }

    #[test]
    fn a_closed_connection_fails_fast() {
        let (r, _w_dropped) = io::pipe().unwrap();
        let (_r2, w) = io::pipe().unwrap();
        drop(_w_dropped);
        let conn = Conn::new(r, w);
        std::thread::sleep(Duration::from_millis(50));
        assert!(!conn.is_alive());
        assert_eq!(conn.call(Req::Hello).unwrap_err().kind(), io::ErrorKind::BrokenPipe);
    }
}

#[cfg(test)]
mod round_trips {
    use super::*;
    use crate::pfs::Fs;

    /// Round trips each everyday action makes on a server (each costs the link's latency).
    #[test]
    #[ignore]
    fn count() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        for dir in ["src/a/b", "src/c", "web/components", "docs"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        for f in ["src/main.rs", "src/a/x.rs", "src/a/b/y.rs", "src/c/z.rs", "web/components/App.tsx", "web/package.json", "docs/README.md", "Cargo.toml", "README.md"] {
            std::fs::write(root.join(f), "x\n").unwrap();
        }
        std::fs::write(root.join(".gitignore"), "target/\n").unwrap();
        std::fs::write(root.join("web/.gitignore"), "dist/\n").unwrap();
        let (to_r, to_w) = io::pipe().unwrap();
        let (from_r, from_w) = io::pipe().unwrap();
        std::thread::spawn(move || crate::remote::server::serve(std::io::BufReader::new(to_r), from_w, "t"));
        let remote = Arc::new(RemoteFs::new("box", Conn::new(from_r, to_w)).unwrap());
        let fs: Fs = remote.clone();
        let n = || remote.conn().requests();
        let mut last = n();
        let mut step = |what: &str| {
            let now = n();
            println!("{what:<34} {:>3} round trips", now - last);
            last = now;
        };
        let mut tree = crate::tree::TreeModel::new(fs.clone(), &root, false);
        step("tree: first listing");
        tree.expand(&root.join("src"));
        step("tree: expand src");
        tree.expand(&root.join("src/a"));
        step("tree: expand src/a");
        let mut bufs = crate::buffers::BufferStore::new(fs.clone(), &root);
        step("buffers: new");
        let id = bufs.open(&root.join("src/main.rs")).unwrap();
        step("open a file");
        bufs.by_id_mut(id).unwrap().text.set_text("y\n");
        bufs.save(id, false).unwrap();
        step("save it");
        tree.on_fs_changes(&[root.join("src/main.rs")]);
        step("a change event (1 file)");
        let _ = crate::git::GitRepo::discover(&fs, &root);
        step("git: find the repository");
        let _ = crate::ai::detect_services(&fs, &root);
        step("AI pane: detect dev servers");
    }
}
