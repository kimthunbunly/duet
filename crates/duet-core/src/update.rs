//! New releases, ported from copane's `app/autoUpdate.ts` and `setup/upgrade.ts`.
//!
//! Once a day (shared by every running Duet through `$XDG_STATE_HOME/duet/update.json`) Duet asks
//! GitHub for the latest release. With `update: "auto"` (the default) a newer one is downloaded,
//! checked against the release's `SHA256SUMS`, and swapped in for the installed binary (or the
//! whole `Duet.app` on macOS when running from one) in the background; the status bar then says
//! "⟳ Update installed: restart". With "notify" it only says one is out ("⬆ v1.2.3: install").
//! "off" never checks. A failed install (no permission...) falls back to notifying. A binary run
//! from a cargo `target/` folder never checks on its own (see [`InstallTarget::detect`]).
//!
//! `app.installUpdate` is [`Updater::check_now`]: it ignores the daily limit and installs.
//!
//! Network access goes through the [`Http`] trait so tests can serve fake responses; the real one
//! ([`default_http`]) needs the `update` cargo feature (on by default).

use crate::config::UpdateMode;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::time::Duration;

/// The GitHub repository releases come from.
pub const REPO: &str = "kimthunbunly/duet";

/// How long one check covers, for every running Duet.
pub const DAY_MS: u64 = 24 * 60 * 60 * 1000;

/// The repository to check: `$DUET_UPDATE_REPO`, else [`REPO`].
pub fn repo() -> String {
    std::env::var("DUET_UPDATE_REPO").ok().filter(|r| !r.trim().is_empty()).unwrap_or_else(|| REPO.to_string())
}

/// `$XDG_STATE_HOME/duet/update.json`.
pub fn state_path() -> PathBuf {
    crate::state::state_dir().join("update.json")
}

// ---- results ----

/// What a check found, for the status bar or a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateOutcome {
    /// Mode off, checked less than a day ago, or a cargo build: nothing to show.
    Skipped,
    /// The check itself failed (no network, GitHub down, built without `update`): quiet, try
    /// again next time. Holds the reason for `app.installUpdate`.
    Offline(String),
    UpToDate,
    /// Installed in place: restart to run it.
    Installed(String),
    /// A newer release is out (notify mode).
    Available(String),
    /// Installing `tag` failed: shown like [`UpdateOutcome::Available`] (as copane does), with
    /// the reason for a message.
    Failed { tag: String, error: String },
}

impl UpdateOutcome {
    /// The status bar item, if there is anything to show.
    pub fn status_text(&self) -> Option<String> {
        match self {
            UpdateOutcome::Installed(_) => Some("⟳ Update installed: restart".into()),
            UpdateOutcome::Available(tag) | UpdateOutcome::Failed { tag, .. } => Some(format!("⬆ {tag}: install")),
            _ => None,
        }
    }

    /// The message for `app.installUpdate` (`current` is the running version, `0.2.0`).
    pub fn message(&self, current: &str) -> String {
        match self {
            UpdateOutcome::Skipped => "Updates are checked only by installed builds".into(),
            UpdateOutcome::Offline(e) => format!("Could not check for updates: {e}"),
            UpdateOutcome::UpToDate => format!("Duet {current} is up to date"),
            UpdateOutcome::Installed(tag) => format!("Installed Duet {tag}: restart to use it"),
            UpdateOutcome::Available(tag) => format!("Duet {tag} is available"),
            UpdateOutcome::Failed { tag, error } => format!("Could not install Duet {tag}: {error}"),
        }
    }
}

// ---- versions, assets, checksums ----

fn parse_version(v: &str) -> (Vec<u64>, bool) {
    let v = v.trim().trim_start_matches(['v', 'V']);
    let (core, pre) = match v.split_once(['-', '+']) {
        Some((c, rest)) => (c, !rest.is_empty() && v.as_bytes()[c.len()] == b'-'),
        None => (v, false),
    };
    (core.split('.').map(|p| p.parse().unwrap_or(0)).collect(), pre)
}

/// True when `tag` (`v1.2.3`) is a newer version than `current` (`1.2.3`). Missing parts are 0;
/// a pre-release (`1.2.3-beta`) is older than the release with the same numbers.
pub fn is_newer(tag: &str, current: &str) -> bool {
    let ((a, a_pre), (b, b_pre)) = (parse_version(tag), parse_version(current));
    for i in 0..a.len().max(b.len()) {
        let (x, y) = (a.get(i).copied().unwrap_or(0), b.get(i).copied().unwrap_or(0));
        if x != y {
            return x > y;
        }
    }
    !a_pre && b_pre
}

