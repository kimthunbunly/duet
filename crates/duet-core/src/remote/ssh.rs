//! Connecting to a server: the system's `ssh` (so `~/.ssh/config`, keys, the agent and
//! ProxyJump all apply), one shared connection per host (ControlMaster), and the `duet-remote`
//! helper copied to `~/.duet/bin` on the server the first time.

use super::client::{Conn, RemoteFs};
use sha2::{Digest, Sha256};
use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The only server Duet has a helper for so far.
pub const SUPPORTED: &str = "Linux x86_64";

/// The helper's file name in Duet's folder or app bundle.
pub const HELPER_FILE: &str = "duet-remote-linux-x64";

/// Environment variable naming a helper binary to use instead (development builds).
pub const HELPER_ENV: &str = "DUET_REMOTE_HELPER";

/// What `connect` is doing, for the dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Connecting,
    Uploading,
    Starting,
}

impl Step {
    pub fn label(self) -> &'static str {
        match self {
            Step::Connecting => "Connecting…",
            Step::Uploading => "Copying the Duet helper to the server…",
            Step::Starting => "Starting the Duet helper…",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectError {
    /// ssh failed: what it said.
    Ssh(String),
    /// The server isn't one Duet has a helper for.
    Unsupported(String),
    /// This Duet has no helper to copy.
    NoHelper,
    /// The helper was copied but doesn't run, or doesn't answer.
    Helper(String),
}

impl fmt::Display for ConnectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConnectError::Ssh(msg) => {
                write!(f, "{msg}")?;
                if msg.contains("Permission denied") || msg.contains("passphrase") || msg.contains("Host key verification failed") {
                    write!(
                        f,
                        "\n\nDuet signs in with your SSH keys and agent, without prompts. Run `ssh <host>` once in a terminal to accept the host key, and add your key to the agent (`ssh-add`)."
                    )?;
                }
                Ok(())
            }
            ConnectError::Unsupported(what) => write!(f, "The server is {what}: Duet can open projects on {SUPPORTED} servers for now."),
            ConnectError::NoHelper => write!(
                f,
                "This copy of Duet has no server helper ({HELPER_FILE}). Build it with scripts/build-remote.sh, or set {HELPER_ENV} to its path."
            ),
            ConnectError::Helper(msg) => write!(f, "The Duet helper doesn't run on the server: {msg}"),
        }
    }
}

/// Where the shared connections' sockets live. Kept short: a socket path is limited to about
/// 100 characters.
fn control_dir() -> PathBuf {
    crate::state::state_dir().join("ssh")
}

/// The options every ssh Duet runs gets.
pub fn base_args() -> Vec<String> {
    let dir = control_dir();
    let _ = std::fs::create_dir_all(&dir);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    [
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=15",
        "-o",
        "ServerAliveInterval=15",
        "-o",
        "ServerAliveCountMax=4",
        "-o",
        "ControlMaster=auto",
        "-o",
        "ControlPersist=600",
    ]
    .iter()
    .map(|s| s.to_string())
    .chain(["-o".into(), format!("ControlPath={}/%C", dir.display())])
    .collect()
}

/// `ssh <host> sh -c '<script>'`: the script runs under sh whatever the login shell is. It must
/// not contain single quotes.
pub fn ssh_sh(host: &str, script: &str) -> Command {
    debug_assert!(!script.contains('\''));
    let mut cmd = Command::new("ssh");
    cmd.args(base_args()).arg("-T").arg("--").arg(host).arg(format!("sh -c '{script}'"));
    cmd
}

/// The helper to copy, from (in order) `DUET_REMOTE_HELPER`, beside Duet's executable, the
/// app bundle's Resources, or a cargo build's musl target folder.
pub fn local_helper() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os(HELPER_ENV).map(PathBuf::from) {
        return p.is_file().then_some(p);
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let candidates = [
        dir.join(HELPER_FILE),
        dir.join("../Resources").join(HELPER_FILE),
        // target/{debug,release}/duet → target/x86_64-unknown-linux-musl/release/duet-remote
        dir.join("../x86_64-unknown-linux-musl/release/duet-remote"),
    ];
    candidates.into_iter().find(|p| p.is_file())
}

/// The name the helper gets on the server: its content's hash, so a changed helper is copied
/// again and an unchanged one never is.
pub fn helper_name(bytes: &[u8]) -> String {
    let hash = Sha256::digest(bytes);
    let hex: String = hash.iter().take(6).map(|b| format!("{b:02x}")).collect();
    format!("duet-remote-{hex}")
}

fn ssh_error(stderr: &[u8], fallback: &str) -> ConnectError {
    let text = String::from_utf8_lossy(stderr);
    // ssh's own complaint is its last line; banners and warnings come before it.
    let line = text.lines().rev().map(str::trim).find(|l| !l.is_empty()).unwrap_or(fallback);
    ConnectError::Ssh(line.to_string())
}

