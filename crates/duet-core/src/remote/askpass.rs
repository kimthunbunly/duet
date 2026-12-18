//! ssh's questions (a key's passphrase, a password, "accept this host key?") asked in Duet's own
//! dialog. Without a terminal, OpenSSH runs the program named by `SSH_ASKPASS` with the question
//! as its argument and reads the answer from its stdout. Duet names its own executable: started
//! that way (with `DUET_ASKPASS_SOCK` set), it hands the question to the Duet window over a
//! private Unix socket, waits for the answer, prints it and exits.
//!
//! Nothing is stored: each answer goes to ssh and is forgotten. Only the connection's first ssh
//! asks; the others reuse its shared connection.

use std::io::{self, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

/// Set in the environment of the askpass process: the socket to ask through.
pub const SOCK_ENV: &str = "DUET_ASKPASS_SOCK";

/// A question from ssh, for the dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub text: String,
    /// A passphrase or password: typed hidden. Otherwise (a yes/no about a host key) shown.
    pub secret: bool,
}

impl Question {
    pub fn new(text: &str) -> Self {
        let lower = text.to_lowercase();
        let confirm = lower.contains("(yes/no") || lower.contains("continue connecting");
        Question { text: text.trim().to_string(), secret: !confirm }
    }
}

/// Answers questions: `None` is Cancel.
pub type Asker<'a> = &'a (dyn Fn(Question) -> Option<String> + Sync);

/// When this process was started by ssh as its askpass program: ask the window and return the
/// exit code (call this first thing in `main` and exit with it). `None`: a normal start.
pub fn run_if_asked() -> Option<i32> {
    let sock = std::env::var_os(SOCK_ENV)?;
    let prompt = std::env::args().nth(1).unwrap_or_default();
    Some(match ask_over(Path::new(&sock), &prompt) {
        Ok(Some(answer)) => {
            let mut out = io::stdout();
            let _ = writeln!(out, "{answer}");
            let _ = out.flush();
            0
        }
        _ => 1,
    })
}

/// The askpass side: send the prompt, read "1<answer>" or "0" (cancelled).
pub fn ask_over(sock: &Path, prompt: &str) -> io::Result<Option<String>> {
    let mut s = UnixStream::connect(sock)?;
    s.write_all(prompt.as_bytes())?;
    s.shutdown(std::net::Shutdown::Write)?;
    let mut reply = String::new();
    s.read_to_string(&mut reply)?;
    Ok(reply.strip_prefix('1').map(str::to_string))
}

/// Duet's side: a socket answering questions with `ask` while it's alive. Give
/// [`AskServer::env`] to the ssh that may ask.
pub struct AskServer {
    path: PathBuf,
    stop: AtomicBool,
    listener: UnixListener,
}

impl AskServer {
    pub fn new() -> io::Result<Self> {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = super::ssh::private_dir()?;
        let path = dir.join(format!("a{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path)?;
        listener.set_nonblocking(true)?;
        Ok(Self { path, stop: AtomicBool::new(false), listener })
    }

    /// The environment ssh needs to ask through this server, using `exe` (Duet itself) as the
    /// askpass program.
    pub fn env(&self, exe: &Path) -> Vec<(String, String)> {
        vec![
            ("SSH_ASKPASS".into(), exe.display().to_string()),
            ("SSH_ASKPASS_REQUIRE".into(), "force".into()),
            // Older OpenSSH only uses askpass when DISPLAY is set.
            ("DISPLAY".into(), std::env::var("DISPLAY").unwrap_or_else(|_| ":0".into())),
            (SOCK_ENV.into(), self.path.display().to_string()),
        ]
    }

    /// Answer questions until [`AskServer::stop`]. Run it on a (scoped) thread.
    pub fn serve(&self, ask: Asker) {
        while !self.stop.load(Ordering::SeqCst) {
            match self.listener.accept() {
                Ok((mut s, _)) => {
                    let _ = s.set_nonblocking(false);
                    let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
                    let mut prompt = String::new();
                    if s.read_to_string(&mut prompt).is_err() {
                        continue;
                    }
                    let reply = match ask(Question::new(&prompt)) {
                        Some(a) => format!("1{a}"),
                        None => "0".into(),
                    };
                    let _ = s.write_all(reply.as_bytes());
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(30)),
                Err(_) => break,
            }
        }
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl Drop for AskServer {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn questions_are_secret_unless_yes_no() {
        assert!(Question::new("Enter passphrase for key '/Users/me/.ssh/id_rsa': ").secret);
        assert!(Question::new("me@box's password: ").secret);
        assert!(!Question::new("Are you sure you want to continue connecting (yes/no/[fingerprint])? ").secret);
    }

    #[test]
    fn a_question_goes_to_the_asker_and_back() {
        let server = AskServer::new().unwrap();
        let sock = PathBuf::from(&server.env(Path::new("/x")).iter().find(|(k, _)| k == SOCK_ENV).unwrap().1);
        let asked = std::sync::Mutex::new(vec![]);
        std::thread::scope(|s| {
            s.spawn(|| {
                server.serve(&|q| {
                    asked.lock().unwrap().push(q.text.clone());
                    if q.secret { Some("s3cret pass".into()) } else { None }
                })
            });
            assert_eq!(ask_over(&sock, "Enter passphrase for key 'k': ").unwrap(), Some("s3cret pass".into()));
            assert_eq!(ask_over(&sock, "Are you sure you want to continue connecting (yes/no)? ").unwrap(), None);
            server.stop();
        });
        assert_eq!(asked.lock().unwrap().len(), 2);
        assert_eq!(asked.lock().unwrap()[0], "Enter passphrase for key 'k':");
        let path = sock.clone();
        drop(server);
        assert!(!path.exists(), "the socket is removed");
    }
}
