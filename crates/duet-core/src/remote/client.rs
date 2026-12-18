//! Duet's side of a connection to `duet-remote`, and the [`RemoteFs`] built on it.

use super::proto::{self, Hello, Req, Request, Response, WireEntry, WireMeta, WireWalk};
use crate::pfs::{Entry, Meta, ProjectFs, WalkResult};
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

/// How long one request may take before Duet gives up on it (a walk of a big tree included).
const TIMEOUT: Duration = Duration::from_secs(60);

/// A live connection: requests go out on `writer`, a reader thread hands each answer to whoever
/// asked. Usable from any thread.
pub struct Conn {
    writer: Mutex<Box<dyn Write + Send>>,
    pending: Arc<Mutex<HashMap<u64, Sender<Reply>>>>,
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
        let alive = Arc::new(AtomicBool::new(true));
        {
            let pending = Arc::clone(&pending);
            let alive = Arc::clone(&alive);
            std::thread::spawn(move || {
                for line in BufReader::new(reader).lines() {
                    let Ok(line) = line else { break };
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
    pub fn call(&self, req: Req) -> io::Result<Value> {
        if !self.is_alive() {
            return Err(lost());
        }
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
    conn: Conn,
    hello: Hello,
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
        Ok(Self { host: host.into(), conn, hello })
    }

    pub fn hello(&self) -> &Hello {
        &self.hello
    }

    pub fn conn(&self) -> &Conn {
        &self.conn
    }

    fn unit(&self, req: Req) -> io::Result<()> {
        self.conn.call(req).map(|_| ())
    }
}

impl ProjectFs for RemoteFs {
    fn host(&self) -> Option<&str> {
        Some(&self.host)
    }

    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        let data: String = self.conn.call_as(Req::Read { path: path.into() })?;
        proto::decode_bytes(&data)
    }

    fn write(&self, path: &Path, data: &[u8]) -> io::Result<()> {
        self.unit(Req::Write { path: path.into(), data: proto::encode_bytes(data) })
    }

    fn stat(&self, path: &Path) -> io::Result<Meta> {
        self.conn.call_as::<WireMeta>(Req::Stat { path: path.into() }).map(Into::into)
    }

    fn lstat(&self, path: &Path) -> io::Result<Meta> {
        self.conn.call_as::<WireMeta>(Req::Lstat { path: path.into() }).map(Into::into)
    }

    fn read_dir(&self, path: &Path) -> io::Result<Vec<Entry>> {
        let es: Vec<WireEntry> = self.conn.call_as(Req::ReadDir { path: path.into() })?;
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
        let w: WireWalk = self.conn.call_as(Req::Walk { root: root.into(), limit }).unwrap_or_default();
        WalkResult { files: w.files, truncated: w.truncated }
    }

    fn home_dir(&self) -> Option<PathBuf> {
        self.hello.home.clone()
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