/// Connect to `host` (an alias from ~/.ssh/config, or `[user@]host`), making sure the helper is
/// on the server, and greet it. Slow (seconds): call it from a worker thread.
pub fn connect(host: &str, progress: &dyn Fn(Step)) -> Result<RemoteFs, ConnectError> {
    if host.starts_with('-') || host.contains(char::is_whitespace) || host.is_empty() {
        return Err(ConnectError::Ssh(format!("\"{host}\" isn't a host name")));
    }
    let helper = local_helper().ok_or(ConnectError::NoHelper)?;
    let bytes = std::fs::read(&helper).map_err(|e| ConnectError::Helper(format!("{}: {e}", helper.display())))?;
    let name = helper_name(&bytes);
    let bin = format!("\"$HOME/.duet/bin/{name}\"");

    progress(Step::Connecting);
    let probe = format!("uname -sm; if [ -x {bin} ]; then echo have; else echo missing; fi");
    let out = ssh_sh(host, &probe).stdin(Stdio::null()).output().map_err(|e| ConnectError::Ssh(format!("Can't run ssh: {e}")))?;
    if !out.status.success() {
        return Err(ssh_error(&out.stderr, "ssh failed"));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let system = lines.next().unwrap_or("").to_string();
    if system != SUPPORTED {
        return Err(ConnectError::Unsupported(if system.is_empty() { "unknown".into() } else { system }));
    }
    let have = lines.next() == Some("have");

    if !have {
        progress(Step::Uploading);
        let part = format!("\"$HOME/.duet/bin/{name}.part\"");
        let script = format!("set -e; mkdir -p \"$HOME/.duet/bin\"; cat > {part}; chmod 755 {part}; mv -f {part} {bin}");
        let mut child = ssh_sh(host, &script)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| ConnectError::Ssh(format!("Can't run ssh: {e}")))?;
        let mut stdin = child.stdin.take().expect("piped");
        let writer = std::thread::spawn(move || stdin.write_all(&bytes));
        let out = child.wait_with_output().map_err(|e| ConnectError::Ssh(e.to_string()))?;
        let wrote = writer.join().map(|r| r.is_ok()).unwrap_or(false);
        if !out.status.success() || !wrote {
            return Err(ssh_error(&out.stderr, "copying the helper failed"));
        }
    }

    progress(Step::Starting);
    let child = ssh_sh(host, &format!("exec {bin} --stdio"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| ConnectError::Ssh(format!("Can't run ssh: {e}")))?;
    let conn = Conn::spawn(child).map_err(|e| ConnectError::Helper(e.to_string()))?;
    let stderr = conn.stderr_handle();
    RemoteFs::new(host, conn).map_err(|e| {
        // The helper (or ssh) said why on stderr before it went.
        std::thread::sleep(std::time::Duration::from_millis(150));
        let said = stderr.lock().unwrap().clone();
        match said.lines().rev().map(str::trim).find(|l| !l.is_empty()) {
            Some(line) => ConnectError::Helper(line.to_string()),
            None => ConnectError::Helper(e.to_string()),
        }
    })
}

/// A folder path typed by the user, against the server's home ("~/x" and relative paths).
pub fn resolve_remote_path(typed: &str, home: Option<&Path>) -> PathBuf {
    let typed = typed.trim();
    match (typed.strip_prefix('~'), home) {
        (Some(rest), Some(h)) => h.join(rest.trim_start_matches('/')),
        _ if Path::new(typed).is_absolute() => PathBuf::from(typed),
        (_, Some(h)) => h.join(typed),
        (_, None) => PathBuf::from("/").join(typed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helper_name_follows_content() {
        assert_eq!(helper_name(b"a"), helper_name(b"a"));
        assert_ne!(helper_name(b"a"), helper_name(b"b"));
        assert!(helper_name(b"a").starts_with("duet-remote-") && helper_name(b"a").len() == "duet-remote-".len() + 12);
    }

    #[test]
    fn bad_host_names_are_refused_before_ssh() {
        assert!(matches!(connect("-oProxyCommand=x", &|_| {}), Err(ConnectError::Ssh(_))));
        assert!(matches!(connect("a b", &|_| {}), Err(ConnectError::Ssh(_))));
    }

    #[test]
    fn typed_paths() {
        let home = Path::new("/home/me");
        assert_eq!(resolve_remote_path("~", Some(home)), PathBuf::from("/home/me"));
        assert_eq!(resolve_remote_path("~/src/app", Some(home)), PathBuf::from("/home/me/src/app"));
        assert_eq!(resolve_remote_path("/srv/app", Some(home)), PathBuf::from("/srv/app"));
        assert_eq!(resolve_remote_path("src", Some(home)), PathBuf::from("/home/me/src"));
    }

    #[test]
    fn auth_errors_say_what_to_do() {
        let e = ssh_error(b"Warning: banner\nme@box: Permission denied (publickey).\n", "x");
        assert!(e.to_string().contains("ssh-add"));
    }
}
