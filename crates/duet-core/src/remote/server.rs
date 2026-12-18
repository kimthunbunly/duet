//! The helper's side: answers requests from a reader with this machine's files. `duet-remote`
//! runs [`serve`] over its stdin and stdout; tests run it over a pipe.

use super::proto::{self, Event, Hello, Req, Request, Response, WireEntry, WireMeta, WireWalk};
use crate::pfs::{LocalFs, ProjectFs};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

type Out = Arc<Mutex<Box<dyn Write + Send>>>;

/// Most folders one watch takes on: past this, deeper folders aren't watched (Linux limits
/// how many a user may watch).
const MAX_WATCHED_DIRS: usize = 20_000;

/// What requests share: the output (watch events are written on their own) and the watches.
/// Answers [`Req::Ext`] requests by name; `None`: not one it knows.
pub type Ext = Arc<dyn Fn(&str, Value) -> Option<io::Result<Value>> + Send + Sync>;

struct Server {
    version: String,
    ext: Option<Ext>,
    out: Out,
    watches: Mutex<HashMap<u64, ServerWatch>>,
    next_watch: AtomicU64,
}

/// PATH as the user's login shell sets it (nvm, npm, bun): ssh started this helper with the
/// system's. Asked once, the first time a tool needs it.
pub fn login_path() -> Option<&'static String> {
    static PATH: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    PATH.get_or_init(|| {
        let script = format!("{}printf '%s' \"$PATH\"", super::pty::LOGIN_PATH);
        let mut spec = crate::pfs::RunSpec::new("sh", &["-c", &script], Path::new("/"));
        spec.timeout_ms = Some(15_000);
        let out = crate::pfs::run_local(&spec).ok().filter(|o| o.ok())?;
        let path = out.stdout.trim().to_string();
        (!path.is_empty()).then_some(path)
    })
    .as_ref()
}

fn send_line(out: &Out, text: &str) {
    let mut o = out.lock().unwrap();
    let _ = writeln!(o, "{text}");
    let _ = o.flush();
}

/// A watch: inotify on each folder the tree would show (not .git, node_modules or what
/// .gitignore hides), with new folders added as they appear. Changes are sent in batches.
struct ServerWatch {
    stop: Arc<AtomicBool>,
}

impl Drop for ServerWatch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// The folders to watch under `dir`, as the tree lists them.
fn watch_dirs(dir: &Path, limit: usize) -> Vec<PathBuf> {
    let walker = ignore::WalkBuilder::new(dir)
        .hidden(false)
        .git_ignore(true)
        .git_global(false)
        .git_exclude(false)
        .require_git(false)
        .parents(true)
        .filter_entry(|e| !crate::files::is_hard_excluded(&e.file_name().to_string_lossy()))
        .build();
    walker.filter_map(Result::ok).filter(|e| e.file_type().is_some_and(|t| t.is_dir())).map(|e| e.into_path()).take(limit).collect()
}