/// The release asset for a platform (`std::env::consts::{OS, ARCH}` values), or `None` when
/// there is no build for it. `app_bundle`: running from `Duet.app` on macOS.
pub fn asset_name(os: &str, arch: &str, app_bundle: bool) -> Option<&'static str> {
    match (os, arch) {
        // Releases are built for Apple silicon Macs and x64 Linux only.
        ("macos", "aarch64") if app_bundle => Some("duet-darwin-arm64-app.zip"),
        ("macos", "aarch64") => Some("duet-darwin-arm64.tar.gz"),
        ("linux", "x86_64") => Some("duet-linux-x64.tar.gz"),
        _ => None,
    }
}

/// The hash for `name` in a `sha256sum` listing (`<hash>  <name>` or `<hash> *<name>`).
pub fn checksum_for(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let (hash, file) = line.trim().split_once(char::is_whitespace)?;
        let file = file.trim_start().trim_start_matches('*');
        (file == name && !hash.is_empty()).then(|| hash.to_ascii_lowercase())
    })
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// Checks downloaded `bytes` of `asset` against the release's SHA256SUMS.
pub fn verify_checksum(bytes: &[u8], sums: &str, asset: &str) -> Result<(), String> {
    let expected = checksum_for(sums, asset).ok_or_else(|| format!("{asset} is not in SHA256SUMS"))?;
    if sha256_hex(bytes) != expected {
        return Err(format!("checksum mismatch for {asset}"));
    }
    Ok(())
}

// ---- HTTP ----

/// A blocking GET returning the body, or a readable error (status codes >= 400 are errors).
pub trait Http: Send + Sync {
    fn get(&self, url: &str) -> Result<Vec<u8>, String>;
}

#[cfg(feature = "update")]
struct UreqHttp {
    agent: ureq::Agent,
    user_agent: String,
}

#[cfg(feature = "update")]
impl Http for UreqHttp {
    fn get(&self, url: &str) -> Result<Vec<u8>, String> {
        let mut res = self
            .agent
            .get(url)
            .header("User-Agent", &self.user_agent)
            .header("Accept", "application/vnd.github+json, application/octet-stream")
            .call()
            .map_err(|e| format!("{e} for {url}"))?;
        // Release archives are far over ureq's default 10 MB body limit.
        res.body_mut().with_config().limit(1 << 30).read_to_vec().map_err(|e| format!("{e} for {url}"))
    }
}

/// The real HTTP client (ureq + rustls), or with the `update` feature off one that always fails.
pub fn default_http(current: &str) -> Arc<dyn Http> {
    #[cfg(feature = "update")]
    {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_global(Some(Duration::from_secs(600)))
            .build()
            .into();
        Arc::new(UreqHttp { agent, user_agent: format!("duet/{current}") })
    }
    #[cfg(not(feature = "update"))]
    {
        let _ = current;
        struct NoHttp;
        impl Http for NoHttp {
            fn get(&self, _url: &str) -> Result<Vec<u8>, String> {
                Err("this build has no update support".into())
            }
        }
        Arc::new(NoHttp)
    }
}

#[derive(Deserialize)]
struct Release {
    tag_name: Option<String>,
}

/// The latest release's tag (`v1.2.3`) of `repo` on GitHub.
pub fn latest_release(http: &dyn Http, repo: &str) -> Result<String, String> {
    let body = http.get(&format!("https://api.github.com/repos/{repo}/releases/latest"))?;
    let release: Release = serde_json::from_slice(&body).map_err(|e| format!("bad release info: {e}"))?;
    release.tag_name.filter(|t| !t.is_empty()).ok_or_else(|| "no release found".into())
}

// ---- install ----

/// What an install replaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallTarget {
    /// The bare binary (`~/.local/bin/duet`, `duet.exe`).
    Binary(PathBuf),
    /// The whole `Duet.app` (macOS, running from `Duet.app/Contents/MacOS/duet-bin`).
    AppBundle(PathBuf),
}

impl InstallTarget {
    /// What the running executable would be replaced by. `None` for a cargo build (a `target/`
    /// folder), which never updates itself.
    pub fn detect() -> Option<Self> {
        let exe = std::env::current_exe().ok()?;
        let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
        Self::for_exe(&exe)
    }

