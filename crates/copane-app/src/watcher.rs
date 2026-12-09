//! File watcher (copane's `files/watcher.ts`): recursive on the project, batching changed paths
//! for the UI thread, skipping `.git` and `node_modules` churn.

use notify::{RecursiveMode, Watcher};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub struct FileWatcher {
    _watcher: notify::RecommendedWatcher,
    pending: Arc<Mutex<BTreeSet<PathBuf>>>,
}

impl FileWatcher {
    pub fn start(root: &Path, ctx: egui::Context) -> notify::Result<Self> {
        let pending: Arc<Mutex<BTreeSet<PathBuf>>> = Arc::default();
        let p = Arc::clone(&pending);
        let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            let Ok(ev) = res else { return };
            if matches!(ev.kind, notify::EventKind::Access(_)) {
                return;
            }
            let mut set = p.lock().unwrap();
            let mut any = false;
            for path in ev.paths {
                if path.components().any(|c| matches!(c.as_os_str().to_str(), Some(".git" | "node_modules"))) {
                    continue;
                }
                set.insert(path);
                any = true;
            }
            if any {
                // Let a burst of writes settle before the UI looks.
                ctx.request_repaint_after(std::time::Duration::from_millis(60));
            }
        })?;
        watcher.watch(root, RecursiveMode::Recursive)?;
        Ok(Self { _watcher: watcher, pending })
    }

    /// Paths changed since the last call.
    pub fn drain(&self) -> Vec<PathBuf> {
        std::mem::take(&mut *self.pending.lock().unwrap()).into_iter().collect()
    }
}