fn start_watch(root: PathBuf, id: u64, out: Out) -> io::Result<ServerWatch> {
    use notify::{RecursiveMode, Watcher};
    let pending: Arc<Mutex<BTreeSet<PathBuf>>> = Arc::default();
    let new_dirs: Arc<Mutex<Vec<PathBuf>>> = Arc::default();
    let (p, nd) = (Arc::clone(&pending), Arc::clone(&new_dirs));
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        let Ok(ev) = res else { return };
        if matches!(ev.kind, notify::EventKind::Access(_)) {
            return;
        }
        let created = matches!(ev.kind, notify::EventKind::Create(_));
        let mut set = p.lock().unwrap();
        for path in ev.paths.into_iter().filter(|p| !crate::pfs::is_churn(p)) {
            if created && path.is_dir() {
                nd.lock().unwrap().push(path.clone());
            }
            set.insert(path);
        }
    })
    .map_err(io::Error::other)?;
    let mut watched: HashSet<PathBuf> = HashSet::new();
    for d in watch_dirs(&root, MAX_WATCHED_DIRS) {
        if watcher.watch(&d, RecursiveMode::NonRecursive).is_ok() {
            watched.insert(d);
        }
    }
    if watched.is_empty() {
        return Err(io::Error::new(io::ErrorKind::NotFound, format!("can't watch {}", root.display())));
    }
    let stop = Arc::new(AtomicBool::new(false));
    let st = Arc::clone(&stop);
    std::thread::spawn(move || {
        while !st.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(100));
            // Folders made since: watch them (and what's inside, made before the watch began).
            let made: Vec<PathBuf> = std::mem::take(&mut *new_dirs.lock().unwrap());
            for dir in made {
                let room = MAX_WATCHED_DIRS.saturating_sub(watched.len());
                for d in watch_dirs(&dir, room) {
                    if !watched.contains(&d) && watcher.watch(&d, RecursiveMode::NonRecursive).is_ok() {
                        // Anything already inside was missed by the watch: report it.
                        if let Ok(rd) = std::fs::read_dir(&d) {
                            pending.lock().unwrap().extend(rd.filter_map(Result::ok).map(|e| e.path()));
                        }
                        watched.insert(d);
                    }
                }
            }
            watched.retain(|d| d.exists());
            let paths: Vec<PathBuf> = std::mem::take(&mut *pending.lock().unwrap()).into_iter().collect();
            if !paths.is_empty()
                && let Ok(text) = serde_json::to_string(&Event { event: "changed".into(), watch: id, paths })
            {
                send_line(&out, &text);
            }
        }
        drop(watcher);
    });
    Ok(ServerWatch { stop })
}

impl Server {
    /// Answer one request.
    fn handle(&self, req: Req) -> io::Result<Value> {
        let fs = LocalFs;
        let to_json = |v: serde_json::Result<Value>| v.map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e));
        Ok(match req {
            Req::Hello => to_json(serde_json::to_value(Hello {
                protocol: proto::PROTOCOL,
                version: self.version.clone(),
                os: std::env::consts::OS.into(),
                arch: std::env::consts::ARCH.into(),
                home: fs.home_dir(),
            }))?,
            Req::Read { path } => json!(proto::encode_bytes(&fs.read(&path)?)),
            Req::Write { path, data } => {
                fs.write(&path, &proto::decode_bytes(&data)?)?;
                Value::Null
            }
            Req::ReadMeta { path } => {
                let (bytes, meta) = fs.read_with_meta(&path)?;
                json!({ "data": proto::encode_bytes(&bytes), "meta": to_json(serde_json::to_value(WireMeta::from(meta)))? })
            }
            Req::Save { path, data } => to_json(serde_json::to_value(WireMeta::from(fs.save(&path, &proto::decode_bytes(&data)?)?)))?,
            Req::Stat { path } => to_json(serde_json::to_value(WireMeta::from(fs.stat(&path)?)))?,
            Req::Lstat { path } => to_json(serde_json::to_value(WireMeta::from(fs.lstat(&path)?)))?,
            Req::ReadDir { path } => {
                let entries: Vec<WireEntry> = fs
                    .read_dir(&path)?
                    .into_iter()
                    .map(|e| WireEntry { name: e.name, is_dir: e.is_dir, is_file: e.is_file, is_symlink: e.is_symlink })
                    .collect();
                to_json(serde_json::to_value(entries))?
            }
            Req::CreateDirAll { path } => {
                fs.create_dir_all(&path)?;
                Value::Null
            }
            Req::CreateNew { path } => {
                fs.create_new(&path)?;
                Value::Null
            }
            Req::Rename { from, to } => {
                fs.rename(&from, &to)?;
                Value::Null
            }
            Req::RemoveFile { path } => {
                fs.remove_file(&path)?;
                Value::Null
            }
            Req::RemoveDirAll { path } => {
                fs.remove_dir_all(&path)?;
                Value::Null
            }
            Req::Walk { root, limit } => {
                let w = fs.walk_files(&root, limit);
                to_json(serde_json::to_value(WireWalk { files: w.files, truncated: w.truncated }))?
            }
            Req::Watch { root } => {
                let id = self.next_watch.fetch_add(1, Ordering::Relaxed);
                let w = start_watch(root, id, Arc::clone(&self.out))?;
                self.watches.lock().unwrap().insert(id, w);
                json!(id)
            }
            Req::Unwatch { watch } => {
                self.watches.lock().unwrap().remove(&watch);
                Value::Null
            }
            Req::Run { mut spec } => {
                if spec.login_path
                    && let Some(path) = login_path()
                {
                    spec.env.push(("PATH".into(), path.clone()));
                }
                to_json(serde_json::to_value(fs.run(&spec)?))?
            }
            Req::Ext { name, args } => match self.ext.as_ref().and_then(|ext| ext(&name, args)) {
                Some(r) => r?,
                None => return Err(io::Error::new(io::ErrorKind::Unsupported, format!("this helper doesn't know \"{name}\""))),
            },
            Req::ChooseFormatters { path, root, setting, lsp } => to_json(serde_json::to_value(fs.choose_formatters(&path, &root, setting, lsp)))?,
            Req::ScanRepos { root, depth, submodules } => to_json(serde_json::to_value(fs.scan_repos(&root, depth, submodules)))?,
            Req::Search { root, opts } => {
                let never = std::sync::atomic::AtomicBool::new(false);
                let r = fs.search(&root, &opts, &never).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
                to_json(serde_json::to_value(r))?
            }
        })
    }
}

