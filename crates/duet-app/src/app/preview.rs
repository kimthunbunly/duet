//! Image tabs and Markdown previews (copane's `preview/`): a preview tab of a Markdown file, the
//! preview to the side of its source (Ctrl+K V), image tabs, and links clicked in a preview.

use super::{CopaneApp, Focus, NoticeKind};
use crate::image_view::ImageView;
use crate::markdown_view::MarkdownView;
use duet_core::buffers::{BufKind, BufferId};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// A preview needs at least this much width on each side of the split (as copane).
const MIN_SIDE_PREVIEW: f32 = 320.0;

#[derive(Default)]
pub struct Previews {
    images: HashMap<BufferId, Result<ImageView, String>>,
    markdown: HashMap<BufferId, MarkdownView>,
    /// The preview beside a Markdown source, per source path.
    side: HashMap<PathBuf, MarkdownView>,
    /// Ctrl+K V: show the preview beside Markdown sources.
    pub md_side: bool,
    /// Markdown files read from disk (not open in a tab): mtime, text, version.
    disk: HashMap<PathBuf, (Option<SystemTime>, String, u64)>,
}

pub fn is_markdown(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| matches!(e.to_lowercase().as_str(), "md" | "markdown" | "mdx"))
}

fn open_url(url: &str) {
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(url).spawn();
    #[cfg(target_os = "windows")]
    let _ = std::process::Command::new("cmd").args(["/C", "start", "", url]).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
}

impl CopaneApp {
    /// Alt+Shift+V: a Markdown file's preview, or back from the preview to its source.
    pub(super) fn open_preview(&mut self) {
        let Some(b) = self.buffers.active() else { return self.notify("Not a Markdown file", NoticeKind::Info) };
        match &b.kind {
            BufKind::Preview { source } => {
                let source = source.clone();
                self.open_file(&source);
            }
            BufKind::Text if is_markdown(&b.path) => {
                let path = b.path.clone();
                self.buffers.open_preview(&path);
            }
            _ => return self.notify("Not a Markdown file", NoticeKind::Info),
        }
        self.focus = Focus::Editor;
    }

    /// Ctrl+K V: the preview beside the Markdown source, on or off.
    pub(super) fn toggle_preview_side(&mut self) {
        let on = !self.pv.md_side;
        if on && !self.buffers.active().is_some_and(|b| b.kind == BufKind::Text && is_markdown(&b.path)) {
            return self.notify("Not a Markdown file", NoticeKind::Info);
        }
        self.pv.md_side = on;
    }

    /// A Markdown file's text and a version that changes with it: the open tab's live text, else
    /// the file on disk (re-read when its modified time changes).
    fn markdown_text(&mut self, source: &Path) -> (String, u64) {
        if let Some(b) = self.buffers.by_path(source) {
            // Live text; the id keeps versions of different buffers apart.
            return (b.text.text(), b.text.version.wrapping_mul(1_000_003) ^ b.id);
        }
        let mtime = self.fs.stat(source).ok().and_then(|m| m.mtime);
        let fresh = self.pv.disk.get(source).is_some_and(|(m, _, _)| *m == mtime);
        if !fresh {
            let text = self.fs.read_to_string(source).unwrap_or_default();
            let version = duet_core::fileio::hash_text(&text);
            self.pv.disk.insert(source.to_path_buf(), (mtime, text, version));
        }
        let (_, text, version) = &self.pv.disk[source];
        (text.clone(), *version)
    }

    /// Draw the active tab when it is a picture or a preview. Returns false for a text tab.
    pub(super) fn preview_area(&mut self, ui: &mut egui::Ui, focused: bool) -> bool {
        let Some(b) = self.buffers.active() else { return false };
        let id = b.id;
        match b.kind.clone() {
            BufKind::Text => false,
            BufKind::Image => {
                let path = b.path.clone();
                let view = self.pv.images.entry(id).or_insert_with(|| ImageView::open(self.fs.clone(), &path));
                match view {
                    Ok(v) => v.show(ui, focused),
                    Err(e) => {
                        ui.centered_and_justified(|ui| ui.label(egui::RichText::new(e.as_str()).color(crate::style::c(duet_core::theme::ui::ERROR))));
                    }
                }
                if ui.input(|i| i.pointer.any_pressed()) && ui.rect_contains_pointer(ui.max_rect()) {
                    self.focus = Focus::Editor;
                }
                true
            }
            BufKind::Preview { source } => {
                let (text, version) = self.markdown_text(&source);
                let base = source.parent().unwrap_or(&self.root).to_path_buf();
                let fs = self.fs.clone();
                let view = self.pv.markdown.entry(id).or_insert_with(|| MarkdownView::with_fs(fs));
                let out = view.show(ui, &text, &base, version, focused);
                if ui.input(|i| i.pointer.any_pressed()) && ui.rect_contains_pointer(ui.max_rect()) {
                    self.focus = Focus::Editor;
                }
                if let Some(link) = out.open_link {
                    self.follow_link(&link, &base);
                }
                true
            }
        }
    }

