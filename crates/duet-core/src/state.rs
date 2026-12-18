//! What Duet keeps between runs, as copane does, under `$XDG_STATE_HOME/duet/` (default
//! `~/.local/state/duet/`):
//! - `recent.json`: recently opened folders, newest first (port of `app/recent.ts`);
//! - `layout.json`: the pane widths you dragged (`app/layoutState.ts`);
//! - `recovery/<project hash>/`: unsaved work backed up when something goes wrong
//!   (`app/recovery.ts`);
//! - `restore-<pid>.json`: the folder and tabs a restart brings back (`app/update.ts`).
//!
//! Every write fails quietly (a read-only home just doesn't remember); `state_dir_problem` says
//! so once at startup. A missing or broken file reads as empty.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const MAX_RECENT: usize = 20;

pub fn state_base() -> PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".local").join("state")))
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn state_dir() -> PathBuf {
    state_base().join("duet")
}

fn write(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, text)
}

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

fn hash36(s: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    let mut n = h.finish();
    let mut out = vec![];
    loop {
        out.push(b"0123456789abcdefghijklmnopqrstuvwxyz"[(n % 36) as usize]);
        n /= 36;
        if n == 0 {
            break;
        }
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

// ---- recent folders ----

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecentFolder {
    pub path: PathBuf,
    /// Milliseconds since the epoch.
    #[serde(rename = "openedAt")]
    pub opened_at: u64,
    /// The ssh host for a folder on a server (`path` is the server's); None: this machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
}

impl RecentFolder {
    fn is(&self, host: Option<&str>, path: &Path) -> bool {
        self.host.as_deref() == host && self.path == path
    }
}

pub fn recent_path() -> PathBuf {
    state_dir().join("recent.json")
}

fn read_recent(file: &Path) -> Vec<RecentFolder> {
    let Ok(text) = std::fs::read_to_string(file) else { return vec![] };
    let Ok(serde_json::Value::Array(items)) = serde_json::from_str::<serde_json::Value>(&text) else { return vec![] };
    items.into_iter().filter_map(|v| serde_json::from_value(v).ok()).collect()
}

fn write_recent(list: &[RecentFolder], file: &Path) {
    let list = &list[..list.len().min(MAX_RECENT)];
    if let Ok(s) = serde_json::to_string_pretty(list) {
        let _ = write(file, &s);
    }
}

/// The recent folders that still exist (a server's are kept: checking needs a connection),
/// newest first.
pub fn load_recent_from(file: &Path) -> Vec<RecentFolder> {
    read_recent(file).into_iter().filter(|r| r.host.is_some() || r.path.is_dir()).collect()
}

pub fn load_recent() -> Vec<RecentFolder> {
    load_recent_from(&recent_path())
}

/// A folder was opened (on `host`, or here): it moves to the top.
pub fn record_recent_in(host: Option<&str>, path: &Path, file: &Path, now: u64) {
    let mut list: Vec<RecentFolder> = read_recent(file).into_iter().filter(|r| !r.is(host, path)).collect();
    list.insert(0, RecentFolder { path: path.to_path_buf(), opened_at: now, host: host.map(str::to_string) });
    write_recent(&list, file);
}

pub fn record_recent(host: Option<&str>, path: &Path) {
    record_recent_in(host, path, &recent_path(), now_ms());
}

pub fn forget_recent_in(host: Option<&str>, path: &Path, file: &Path) {
    let list: Vec<RecentFolder> = read_recent(file).into_iter().filter(|r| !r.is(host, path)).collect();
    write_recent(&list, file);
}

pub fn forget_recent(host: Option<&str>, path: &Path) {
    forget_recent_in(host, path, &recent_path());
}

/// "just now", "5m ago", "3h ago", "2d ago", "3w ago", "4mo ago" (copane's `ago`, rounded).
pub fn ago(then_ms: u64, now_ms: u64) -> String {
    let r = |n: f64| n.round();
    let s = r(now_ms.saturating_sub(then_ms) as f64 / 1000.0);
    if s < 60.0 {
        return "just now".into();
    }
    let m = r(s / 60.0);
    if m < 60.0 {
        return format!("{m}m ago");
    }
    let h = r(m / 60.0);
    if h < 24.0 {
        return format!("{h}h ago");
    }
    let d = r(h / 24.0);
    if d < 14.0 {
        return format!("{d}d ago");
    }
    if d < 60.0 {
        return format!("{}w ago", r(d / 7.0));
    }
    format!("{}mo ago", r(d / 30.0))
}

// ---- layout ----

/// Pane widths the user dragged; None = automatic.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Layout {
    #[serde(rename = "treeWidth", default)]
    pub tree_width: Option<f32>,
    #[serde(rename = "aiWidth", default)]
    pub ai_width: Option<f32>,
}

pub fn layout_path() -> PathBuf {
    state_dir().join("layout.json")
}

pub fn load_layout_from(file: &Path) -> Layout {
    let Some(v) = std::fs::read_to_string(file).ok().and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok()) else {
        return Layout::default();
    };
    let num = |k: &str| v.get(k).and_then(serde_json::Value::as_f64).filter(|n| *n > 0.0 && *n < 10_000.0).map(|n| n as f32);
    Layout { tree_width: num("treeWidth"), ai_width: num("aiWidth") }
}