/// Answer one request, as a helper with no watches would (tests, tools).
pub fn handle(req: Req, version: &str) -> io::Result<Value> {
    let out: Out = Arc::new(Mutex::new(Box::new(io::sink())));
    Server { version: version.into(), ext: None, out, watches: Mutex::default(), next_watch: AtomicU64::new(1) }.handle(req)
}

/// Read requests until the input ends, answering each on its own thread (a walk doesn't hold up
/// a read). Returns when the input closes; its watches stop then.
pub fn serve(input: impl BufRead, output: impl Write + Send + 'static, version: &str) {
    serve_with(input, output, version, None)
}

/// [`serve`], with `ext` answering [`Req::Ext`] requests.
pub fn serve_with(input: impl BufRead, output: impl Write + Send + 'static, version: &str, ext: Option<Ext>) {
    let out: Out = Arc::new(Mutex::new(Box::new(output)));
    let server = Arc::new(Server { version: version.into(), ext, out: Arc::clone(&out), watches: Mutex::default(), next_watch: AtomicU64::new(1) });
    let mut workers = vec![];
    for line in input.lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let server = Arc::clone(&server);
        workers.push(std::thread::spawn(move || {
            let resp = match serde_json::from_str::<Request>(&line) {
                Ok(r) => match server.handle(r.req) {
                    Ok(v) => Response { id: r.id, ok: Some(v), err: None },
                    Err(e) => Response { id: r.id, ok: None, err: Some(proto::error_to_wire(&e)) },
                },
                Err(e) => {
                    // An id we can still read gets the error; otherwise the line is dropped.
                    let id = serde_json::from_str::<Value>(&line).ok().and_then(|v| v.get("id")?.as_u64()).unwrap_or(0);
                    Response { id, ok: None, err: Some(proto::WireError { kind: "invalid_input".into(), msg: format!("bad request: {e}") }) }
                }
            };
            if let Ok(text) = serde_json::to_string(&resp) {
                send_line(&server.out, &text);
            }
        }));
        workers.retain(|w| !w.is_finished());
    }
    for w in workers {
        let _ = w.join();
    }
    server.watches.lock().unwrap().clear();
}