    /// The preview to the side of a Markdown source, when it is on and there is room. Draws in
    /// the right half of `ui` and returns the rect left for the editor.
    pub(super) fn side_preview(&mut self, ui: &mut egui::Ui) -> Option<egui::Rect> {
        if !self.pv.md_side {
            return None;
        }
        let b = self.buffers.active()?;
        if b.kind != BufKind::Text || !is_markdown(&b.path) {
            return None;
        }
        let rect = ui.available_rect_before_wrap();
        if rect.width() < 2.0 * MIN_SIDE_PREVIEW + 1.0 {
            return None;
        }
        let path = b.path.clone();
        let half = (rect.width() / 2.0).floor();
        let right = egui::Rect::from_min_max(egui::pos2(rect.left() + half + 1.0, rect.top()), rect.max);
        ui.painter().vline(rect.left() + half + 0.5, rect.y_range(), egui::Stroke::new(1.0, crate::style::c(duet_core::theme::ui::DIVIDER)));
        let (text, version) = self.markdown_text(&path);
        let base = path.parent().unwrap_or(&self.root).to_path_buf();
        let mut link = None;
        ui.scope_builder(egui::UiBuilder::new().max_rect(right), |ui| {
            ui.set_clip_rect(right);
            let fs = self.fs.clone();
            let view = self.pv.side.entry(path.clone()).or_insert_with(|| MarkdownView::with_fs(fs));
            link = view.show(ui, &text, &base, version, false).open_link;
        });
        if let Some(l) = link {
            self.follow_link(&l, &base);
        }
        Some(egui::Rect::from_min_max(rect.min, egui::pos2(rect.left() + half, rect.bottom())))
    }

    /// A link clicked in a preview: web links go to the browser, files open in a tab.
    fn follow_link(&mut self, link: &str, base: &Path) {
        if link.starts_with("http://") || link.starts_with("https://") || link.starts_with("mailto:") {
            open_url(link);
            return;
        }
        let file = link.split('#').next().unwrap_or("");
        if file.is_empty() {
            return; // An anchor in the same page.
        }
        let decoded = file.replace("%20", " ");
        let path = base.join(&decoded);
        let Ok(meta) = self.fs.stat(&path) else {
            return self.notify(format!("{decoded} not found"), NoticeKind::Warn);
        };
        if meta.is_dir {
            self.tree.reveal(&path);
            self.focus = Focus::Tree;
        } else {
            self.open_file(&path);
        }
    }

    /// Files changed on disk: open pictures show the new version.
    pub(super) fn preview_fs_changes(&mut self, paths: &[PathBuf]) {
        let ids: Vec<BufferId> = self.buffers.list().iter().filter(|b| b.kind == BufKind::Image && paths.contains(&b.path)).map(|b| b.id).collect();
        for id in ids {
            if let Some(Ok(v)) = self.pv.images.get_mut(&id) {
                v.reload();
            } else {
                self.pv.images.remove(&id);
            }
        }
    }

    /// Forget the views of closed tabs.
    pub(super) fn preview_gc(&mut self) {
        let buffers = &self.buffers;
        self.pv.images.retain(|id, _| buffers.by_id(*id).is_some());
        self.pv.markdown.retain(|id, _| buffers.by_id(*id).is_some());
        self.pv.side.retain(|p, _| buffers.by_path(p).is_some());
    }

    /// The status bar's note for an image tab ("PNG 1200×800").
    pub(super) fn image_info(&self) -> Option<String> {
        let b = self.buffers.active()?;
        match self.pv.images.get(&b.id)? {
            Ok(v) => Some(v.info()),
            Err(_) => None,
        }
    }
}