pub fn load_layout() -> Layout {
    load_layout_from(&layout_path())
}

pub fn save_layout(l: &Layout) {
    if let Ok(s) = serde_json::to_string(l) {
        let _ = write(&layout_path(), &(s + "\n"));
    }
}

// ---- crash recovery ----

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Saved {
    pub path: PathBuf,
    pub text: String,
    #[serde(rename = "savedAt")]
    pub saved_at: u64,
}

pub fn recovery_dir(root: &Path) -> PathBuf {
    state_dir().join("recovery").join(hash36(&root.to_string_lossy()))
}

/// Back up each (path, text) of unsaved work. Returns how many were saved; never fails.
pub fn save_recovery(dir: &Path, dirty: &[(PathBuf, String)]) -> usize {
    let mut n = 0;
    for (path, text) in dirty {
        let saved = Saved { path: path.clone(), text: text.clone(), saved_at: now_ms() };
        let file = dir.join(format!("{}.json", hash36(&path.to_string_lossy())));
        if let Ok(s) = serde_json::to_string(&saved)
            && write(&file, &s).is_ok()
        {
            n += 1;
        }
    }
    n
}

/// What a crash saved in this project and is still newer than the file on disk; the folder is
/// removed (whatever is restored, it is offered once).
pub fn take_recovery(dir: &Path) -> Vec<Saved> {
    let mut out = vec![];
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            let Some(saved) = std::fs::read_to_string(e.path()).ok().and_then(|t| serde_json::from_str::<Saved>(&t).ok()) else { continue };
            // Saved since the copy was made: the copy is old.
            let disk_ms = std::fs::metadata(&saved.path).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_millis() as u64);
            if disk_ms.is_some_and(|m| m > saved.saved_at) {
                continue;
            }
            out.push(saved);
        }
    }
    let _ = std::fs::remove_dir_all(dir);
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

// ---- restart ----

/// What a restart brings back: the folder, its tabs and the active one.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RestoreState {
    #[serde(default)]
    pub files: Vec<PathBuf>,
    #[serde(default)]
    pub active: Option<PathBuf>,
    #[serde(default)]
    pub root: Option<PathBuf>,
    /// The AI pane's tabs.
    #[serde(default, deserialize_with = "lenient_ai")]
    pub ai: Option<SavedAi>,
    /// The window's other project tabs.
    #[serde(default)]
    pub projects: Vec<PathBuf>,
}

/// The AI pane's tabs to open again after a restart (copane's `RestoreState["ai"]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedAi {
    pub tabs: Vec<SavedTab>,
    /// Index of the visible tab.
    #[serde(default)]
    pub active: usize,
}