    /// [`InstallTarget::detect`] for a given executable path.
    pub fn for_exe(exe: &Path) -> Option<Self> {
        let s = exe.to_string_lossy().replace('\\', "/");
        if s.contains("/target/debug/") || s.contains("/target/release/") || s.contains("/target/universal/") {
            return None;
        }
        if s.contains(".app/Contents/MacOS/") {
            let bundle = exe.ancestors().find(|p| p.extension().is_some_and(|e| e == "app"))?;
            return Some(InstallTarget::AppBundle(bundle.to_path_buf()));
        }
        Some(InstallTarget::Binary(exe.to_path_buf()))
    }

    pub fn path(&self) -> &Path {
        match self {
            InstallTarget::Binary(p) | InstallTarget::AppBundle(p) => p,
        }
    }

    pub fn is_bundle(&self) -> bool {
        matches!(self, InstallTarget::AppBundle(_))
    }
}

fn io_err(e: std::io::Error, path: &Path) -> String {
    if e.kind() == std::io::ErrorKind::PermissionDenied {
        format!("no permission to write {}", path.display())
    } else {
        format!("{e} ({})", path.display())
    }
}

fn unique(dir: &Path, prefix: &str) -> PathBuf {
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    dir.join(format!("{prefix}{}-{n}", std::process::id()))
}

/// Unpacks a `.tar.gz` or `.zip` into `dir` with the system's tools (tar; ditto on macOS, which
/// keeps the app's signature; Windows' own bsdtar, which reads zip).
fn unpack(archive: &Path, dir: &Path) -> Result<(), String> {
    use std::process::Command;
    let name = archive.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut cmd = if name.ends_with(".tar.gz") {
        let mut c = Command::new("tar");
        c.arg("-xzf").arg(archive).arg("-C").arg(dir);
        c
    } else if cfg!(target_os = "macos") {
        let mut c = Command::new("ditto");
        c.arg("-x").arg("-k").arg(archive).arg(dir);
        c
    } else {
        let tar = std::env::var_os("SystemRoot")
            .map(|r| PathBuf::from(r).join("System32").join("tar.exe"))
            .filter(|p| p.exists())
            .unwrap_or_else(|| PathBuf::from("tar"));
        let mut c = Command::new(tar);
        c.arg("-xf").arg(archive).arg("-C").arg(dir);
        c
    };
    let out = cmd.output().map_err(|e| format!("could not unpack {name}: {e}"))?;
    if !out.status.success() {
        return Err(format!("could not unpack {name}: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(())
}

/// Puts `new` in place of `target` (both in the same folder). A file on Unix is renamed over the
/// old one in one step (running editors keep the old file). Otherwise (a folder, or Windows,
/// where a running .exe can be renamed but not replaced) the old one is first moved aside to
/// `<target>.old`, and moved back if the new one can't take its place; the `.old` copy is then
/// removed if possible ([`cleanup_leftovers`] removes it later on Windows).
pub fn swap_into_place(new: &Path, target: &Path) -> Result<(), String> {
    if cfg!(unix) && new.is_file() {
        return std::fs::rename(new, target).map_err(|e| io_err(e, target));
    }
    let old = old_path(target);
    remove_any(&old);
    let had_old = target.exists();
    if had_old {
        std::fs::rename(target, &old).map_err(|e| io_err(e, target))?;
    }
    if let Err(e) = std::fs::rename(new, target) {
        if had_old {
            let _ = std::fs::rename(&old, target);
        }
        return Err(io_err(e, target));
    }
    remove_any(&old);
    Ok(())
}

fn old_path(target: &Path) -> PathBuf {
    let mut s = target.as_os_str().to_owned();
    s.push(".old");
    PathBuf::from(s)
}

fn remove_any(path: &Path) {
    if path.is_dir() {
        let _ = std::fs::remove_dir_all(path);
    } else {
        let _ = std::fs::remove_file(path);
    }
}

/// Removes what an earlier update left beside `target`: `<target>.old` (a Windows .exe still
/// running at the time) and unfinished download folders. Call once at startup.
pub fn cleanup_leftovers(target: &InstallTarget) {
    let path = target.path();
    remove_any(&old_path(path));
    let Some(dir) = path.parent() else { return };
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mine = format!(".duet-update-{}-", std::process::id());
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with(".duet-update-") && !name.starts_with(&mine) {
            remove_any(&e.path());
        }
    }
}

/// Downloads `tag`'s `asset` from `repo`, checks it against SHA256SUMS, unpacks it beside
/// `target` and swaps it in (see [`swap_into_place`]). On any failure the old install is kept.
pub fn install_release(http: &dyn Http, repo: &str, tag: &str, asset: &str, target: &InstallTarget) -> Result<(), String> {
    let base = format!("https://github.com/{repo}/releases/download/{tag}");
    let archive = http.get(&format!("{base}/{asset}"))?;
    let sums = http.get(&format!("{base}/SHA256SUMS"))?;
    verify_checksum(&archive, &String::from_utf8_lossy(&sums), asset)?;

    // Unpack in the target's own folder, so the final swap is a same-disk rename.
    let parent = target.path().parent().ok_or("nowhere to install")?;
    let work = unique(parent, ".duet-update-");
    std::fs::create_dir(&work).map_err(|e| io_err(e, parent))?;
    let result = (|| {
        let file = work.join(asset);
        std::fs::write(&file, &archive).map_err(|e| io_err(e, &file))?;
        let out = work.join("out");
        std::fs::create_dir(&out).map_err(|e| io_err(e, &out))?;
        unpack(&file, &out)?;
        let new = match target {
            InstallTarget::AppBundle(_) => out.join("Duet.app"),
            InstallTarget::Binary(_) => out.join("duet").join(if cfg!(windows) { "duet.exe" } else { "duet" }),
        };
        if !new.exists() {
            return Err(format!("{asset} has no {}", new.strip_prefix(&out).unwrap_or(&new).display()));
        }
        #[cfg(unix)]
        if new.is_file() {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755)).map_err(|e| io_err(e, &new))?;
        }
        swap_into_place(&new, target.path())?;
        // The server helper that comes with this Duet (Duet.app carries its own): it must speak
        // the same protocol, so it's replaced with the binary.
        if let InstallTarget::Binary(exe) = target {
            let helper = out.join("duet").join(crate::remote::ssh::HELPER_FILE);
            if helper.is_file()
                && let Some(dir) = exe.parent()
            {
                swap_into_place(&helper, &dir.join(crate::remote::ssh::HELPER_FILE))?;
            }
        }
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&work);
    result
}

// ---- checking ----

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_check: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    latest: Option<String>,
}

