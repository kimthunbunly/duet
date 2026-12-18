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
                if msg.contains("Permission denied") {
                    write!(
                        f,
                        "\n\nThe server refused every key ssh offered. Check the host's User and IdentityFile in ~/.ssh/config: `ssh -v <host>` in a terminal shows which keys are tried."
                    )?;
                } else if msg.contains("Host key verification failed") {
                    write!(f, "\n\nThe server's host key wasn't accepted. If it changed on purpose, remove the old one with `ssh-keygen -R <host>`.")?;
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
pub fn control_dir() -> PathBuf {
    let dir = crate::state::state_dir().join("ssh");
    // ssh's %C is 40 characters, and askpass sockets are about as long.
    if dir.as_os_str().len() + 48 <= 100 {
        return dir;
    }
    #[cfg(unix)]
    {
        // SAFETY: getuid has no preconditions and can't fail.
        let uid = unsafe { libc_getuid() };
        PathBuf::from(format!("/tmp/duet-{uid}"))
    }
    #[cfg(not(unix))]
    dir
}

#[cfg(unix)]
unsafe extern "C" {
    #[link_name = "getuid"]
    fn libc_getuid() -> u32;
}

/// Environment variable naming an ssh config file to use instead of `~/.ssh/config` (tests).
pub const CONFIG_ENV: &str = "DUET_SSH_CONFIG";

/// The options every ssh Duet runs gets: no prompts (`BatchMode`), unless `interactive`, when
/// ssh may ask through [`super::askpass`].
pub fn ssh_args(interactive: bool) -> Vec<String> {
    let dir = private_dir();
    let mut args: Vec<String> = vec![];
    if let Some(cfg) = std::env::var_os(CONFIG_ENV) {
        args.push("-F".into());
        args.push(cfg.to_string_lossy().into_owned());
    }
    args.push("-o".into());
    args.push(if interactive { "BatchMode=no" } else { "BatchMode=yes" }.into());
    for a in ["-o", "ConnectTimeout=15", "-o", "ServerAliveInterval=15", "-o", "ServerAliveCountMax=4"] {
        args.push(a.into());
    }
    // One shared connection per host, in a folder only this user can reach; without one, each
    // ssh signs in on its own.
    match dir {
        Ok(dir) => {
            for a in ["-o", "ControlMaster=auto", "-o", "ControlPersist=600", "-o"] {
                args.push(a.into());
            }
            args.push(format!("ControlPath={}/%C", dir.display()));
        }
        Err(_) => args.extend(["-o".into(), "ControlMaster=no".into()]),
    }
    args
}

/// [`control_dir`], created, and refused unless it is a real folder owned by this user that
/// nobody else can reach (it may be in the shared /tmp).
pub fn private_dir() -> std::io::Result<PathBuf> {
    let dir = control_dir();
    std::fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let m = std::fs::symlink_metadata(&dir)?;
        // SAFETY: getuid has no preconditions and can't fail.
        if !m.is_dir() || m.uid() != unsafe { libc_getuid() } {
            return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, format!("{} isn't a folder of yours", dir.display())));
        }
        if m.mode() & 0o077 != 0 {
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(dir)
}

pub fn base_args() -> Vec<String> {
    ssh_args(false)
}

/// `ssh <host> sh -c '<script>'`: the script runs under sh whatever the login shell is. It must
/// not contain single quotes.
pub fn ssh_sh(host: &str, script: &str) -> Command {
    ssh_sh_with(host, script, false)
}

fn ssh_sh_with(host: &str, script: &str, interactive: bool) -> Command {
    debug_assert!(!script.contains('\''));
    let mut cmd = Command::new("ssh");
    cmd.args(ssh_args(interactive)).arg("-T").arg("--").arg(host).arg(format!("sh -c '{script}'"));
    cmd
}

/// The helper to copy, from (in order) `DUET_REMOTE_HELPER`, beside Duet's executable, the
/// app bundle's Resources, or a cargo build's musl target folder.
pub fn local_helper() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os(HELPER_ENV).map(PathBuf::from) {
        return p.is_file().then_some(p);
    }
    let exe = std::env::current_exe().ok()?;
    // Started through a link (`~/.local/bin/duet` → Duet.app): look beside the real binary.
    let exe = exe.canonicalize().unwrap_or(exe);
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

/// How ssh's questions reach the user: `exe` is run by ssh as its askpass program (Duet itself,
/// which hands the question to `ask`; see [`super::askpass`]).
pub struct Prompter<'a> {
    pub exe: PathBuf,
    pub ask: super::askpass::Asker<'a>,
}

/// Connect to `host` (an alias from ~/.ssh/config, or `[user@]host`), making sure the helper is
/// on the server, and greet it. Slow (seconds): call it from a worker thread. With a
/// `prompter`, the first ssh may ask for a passphrase, a password or a host key confirmation;
/// without one it signs in with keys and the agent only.
pub fn connect(host: &str, progress: &dyn Fn(Step), prompter: Option<&Prompter>) -> Result<RemoteFs, ConnectError> {
    if host.starts_with('-') || host.contains(char::is_whitespace) || host.is_empty() {
        return Err(ConnectError::Ssh(format!("\"{host}\" isn't a host name")));
    }
    let helper = local_helper().ok_or(ConnectError::NoHelper)?;
    let bytes = std::fs::read(&helper).map_err(|e| ConnectError::Helper(format!("{}: {e}", helper.display())))?;
    let name = helper_name(&bytes);
    let bin = format!("\"$HOME/.duet/bin/{name}\"");

    progress(Step::Connecting);
    let probe = format!("uname -sm; if [ -x {bin} ]; then echo have; else echo missing; fi");
    let out = probe_output(host, &probe, prompter)?;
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

/// The first ssh of a connection: it signs in (asking through the prompter when there is one)
/// and leaves the shared connection open for the others.
fn probe_output(host: &str, probe: &str, prompter: Option<&Prompter>) -> Result<std::process::Output, ConnectError> {
    let fail = |e: std::io::Error| ConnectError::Ssh(format!("Can't run ssh: {e}"));
    let Some(p) = prompter else {
        return ssh_sh(host, probe).stdin(Stdio::null()).output().map_err(fail);
    };
    let server = super::askpass::AskServer::new().map_err(|e| ConnectError::Ssh(format!("Can't ask for a passphrase: {e}")))?;
    let mut cmd = ssh_sh_with(host, probe, true);
    cmd.stdin(Stdio::null()).envs(server.env(&p.exe));
    std::thread::scope(|s| {
        s.spawn(|| server.serve(p.ask));
        let out = cmd.output();
        server.stop();
        out
    })
    .map_err(fail)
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
        assert!(matches!(connect("-oProxyCommand=x", &|_| {}, None), Err(ConnectError::Ssh(_))));
        assert!(matches!(connect("a b", &|_| {}, None), Err(ConnectError::Ssh(_))));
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
        assert!(e.to_string().contains("IdentityFile"));
    }
}