/// One AI pane tab: an agent CLI (with its Claude conversation), a shell, or a dev server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedTab {
    pub name: String,
    /// "agent", "terminal" or "service".
    pub kind: String,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    pub cwd: PathBuf,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub worktree: Option<PathBuf>,
    #[serde(default)]
    pub claude_session: Option<String>,
}

impl SavedAi {
    /// The tabs that can open again: those whose folder is gone (a removed worktree) are left
    /// out, and the visible one stays visible when it is kept.
    pub fn restorable(&self) -> Option<SavedAi> {
        let shown = self.tabs.get(self.active);
        let kept: Vec<SavedTab> = self.tabs.iter().filter(|t| t.cwd.is_dir()).cloned().collect();
        if kept.is_empty() {
            return None;
        }
        let active = shown.and_then(|s| kept.iter().position(|t| t == s)).unwrap_or(0);
        Some(SavedAi { tabs: kept, active })
    }
}

/// A malformed `ai` entry is nothing to restore, not a reason to lose the rest.
fn lenient_ai<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<SavedAi>, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value(v).ok())
}

/// The environment variable a restarted Duet finds its restore file in.
pub const RESTORE_ENV: &str = "DUET_RESTORE_FILE";

pub fn restore_file_for(pid: u32) -> PathBuf {
    state_dir().join(format!("restore-{pid}.json"))
}

pub fn write_restore(file: &Path, s: &RestoreState) -> std::io::Result<()> {
    write(file, &serde_json::to_string(s).map_err(std::io::Error::other)?)
}

/// Read and delete the restore file named by `DUET_RESTORE_FILE`.
pub fn take_restore_state() -> Option<RestoreState> {
    let file = PathBuf::from(std::env::var_os(RESTORE_ENV)?);
    let text = std::fs::read_to_string(&file).ok();
    let _ = std::fs::remove_file(&file);
    serde_json::from_str(&text?).ok()
}

// ---- the state folder ----

