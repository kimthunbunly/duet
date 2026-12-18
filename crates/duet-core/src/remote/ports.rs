//! A dev server on the server listens on the server's localhost: a link to it
//! (`http://localhost:5173/`) opens on this machine through a port forwarded over the shared
//! ssh connection (`ssh -O forward`), to the same port here when it's free.

use std::collections::HashMap;
use std::io;
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::Mutex;

/// A URL to the server's own machine: where the port is in it, and the port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalUrl {
    /// Byte range of the host and port (`localhost:5173`) in the URL.
    pub at: std::ops::Range<usize>,
    pub port: u16,
    /// Where the server connects to: the address the link names (`localhost` resolves there as
    /// it did for the dev server; 0.0.0.0 listens on 127.0.0.1 too).
    pub target: &'static str,
}

/// `url` points to the machine it's opened on (localhost, 127.0.0.1, 0.0.0.0, [::1]) with an
/// explicit port: a dev server. Other links open as they are.
pub fn local_url(url: &str) -> Option<LocalUrl> {
    let start = url.find("://")? + 3;
    let scheme = &url[..start - 3];
    if !matches!(scheme, "http" | "https" | "ws" | "wss") {
        return None;
    }
    let rest = &url[start..];
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    let (host, port) = authority.rsplit_once(':')?;
    let target = match host {
        "localhost" => "localhost",
        "127.0.0.1" | "0.0.0.0" => "127.0.0.1",
        "[::1]" => "[::1]",
        _ => return None,
    };
    let port: u16 = port.parse().ok().filter(|p| *p > 0)?;
    Some(LocalUrl { at: start..start + end, port, target })
}

/// A free port here: `want` when nothing listens on it, else any.
fn free_port(want: u16) -> io::Result<u16> {
    if TcpListener::bind(("127.0.0.1", want)).is_ok() {
        return Ok(want);
    }
    Ok(TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port())
}

fn control(host: &str, op: &str, spec: &str) -> io::Result<()> {
    let out = Command::new("ssh")
        .args(super::ssh::base_args())
        .args(["-O", op, "-L", spec, "--", host])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()?;
    if out.status.success() {
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        Err(io::Error::other(err.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("ssh failed").to_string()))
    }
}

/// Ports forwarded to one host: (address, port) on the server → port here. Undone when dropped.
pub struct Forwards {
    host: String,
    ports: Mutex<HashMap<(&'static str, u16), u16>>,
}

impl Forwards {
    pub fn new(host: &str) -> Self {
        Self { host: host.to_string(), ports: Mutex::default() }
    }

    /// The port here that reaches `target:port` on the server, forwarding it the first time.
    pub fn forward(&self, target: &'static str, port: u16) -> io::Result<u16> {
        let mut ports = self.ports.lock().unwrap();
        if let Some(&here) = ports.get(&(target, port)) {
            return Ok(here);
        }
        let here = free_port(port)?;
        control(&self.host, "forward", &format!("127.0.0.1:{here}:{target}:{port}"))?;
        ports.insert((target, port), here);
        Ok(here)
    }

    /// `url` as it opens here: a server-local URL goes through a forwarded port; others are
    /// unchanged. Blocks on ssh for the first link to a port.
    pub fn open_here(&self, url: &str) -> io::Result<String> {
        let Some(l) = local_url(url) else { return Ok(url.to_string()) };
        let here = self.forward(l.target, l.port)?;
        Ok(format!("{}localhost:{here}{}", &url[..l.at.start], &url[l.at.end..]))
    }
}

impl Drop for Forwards {
    fn drop(&mut self) {
        for ((target, port), here) in self.ports.lock().unwrap().drain() {
            let _ = control(&self.host, "cancel", &format!("127.0.0.1:{here}:{target}:{port}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dev_server_links() {
        let l = local_url("http://localhost:5173/app?x=1").unwrap();
        assert_eq!(l.port, 5173);
        assert_eq!(&"http://localhost:5173/app?x=1"[l.at.clone()], "localhost:5173");
        assert_eq!(l.target, "localhost");
        assert_eq!(local_url("http://0.0.0.0:3000").unwrap().port, 3000);
        assert_eq!(local_url("http://0.0.0.0:3000").unwrap().target, "127.0.0.1");
        assert_eq!(local_url("http://[::1]:3000").unwrap().target, "[::1]");
        assert_eq!(local_url("https://127.0.0.1:8443#top").unwrap().port, 8443);
        assert_eq!(local_url("http://[::1]:8000/").unwrap().port, 8000);
        assert_eq!(local_url("http://localhost/"), None, "no port: left alone");
        assert_eq!(local_url("https://example.com:8080/"), None);
        assert_eq!(local_url("file://localhost:1/x"), None);
    }

    /// (That a free port is kept isn't checked: other tests may take it the moment it's freed.)
    #[test]
    fn a_busy_port_gets_another_one() {
        let taken = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let busy = taken.local_addr().unwrap().port();
        let other = free_port(busy).unwrap();
        assert_ne!(other, busy);
        assert!(TcpListener::bind(("127.0.0.1", other)).is_ok(), "and it's free");
    }
}
