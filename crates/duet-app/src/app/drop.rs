//! Files and folders dragged in from Finder (or a file manager) and dropped on the window: they're
//! copied into the project, into the folder selected in the tree (the folder of the selected
//! file; the project's top folder when nothing is selected). The window system doesn't say where
//! the pointer is during such a drag, so the tree shows where a drop would go while it's on the
//! way. On a server the copy is an upload; it runs on a thread either way. Something that's
//! already in the project isn't copied: it's shown in the tree (and a file opened).

use super::{CopaneApp, NoticeKind};
use duet_core::fileops::{self, Imported};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};

pub(super) struct ImportJob {
    rx: Receiver<Result<Imported, String>>,
    dest: PathBuf,
}

impl CopaneApp {
    /// The folder a drop goes into.
    pub(super) fn drop_target(&mut self) -> PathBuf {
        let Some(sel) = self.tree.selected.clone() else { return self.root.clone() };
        let is_dir = self.tree.rows().iter().find(|r| r.entry.path == sel).is_some_and(|r| r.entry.is_dir);
        if is_dir { sel } else { sel.parent().map_or(self.root.clone(), Path::to_path_buf) }
    }

    /// Files are being dragged over the window.
    pub(super) fn files_hovering(&self, ctx: &egui::Context) -> bool {
        ctx.input(|i| !i.raw.hovered_files.is_empty())
    }

    /// Every frame: take what was dropped, and finish a copy that's done.
    pub(super) fn drop_tick(&mut self, ctx: &egui::Context) {
        if let Some(job) = &self.import_job {
            match job.rx.try_recv() {
                Ok(r) => {
                    let dest = job.dest.clone();
                    self.import_job = None;
                    self.imported(r, &dest);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.import_job = None,
            }
        }
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).filter(|p| p.is_absolute()).collect());
        if !dropped.is_empty() {
            self.import_dropped(dropped, ctx);
        }
    }

    fn import_dropped(&mut self, dropped: Vec<PathBuf>, ctx: &egui::Context) {
        if self.import_job.is_some() {
            return self.notify("Still copying the last drop: try again when it's done", NoticeKind::Warn);
        }
        // Already in this project (only possible here, not on a server): show it instead.
        let (inside, outside): (Vec<PathBuf>, Vec<PathBuf>) = dropped.into_iter().partition(|p| self.fs.is_local() && p.starts_with(&self.root));
        if let Some(p) = inside.first() {
            self.tree.reveal(p);
            if p.is_file() {
                self.open_file(p);
            }
        }
        if outside.is_empty() {
            return;
        }
        let dest = self.drop_target();
        let rel = self.rel_or_top(&dest);
        let what = if outside.len() == 1 { outside[0].file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default() } else { format!("{} items", outside.len()) };
        let verb = if self.fs.is_local() { "Copying" } else { "Uploading" };
        self.notify(format!("{verb} {what} into {rel}…"), NoticeKind::Info);
        let (tx, rx) = channel();
        let (fs, dest2, ctx) = (self.fs.clone(), dest.clone(), ctx.clone());
        std::thread::spawn(move || {
            let r = fileops::import_paths(fs.as_ref(), &outside, &dest2, &|_, _| {});
            let _ = tx.send(r);
            ctx.request_repaint();
        });
        self.import_job = Some(ImportJob { rx, dest });
    }

    fn imported(&mut self, r: Result<Imported, String>, dest: &Path) {
        match r {
            Ok(got) => {
                self.tree.refresh_all();
                if let Some(first) = got.top.first() {
                    self.tree.reveal(first);
                }
                self.forget_file_list();
                let size = if got.bytes >= 1024 * 1024 { format!("{:.1} MB", got.bytes as f64 / 1048576.0) } else { format!("{} KB", got.bytes.div_ceil(1024)) };
                let files = if got.files == 1 { "1 file".to_string() } else { format!("{} files", got.files) };
                let links = if got.skipped_links > 0 { format!(" ({} links left out)", got.skipped_links) } else { String::new() };
                self.notify(format!("Copied {files}, {size}, into {}{links}", self.rel_or_top(dest)), NoticeKind::Info);
            }
            Err(e) => self.notify(format!("Couldn't copy: {e}"), NoticeKind::Error),
        }
    }

    /// A folder as the tree names it: relative to the project, or the project's own name.
    pub(super) fn rel_or_top(&self, dir: &Path) -> String {
        match dir.strip_prefix(&self.root) {
            Ok(r) if !r.as_os_str().is_empty() => r.display().to_string(),
            _ => self.root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| self.root.display().to_string()),
        }
    }
}
