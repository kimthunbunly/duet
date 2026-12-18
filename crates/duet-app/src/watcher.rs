//! File watcher (copane's `files/watcher.ts`): the project's filesystem watches it (this
//! machine's watcher, or `duet-remote`'s on a server), batching changed paths for the UI thread
//! and skipping `.git` and `node_modules` churn.

use duet_core::pfs::{Fs, Watch};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub struct FileWatcher(Watch);

impl FileWatcher {
    pub fn start(fs: &Fs, root: &Path, ctx: egui::Context) -> std::io::Result<Self> {
        // Let a burst of writes settle before the UI looks.
        let wake = Arc::new(move || ctx.request_repaint_after(std::time::Duration::from_millis(60)));
        fs.watch(root, wake).map(FileWatcher)
    }

    /// Paths changed since the last call.
    pub fn drain(&self) -> Vec<PathBuf> {
        self.0.drain()
    }
}
