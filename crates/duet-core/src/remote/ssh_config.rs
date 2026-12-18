//! The hosts in `~/.ssh/config`, for the Open Remote list. Only what the list shows is read
//! (alias, HostName, User, Port); `ssh` itself applies the whole file when Duet connects, so
//! keys, ProxyJump and the rest work without Duet knowing about them.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshHost {
    /// What `ssh` is given: the `Host` alias.
    pub alias: String,
    pub hostname: Option<String>,
    pub user: Option<String>,
    pub port: Option<u16>,
}

impl SshHost {
    /// "user@hostname:port", as much of it as the config gives, for a second line in the list.
    pub fn detail(&self) -> String {
        let mut s = String::new();
        if let Some(u) = &self.user {
            s.push_str(u);
            s.push('@');
        }
        s.push_str(self.hostname.as_deref().unwrap_or(&self.alias));
        if let Some(p) = self.port.filter(|p| *p != 22) {
            s.push_str(&format!(":{p}"));
        }
        s
    }
}

/// The hosts of the user's `~/.ssh/config` (and the files it includes), in file order.
pub fn user_hosts() -> Vec<SshHost> {
    let Some(ssh) = dirs::home_dir().map(|h| h.join(".ssh")) else { return vec![] };
    hosts_in(&ssh.join("config"), &ssh)
}

/// Hosts of one config file; `ssh_dir` is where relative `Include` paths start.
pub fn hosts_in(file: &Path, ssh_dir: &Path) -> Vec<SshHost> {
    let mut out = vec![];
    read_file(file, ssh_dir, &mut out, 0);
    out
}

fn read_file(file: &Path, ssh_dir: &Path, out: &mut Vec<SshHost>, depth: usize) {
    if depth > 8 {
        return; // an Include loop
    }
    let Ok(text) = std::fs::read_to_string(file) else { return };
    parse(&text, ssh_dir, out, depth);
}

/// Split "Key value", "Key=value" or "Key = value"; the value keeps its own spaces.
fn split_line(line: &str) -> Option<(String, &str)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let end = line.find(|c: char| c.is_whitespace() || c == '=')?;
    let key = line[..end].to_ascii_lowercase();
    let rest = line[end..].trim_start();
    let rest = rest.strip_prefix('=').unwrap_or(rest).trim();
    Some((key, rest))
}

fn unquote(s: &str) -> &str {
    s.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(s)
}

/// Words of a value, honouring double quotes.
fn words(s: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    let mut quoted = false;
    for c in s.chars() {
        match c {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn parse(text: &str, ssh_dir: &Path, out: &mut Vec<SshHost>, depth: usize) {
    // The hosts the current block applies to (indices into `out`); empty under a pattern-only
    // Host line or a Match block.
    let mut current: Vec<usize> = vec![];
    for line in text.lines() {
        let Some((key, value)) = split_line(line) else { continue };
        match key.as_str() {
            "host" => {
                current.clear();
                for name in words(value) {
                    if name.contains(['*', '?', '!']) {
                        continue;
                    }
                    let i = match out.iter().position(|h| h.alias == name) {
                        Some(i) => i,
                        None => {
                            out.push(SshHost { alias: name, hostname: None, user: None, port: None });
                            out.len() - 1
                        }
                    };
                    current.push(i);
                }
            }
            "match" => current.clear(),
            "include" => {
                for pat in words(value) {
                    for f in include_files(&pat, ssh_dir) {
                        read_file(&f, ssh_dir, out, depth + 1);
                    }
                }
            }
            // As ssh: the first value given for a host wins.
            "hostname" => {
                for &i in &current {
                    out[i].hostname.get_or_insert_with(|| unquote(value).to_string());
                }
            }
            "user" => {
                for &i in &current {
                    out[i].user.get_or_insert_with(|| unquote(value).to_string());
                }
            }
            "port" => {
                if let Ok(p) = unquote(value).parse() {
                    for &i in &current {
                        out[i].port.get_or_insert(p);
                    }
                }
            }
            _ => {}
        }
    }
}

/// The files an `Include` names: `~` expanded, relative to `~/.ssh`, `*` and `?` in the file
/// name matched (sorted, as ssh does).
fn include_files(pattern: &str, ssh_dir: &Path) -> Vec<PathBuf> {
    let expanded = match pattern.strip_prefix("~/") {
        Some(rest) => match dirs::home_dir() {
            Some(h) => h.join(rest),
            None => return vec![],
        },
        None => PathBuf::from(pattern),
    };
    let path = if expanded.is_absolute() { expanded } else { ssh_dir.join(expanded) };
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if !name.contains(['*', '?']) {
        return vec![path];
    }
    let Some(dir) = path.parent() else { return vec![] };
    let Ok(glob) = globset::Glob::new(&name).map(|g| g.compile_matcher()) else { return vec![] };
    let Ok(rd) = std::fs::read_dir(dir) else { return vec![] };
    let mut files: Vec<PathBuf> = rd.filter_map(Result::ok).filter(|e| glob.is_match(e.file_name())).map(|e| e.path()).filter(|p| p.is_file()).collect();
    files.sort();
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_with_details_patterns_and_includes() {
        let d = tempfile::tempdir().unwrap();
        let ssh = d.path();
        std::fs::create_dir_all(ssh.join("config.d")).unwrap();
        std::fs::write(ssh.join("config.d/10-work"), "Host work\n  HostName work.example.com\n  Port 2222\n").unwrap();
        std::fs::write(ssh.join("config.d/20-lab"), "Host lab\n  User me\n").unwrap();
        std::fs::write(
            ssh.join("config"),
            "# mine\nInclude config.d/*\n\nHost web web-alias\n    HostName=10.0.0.5\n    User deploy\n    User ignored\n\nHost *.internal !bad\n  User nobody\n\nHost *\n  ServerAliveInterval 30\n\nMatch host foo\n  User matched\n\nhost Quoted\n  hostname \"q.example.com\"\n",
        )
        .unwrap();
        let hosts = hosts_in(&ssh.join("config"), ssh);
        let names: Vec<_> = hosts.iter().map(|h| h.alias.as_str()).collect();
        assert_eq!(names, vec!["work", "lab", "web", "web-alias", "Quoted"]);
        assert_eq!(hosts[0].detail(), "work.example.com:2222");
        assert_eq!(hosts[1].detail(), "me@lab");
        assert_eq!(hosts[2].detail(), "deploy@10.0.0.5", "the first User wins");
        assert_eq!(hosts[3].detail(), "deploy@10.0.0.5");
        assert_eq!(hosts[4].hostname.as_deref(), Some("q.example.com"));
    }

    #[test]
    fn a_missing_or_looping_config_is_empty_or_finite() {
        let d = tempfile::tempdir().unwrap();
        assert!(hosts_in(&d.path().join("none"), d.path()).is_empty());
        std::fs::write(d.path().join("config"), "Include config\nHost a\n").unwrap();
        let hosts = hosts_in(&d.path().join("config"), d.path());
        assert!(hosts.iter().any(|h| h.alias == "a"));
    }
}