fn read_state(path: &Path) -> UpdateState {
    std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn write_state(path: &Path, state: &UpdateState) {
    let Ok(text) = serde_json::to_string(state) else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // Write then rename, so another instance never reads half a file.
    let tmp = path.with_extension(format!("json.{}", std::process::id()));
    if std::fs::write(&tmp, text).is_ok() && std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// Everything a check needs; [`Updater::new`] fills in the real ones, tests their own.
#[derive(Clone)]
pub struct Updater {
    /// The running version (`0.2.0`).
    pub current: String,
    pub repo: String,
    pub state_path: PathBuf,
    /// `None`: a cargo build, which never checks by itself and can't install.
    pub target: Option<InstallTarget>,
    pub os: &'static str,
    pub arch: &'static str,
    pub http: Arc<dyn Http>,
    /// Milliseconds since the epoch.
    pub now: fn() -> u64,
}

impl Updater {
    /// The real thing for this process; `current` is the app's version (its `CARGO_PKG_VERSION`).
    pub fn new(current: &str) -> Self {
        Self {
            current: current.to_string(),
            repo: repo(),
            state_path: state_path(),
            target: InstallTarget::detect(),
            os: std::env::consts::OS,
            arch: std::env::consts::ARCH,
            http: default_http(current),
            now: crate::state::now_ms,
        }
    }

    /// The release asset this install would use.
    pub fn asset(&self) -> Option<&'static str> {
        asset_name(self.os, self.arch, self.target.as_ref().is_some_and(InstallTarget::is_bundle))
    }

    /// The daily check: nothing if `mode` is off, this is a cargo build, or any Duet checked less
    /// than a day ago. Auto mode installs a newer release; notify mode only reports it.
    pub fn check(&self, mode: UpdateMode) -> UpdateOutcome {
        if mode == UpdateMode::Off || self.target.is_none() {
            return UpdateOutcome::Skipped;
        }
        let now = (self.now)();
        if read_state(&self.state_path).last_check.is_some_and(|t| now.saturating_sub(t) < DAY_MS && t <= now) {
            return UpdateOutcome::Skipped;
        }
        self.run(now, mode == UpdateMode::Auto)
    }

    /// `app.installUpdate`: check now, whatever the mode and the daily limit, and install.
    pub fn check_now(&self) -> UpdateOutcome {
        self.run((self.now)(), true)
    }

    fn run(&self, now: u64, install: bool) -> UpdateOutcome {
        let tag = match latest_release(&*self.http, &self.repo) {
            Ok(t) => t,
            Err(e) => return UpdateOutcome::Offline(e),
        };
        write_state(&self.state_path, &UpdateState { last_check: Some(now), latest: Some(tag.clone()) });
        if !is_newer(&tag, &self.current) {
            return UpdateOutcome::UpToDate;
        }
        if !install {
            return UpdateOutcome::Available(tag);
        }
        let installed = match (&self.target, self.asset()) {
            (None, _) => Err("running from a cargo build: update with `git pull` and rebuild".to_string()),
            (Some(_), None) => Err(format!("no release build for {}-{}", self.os, self.arch)),
            (Some(target), Some(asset)) => install_release(&*self.http, &self.repo, &tag, asset, target),
        };
        match installed {
            Ok(()) => UpdateOutcome::Installed(tag),
            Err(error) => UpdateOutcome::Failed { tag, error },
        }
    }

    /// [`Updater::check_now`] on a background thread; `done` gets the outcome there.
    pub fn spawn_check_now(&self, done: impl FnOnce(UpdateOutcome) + Send + 'static) {
        let me = self.clone();
        std::thread::Builder::new().name("duet-update".into()).spawn(move || done(me.check_now())).ok();
    }

    /// Checks 15 s after startup, then every 6 hours (each still waits a day since the last check
    /// by any Duet), on a background thread. `on` gets every outcome other than `Skipped` and
    /// `Offline`. Dropping the returned handle stops it. Mode off starts nothing.
    pub fn start(&self, mode: UpdateMode, on: impl Fn(UpdateOutcome) + Send + 'static) -> AutoUpdate {
        self.start_with(mode, Duration::from_secs(15), Duration::from_secs(6 * 60 * 60), on)
    }

    pub fn start_with(&self, mode: UpdateMode, first: Duration, every: Duration, on: impl Fn(UpdateOutcome) + Send + 'static) -> AutoUpdate {
        let (stop, rx) = channel::<()>();
        if mode == UpdateMode::Off || self.target.is_none() {
            return AutoUpdate { _stop: None };
        }
        let me = self.clone();
        std::thread::Builder::new()
            .name("duet-update".into())
            .spawn(move || {
                let mut wait = first;
                loop {
                    match rx.recv_timeout(wait) {
                        Err(RecvTimeoutError::Timeout) => {}
                        _ => return,
                    }
                    match me.check(mode) {
                        UpdateOutcome::Skipped | UpdateOutcome::Offline(_) => {}
                        outcome => {
                            let stop = matches!(outcome, UpdateOutcome::Installed(_));
                            on(outcome);
                            // Installed: nothing more to do until a restart.
                            if stop {
                                return;
                            }
                        }
                    }
                    wait = every;
                }
            })
            .ok();
        AutoUpdate { _stop: Some(stop) }
    }
}

/// Keeps the background checks of [`Updater::start`] running; drop it to stop them.
pub struct AutoUpdate {
    _stop: Option<Sender<()>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    #[derive(Default)]
    struct FakeHttp {
        pages: HashMap<String, Vec<u8>>,
        calls: Mutex<Vec<String>>,
    }

    impl Http for FakeHttp {
        fn get(&self, url: &str) -> Result<Vec<u8>, String> {
            self.calls.lock().unwrap().push(url.to_string());
            self.pages.get(url).cloned().ok_or_else(|| format!("404 Not Found for {url}"))
        }
    }

    fn latest_url() -> String {
        "https://api.github.com/repos/me/duet/releases/latest".into()
    }

    fn fake(tag: &str) -> FakeHttp {
        let mut h = FakeHttp::default();
        h.pages.insert(latest_url(), format!(r#"{{"tag_name":"{tag}","name":"x"}}"#).into_bytes());
        h
    }

    fn updater(dir: &Path, http: FakeHttp, now: fn() -> u64) -> (Updater, Arc<FakeHttp>) {
        let http = Arc::new(http);
        let u = Updater {
            current: "0.2.0".into(),
            repo: "me/duet".into(),
            state_path: dir.join("state").join("update.json"),
            target: Some(InstallTarget::Binary(dir.join("bin").join("duet"))),
            os: "linux",
            arch: "x86_64",
            http: http.clone(),
            now,
        };
        (u, http)
    }

    #[test]
    fn version_compare() {
        assert!(is_newer("v0.3.0", "0.2.9"));
        assert!(is_newer("v1.0.0", "0.99.99"));
        assert!(is_newer("v0.2.10", "0.2.9"));
        assert!(is_newer("v0.2.0.1", "0.2.0"));
        assert!(!is_newer("v0.2.0", "0.2.0"));
        assert!(!is_newer("0.2", "0.2.0"));
        assert!(!is_newer("v0.1.9", "0.2.0"));
        assert!(is_newer("v0.2.0", "0.2.0-beta.1"));
        assert!(!is_newer("v0.2.0-beta.2", "0.2.0"));
        assert!(!is_newer("v0.2.0+build5", "0.2.0"));
        assert!(!is_newer("garbage", "0.2.0"));
    }

    #[test]
    fn asset_per_platform() {
        assert_eq!(asset_name("macos", "aarch64", true), Some("duet-darwin-arm64-app.zip"));
        assert_eq!(asset_name("macos", "aarch64", false), Some("duet-darwin-arm64.tar.gz"));
        assert_eq!(asset_name("macos", "x86_64", false), None);
        assert_eq!(asset_name("linux", "x86_64", false), Some("duet-linux-x64.tar.gz"));
        assert_eq!(asset_name("linux", "aarch64", false), None);
        assert_eq!(asset_name("windows", "x86_64", false), None);
        assert_eq!(asset_name("freebsd", "x86_64", false), None);
    }

    #[test]
    fn install_target_from_exe() {
        assert_eq!(
            InstallTarget::for_exe(Path::new("/Users/me/Applications/Duet.app/Contents/MacOS/duet-bin")),
            Some(InstallTarget::AppBundle("/Users/me/Applications/Duet.app".into()))
        );
        assert_eq!(InstallTarget::for_exe(Path::new("/home/me/.local/bin/duet")), Some(InstallTarget::Binary("/home/me/.local/bin/duet".into())));
        assert_eq!(InstallTarget::for_exe(Path::new("/src/duet/target/release/duet")), None);
        assert_eq!(InstallTarget::for_exe(Path::new(r"C:\src\duet\target\debug\duet.exe")), None);
    }

    #[test]
    fn checksums() {
        let data = b"hello duet";
        let hash = sha256_hex(data);
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        let sums = format!("{}  duet-linux-x64.tar.gz\n{} *duet-windows-x64.zip\n", hash.to_uppercase(), "0".repeat(64));
        assert_eq!(checksum_for(&sums, "duet-linux-x64.tar.gz"), Some(hash.clone()));
        assert_eq!(checksum_for(&sums, "duet-windows-x64.zip"), Some("0".repeat(64)));
        assert_eq!(checksum_for(&sums, "duet-linux-x64.tar"), None);
        assert!(verify_checksum(data, &sums, "duet-linux-x64.tar.gz").is_ok());
        assert_eq!(verify_checksum(b"tampered", &sums, "duet-linux-x64.tar.gz"), Err("checksum mismatch for duet-linux-x64.tar.gz".into()));
        assert!(verify_checksum(data, &sums, "missing.zip").unwrap_err().contains("not in SHA256SUMS"));
    }

    #[test]
    fn statuses() {
        assert_eq!(UpdateOutcome::Installed("v1.0.0".into()).status_text().unwrap(), "⟳ Update installed: restart");
        assert_eq!(UpdateOutcome::Available("v1.0.0".into()).status_text().unwrap(), "⬆ v1.0.0: install");
        let failed = UpdateOutcome::Failed { tag: "v1.0.0".into(), error: "no permission".into() };
        assert_eq!(failed.status_text().unwrap(), "⬆ v1.0.0: install");
        assert_eq!(UpdateOutcome::UpToDate.status_text(), None);
        assert_eq!(UpdateOutcome::UpToDate.message("0.2.0"), "Duet 0.2.0 is up to date");
    }

    const T0: u64 = 1_800_000_000_000;

    #[test]
    fn daily_check_is_shared_and_gated() {
        let dir = tempfile::tempdir().unwrap();
        let (u, http) = updater(dir.path(), fake("v0.3.0"), || T0);
        assert_eq!(u.check(UpdateMode::Off), UpdateOutcome::Skipped);
        assert!(http.calls.lock().unwrap().is_empty());
        assert_eq!(u.check(UpdateMode::Notify), UpdateOutcome::Available("v0.3.0".into()));
        let state: serde_json::Value = serde_json::from_slice(&std::fs::read(&u.state_path).unwrap()).unwrap();
        assert_eq!(state["lastCheck"], T0);
        assert_eq!(state["latest"], "v0.3.0");
        // Another instance, an hour later: skipped.
        let (later, http2) = updater(dir.path(), fake("v0.3.0"), || T0 + 3_600_000);
        assert_eq!(later.check(UpdateMode::Notify), UpdateOutcome::Skipped);
        assert!(http2.calls.lock().unwrap().is_empty());
        // A day later: checks again.
        let (next_day, _) = updater(dir.path(), fake("v0.2.0"), || T0 + DAY_MS);
        assert_eq!(next_day.check(UpdateMode::Notify), UpdateOutcome::UpToDate);
        // check_now ignores the limit.
        let (manual, http3) = updater(dir.path(), fake("v0.2.0"), || T0 + DAY_MS + 1);
        assert_eq!(manual.check_now(), UpdateOutcome::UpToDate);
        assert_eq!(http3.calls.lock().unwrap().len(), 1);
    }

    #[test]
    fn offline_does_not_count_as_a_check() {
        let dir = tempfile::tempdir().unwrap();
        let (u, _) = updater(dir.path(), FakeHttp::default(), || T0);
        assert!(matches!(u.check(UpdateMode::Auto), UpdateOutcome::Offline(_)));
        assert!(!u.state_path.exists());
        // A broken state file reads as "never checked".
        std::fs::create_dir_all(u.state_path.parent().unwrap()).unwrap();
        std::fs::write(&u.state_path, "{not json").unwrap();
        let (u, _) = updater(dir.path(), fake("v0.1.0"), || T0);
        assert_eq!(u.check(UpdateMode::Auto), UpdateOutcome::UpToDate);
    }

    #[test]
    fn cargo_builds_never_check() {
        let dir = tempfile::tempdir().unwrap();
        let (mut u, http) = updater(dir.path(), fake("v9.0.0"), || T0);
        u.target = None;
        assert_eq!(u.check(UpdateMode::Auto), UpdateOutcome::Skipped);
        assert!(http.calls.lock().unwrap().is_empty());
        assert!(matches!(u.check_now(), UpdateOutcome::Failed { .. }));
    }

    #[test]
    fn failed_install_falls_back_to_notify() {
        let dir = tempfile::tempdir().unwrap();
        // The release has no assets: the download 404s.
        let (u, _) = updater(dir.path(), fake("v0.3.0"), || T0);
        let out = u.check(UpdateMode::Auto);
        let UpdateOutcome::Failed { tag, error } = &out else { panic!("{out:?}") };
        assert_eq!(tag, "v0.3.0");
        assert!(error.contains("404"), "{error}");
        assert_eq!(out.status_text().unwrap(), "⬆ v0.3.0: install");
    }

    #[test]
    fn swap_replaces_a_file_and_keeps_it_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("duet");
        std::fs::write(&target, "old").unwrap();
        let new = dir.path().join("duet.new");
        std::fs::write(&new, "new").unwrap();
        swap_into_place(&new, &target).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
        assert!(!new.exists());
        assert!(!old_path(&target).exists());
        // The new file is missing: the old one stays.
        assert!(swap_into_place(&dir.path().join("nope"), &target).is_err());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
    }

    #[test]
    fn swap_replaces_a_bundle_and_keeps_it_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("Duet.app");
        std::fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
        std::fs::write(app.join("Contents/MacOS/duet-bin"), "old").unwrap();
        std::fs::write(app.join("Contents/stale"), "x").unwrap();
        let new = dir.path().join("work/Duet.app");
        std::fs::create_dir_all(new.join("Contents/MacOS")).unwrap();
        std::fs::write(new.join("Contents/MacOS/duet-bin"), "new").unwrap();
        swap_into_place(&new, &app).unwrap();
        assert_eq!(std::fs::read_to_string(app.join("Contents/MacOS/duet-bin")).unwrap(), "new");
        assert!(!app.join("Contents/stale").exists());
        assert!(!old_path(&app).exists());
        assert!(swap_into_place(&dir.path().join("work/missing.app"), &app).is_err());
        assert_eq!(std::fs::read_to_string(app.join("Contents/MacOS/duet-bin")).unwrap(), "new");
        assert!(!old_path(&app).exists());
    }

    #[test]
    fn cleanup_removes_leftovers() {
        let dir = tempfile::tempdir().unwrap();
        let target = InstallTarget::Binary(dir.path().join("duet"));
        std::fs::write(dir.path().join("duet"), "x").unwrap();
        std::fs::write(dir.path().join("duet.old"), "x").unwrap();
        std::fs::create_dir(dir.path().join(".duet-update-1-2")).unwrap();
        cleanup_leftovers(&target);
        assert!(dir.path().join("duet").exists());
        assert!(!dir.path().join("duet.old").exists());
        assert!(!dir.path().join(".duet-update-1-2").exists());
    }

    /// The whole auto path against a real .tar.gz served by the fake: download, verify, unpack,
    /// swap. Needs `tar`, so Unix only.
    #[cfg(unix)]
    #[test]
    fn auto_mode_installs_a_verified_release() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(src.join("duet")).unwrap();
        std::fs::write(src.join("duet/duet"), "#!/bin/sh\necho new\n").unwrap();
        std::fs::write(src.join("duet/duet-remote-linux-x64"), "new helper").unwrap();
        let archive = dir.path().join("duet-linux-x64.tar.gz");
        let ok = std::process::Command::new("tar").arg("-czf").arg(&archive).arg("-C").arg(&src).arg("duet").status().unwrap();
        assert!(ok.success());
        let bytes = std::fs::read(&archive).unwrap();

        let base = "https://github.com/me/duet/releases/download/v0.3.0";
        let mut http = fake("v0.3.0");
        http.pages.insert(format!("{base}/duet-linux-x64.tar.gz"), bytes.clone());
        http.pages.insert(format!("{base}/SHA256SUMS"), format!("{}  duet-linux-x64.tar.gz\n", sha256_hex(&bytes)).into_bytes());
        let (u, _) = updater(dir.path(), http, || T0);
        let bin = u.target.as_ref().unwrap().path().to_path_buf();
        std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
        std::fs::write(&bin, "old").unwrap();
        std::fs::write(bin.with_file_name("duet-remote-linux-x64"), "old helper").unwrap();

        assert_eq!(u.check(UpdateMode::Auto), UpdateOutcome::Installed("v0.3.0".into()));
        assert_eq!(std::fs::read_to_string(bin.with_file_name("duet-remote-linux-x64")).unwrap(), "new helper", "the server helper is updated with Duet");
        assert_eq!(std::fs::read_to_string(&bin).unwrap(), "#!/bin/sh\necho new\n");
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&bin).unwrap().permissions().mode() & 0o777, 0o755);
        // Nothing left beside it.
        let mut names: Vec<_> = std::fs::read_dir(bin.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name()).collect();
        names.sort();
        assert_eq!(names, vec![std::ffi::OsString::from("duet"), std::ffi::OsString::from("duet-remote-linux-x64")]);

        // A tampered download is refused and the installed binary kept.
        let dir2 = tempfile::tempdir().unwrap();
        let mut http = fake("v0.3.0");
        http.pages.insert(format!("{base}/duet-linux-x64.tar.gz"), bytes);
        http.pages.insert(format!("{base}/SHA256SUMS"), format!("{}  duet-linux-x64.tar.gz\n", "ab".repeat(32)).into_bytes());
        let (u, _) = updater(dir2.path(), http, || T0);
        let bin = u.target.as_ref().unwrap().path().to_path_buf();
        std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
        std::fs::write(&bin, "old").unwrap();
        assert_eq!(u.check_now(), UpdateOutcome::Failed { tag: "v0.3.0".into(), error: "checksum mismatch for duet-linux-x64.tar.gz".into() });
        assert_eq!(std::fs::read_to_string(&bin).unwrap(), "old");
    }

    #[test]
    fn background_checks_report_and_stop() {
        let dir = tempfile::tempdir().unwrap();
        let (u, _) = updater(dir.path(), fake("v0.3.0"), || T0);
        let (tx, rx) = channel();
        let handle = u.start_with(UpdateMode::Notify, Duration::from_millis(1), Duration::from_secs(3600), move |o| {
            let _ = tx.send(o);
        });
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), UpdateOutcome::Available("v0.3.0".into()));
        drop(handle);
    }
}