/// A notice when Duet can't write its state folder (None when it can).
pub fn state_dir_problem() -> Option<String> {
    let base = state_base();
    let probe = base.join("duet").join(format!(".write-test-{}", std::process::id()));
    match write(&probe, "") {
        Ok(()) => {
            let _ = std::fs::remove_file(probe);
            None
        }
        Err(e) => {
            let shown = crate::config::short_path(&base);
            if e.kind() == std::io::ErrorKind::PermissionDenied {
                let user = std::env::var("USER").unwrap_or_else(|_| "$USER".into());
                Some(format!("Can't save recent folders or backups to {shown}. Fix: sudo chown -R {user} {shown}"))
            } else {
                Some(format!("Can't save recent folders or backups to {shown} ({e})"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("duet-state-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn recent_moves_to_top_drops_gone_and_caps() {
        let d = tmp("recent");
        let file = d.join("recent.json");
        let a = d.join("a");
        let b = d.join("b");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        record_recent_in(None, &a, &file, 1);
        record_recent_in(None, &b, &file, 2);
        record_recent_in(None, &a, &file, 3);
        let list = load_recent_from(&file);
        assert_eq!(list.iter().map(|r| r.path.clone()).collect::<Vec<_>>(), vec![a.clone(), b.clone()]);
        assert_eq!(list[0].opened_at, 3);
        // Gone folders are left out; forgetting removes.
        record_recent_in(None, &d.join("gone"), &file, 4);
        assert_eq!(load_recent_from(&file).len(), 2);
        forget_recent_in(None, &b, &file);
        assert_eq!(load_recent_from(&file).len(), 1);
        for i in 0..30 {
            record_recent_in(None, &d.join(format!("x{i}")), &file, i);
        }
        assert_eq!(read_recent(&file).len(), MAX_RECENT);
        // A server's folder is kept without checking it, and told apart from a local one at
        // the same path.
        std::fs::remove_file(&file).unwrap();
        record_recent_in(None, &a, &file, 1);
        record_recent_in(Some("box"), &a, &file, 2);
        record_recent_in(Some("box"), Path::new("/srv/gone-here"), &file, 3);
        let list = load_recent_from(&file);
        assert_eq!(list.iter().map(|r| (r.host.as_deref(), r.path.clone())).collect::<Vec<_>>(), vec![(Some("box"), PathBuf::from("/srv/gone-here")), (Some("box"), a.clone()), (None, a.clone())]);
        forget_recent_in(Some("box"), &a, &file);
        assert_eq!(load_recent_from(&file).len(), 2);
        assert!(!std::fs::read_to_string(&file).unwrap().contains("\"host\": null"), "local entries are written as before");
        // Broken files and bad entries read as empty.
        std::fs::write(&file, r#"[{"path":"/x"},{"path":"/y","openedAt":1}, 3]"#).unwrap();
        assert_eq!(read_recent(&file).len(), 1);
        std::fs::write(&file, "nope").unwrap();
        assert!(read_recent(&file).is_empty());
    }

    #[test]
    fn copane_recent_format() {
        let r: RecentFolder = serde_json::from_str(r#"{"path":"/p","openedAt":5}"#).unwrap();
        assert_eq!(r.opened_at, 5);
        assert!(serde_json::to_string(&r).unwrap().contains("openedAt"));
    }

    #[test]
    fn layout_reads_only_sane_widths() {
        let d = tmp("layout");
        let f = d.join("layout.json");
        std::fs::write(&f, r#"{"treeWidth":260,"aiWidth":-3}"#).unwrap();
        assert_eq!(load_layout_from(&f), Layout { tree_width: Some(260.0), ai_width: None });
        assert_eq!(load_layout_from(&d.join("none")), Layout::default());
    }

    #[test]
    fn recovery_round_trip_skips_files_saved_since() {
        let d = tmp("recovery");
        let file = d.join("a.txt");
        std::fs::write(&file, "disk").unwrap();
        let dir = d.join("rec");
        // Copy made after the disk write: restored.
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert_eq!(save_recovery(&dir, &[(file.clone(), "unsaved".into())]), 1);
        let got = take_recovery(&dir);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].text, "unsaved");
        assert!(!dir.exists());
        // The file was saved after the copy: the copy is dropped.
        save_recovery(&dir, &[(file.clone(), "old".into())]);
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&file, "newer").unwrap();
        assert!(take_recovery(&dir).is_empty());
    }

    #[test]
    fn ago_reads_naturally() {
        assert_eq!(ago(0, 30_000), "just now");
        assert_eq!(ago(0, 21 * 86_400_000), "3w ago");
        assert_eq!(ago(0, 90 * 86_400_000), "3mo ago");
        assert_eq!(ago(0, 5 * 60_000), "5m ago");
        assert_eq!(ago(0, 3 * 3_600_000), "3h ago");
        assert_eq!(ago(0, 2 * 86_400_000), "2d ago");
    }

    #[test]
    fn ai_tabs_round_trip_and_filter() {
        let here = std::env::temp_dir();
        let tab = |name: &str, cwd: &Path| SavedTab {
            name: name.into(),
            kind: "agent".into(),
            command: "claude".into(),
            args: vec![],
            cwd: cwd.to_path_buf(),
            branch: None,
            worktree: None,
            claude_session: Some("abc".into()),
        };
        let ai = SavedAi { tabs: vec![tab("a", &here), tab("gone", Path::new("/no/such/dir/duet")), tab("b", &here)], active: 2 };
        let st = RestoreState { ai: Some(ai.clone()), ..Default::default() };
        let back: RestoreState = serde_json::from_str(&serde_json::to_string(&st).unwrap()).unwrap();
        assert_eq!(back.ai, Some(ai.clone()));
        let kept = ai.restorable().unwrap();
        assert_eq!(kept.tabs.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), vec!["a", "b"]);
        assert_eq!(kept.active, 1);
        // A malformed entry loses only the AI tabs.
        let bad: RestoreState = serde_json::from_str(r#"{"files":["/x"],"ai":{"tabs":3}}"#).unwrap();
        assert_eq!((bad.ai, bad.files.len()), (None, 1));
    }
}
