//! The workspace around the editor, as copane keeps it: quitting, restarting and switching folders
//! (asking about unsaved work first, `leave` in copane's commands.ts), the restart's restored tabs,
//! remembered pane widths, unsaved work backed up after an internal error (`app/recovery.ts`),
//! the keyboard shortcuts dialog (`HelpModal.tsx`) and resource use in the status bar
//! (`app/resources.ts`).

use super::{ConfirmAction, CopaneApp, Focus, Modal, NoticeKind};
use crate::style::{self, c};
use duet_core::keymap::{Layer, pretty_keys};
use duet_core::state::{self, Layout, RestoreState};
use duet_core::theme::ui as col;
use egui::{FontId, RichText};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// What `leave` does once unsaved work is settled.
#[derive(Clone, Debug, PartialEq)]
pub enum Leave {
    Quit,
    Restart,
    Folder(PathBuf),
    /// Close this project's tab.
    CloseProject,
}

impl CopaneApp {
    // ---- quit / restart / switch folder ----

    /// Quit, restart (same folder and tabs), or open another folder, asking first when files have
    /// unsaved changes: Save all and …, Discard and …, Cancel.
    pub(super) fn leave(&mut self, how: Leave, ctx: &egui::Context) {
        if !self.buffers.has_dirty() {
            return self.leave_now(how, ctx);
        }
        let n = self.buffers.list().iter().filter(|b| b.dirty()).count();
        let verb = match &how {
            Leave::Quit => "quit".to_string(),
            Leave::Restart => "restart".to_string(),
            Leave::Folder(p) => format!("open {}", p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()),
            Leave::CloseProject => format!("close {}", self.tab().name),
        };
        self.modal = Some(Modal::Confirm {
            title: "Unsaved changes".into(),
            body: format!("{n} file{} unsaved changes.", if n == 1 { " has" } else { "s have" }),
            options: vec![
                (format!("Save all and {verb}"), ConfirmAction::SaveAllLeave(how.clone())),
                (format!("Discard and {verb}"), ConfirmAction::Leave(how)),
                ("Cancel".into(), ConfirmAction::Cancel),
            ],
        });
    }

    pub(super) fn leave_now(&mut self, how: Leave, ctx: &egui::Context) {
        match how {
            Leave::Quit => {
                self.allow_close = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Leave::CloseProject => self.closed = true,
            Leave::Folder(dir) => {
                // Open in another tab already: go there.
                if let Some(i) = self.project_tabs.iter().position(|t| t.host.is_none() && t.root == dir && (t.root != self.root || !self.fs.is_local())) {
                    self.project_req = Some(super::ProjectReq::Switch(i));
                } else if dir != self.root || !self.fs.is_local() {
                    self.switch_root(dir, ctx);
                }
            }
            Leave::Restart => {
                let active = self.buffers.active().map(|b| b.path.clone());
                // Projects on servers aren't brought back (they'd need signing in again).
                let local = self.fs.is_local();
                let projects = self.project_tabs.iter().filter(|t| t.host.is_none() && (!local || t.root != self.root)).map(|t| t.root.clone()).collect();
                let st = if local {
                    RestoreState { files: self.buffers.paths(), active, root: Some(self.root.clone()), ai: self.ai.snapshot(), projects }
                } else {
                    RestoreState { projects, ..Default::default() }
                };
                let cwd = if local { self.root.clone() } else { dirs::home_dir().unwrap_or_default() };
                let file = state::restore_file_for(std::process::id());
                let started = state::write_restore(&file, &st).and_then(|()| {
                    let exe = std::env::current_exe()?;
                    std::process::Command::new(exe).env(state::RESTORE_ENV, &file).current_dir(&cwd).spawn()
                });
                match started {
                    Ok(_) => {
                        self.allow_close = true;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    Err(e) => self.notify(format!("Restart failed: {e}"), NoticeKind::Error),
                }
            }
        }
    }

    /// After a restart: the tabs come back, then the active one.
    pub(super) fn restore_tabs(&mut self, st: &RestoreState) {
        if let Some(ai) = st.ai.clone() {
            self.ai.restore(ai);
        }
        for p in &st.files {
            let _ = self.buffers.open(p);
        }
        if let Some(a) = &st.active
            && let Some(id) = self.buffers.by_path(a).map(|b| b.id)
        {
            self.buffers.activate(id);
            self.focus = Focus::Editor;
        }
        self.notify("Restarted", NoticeKind::Info);
    }

    // ---- pane widths ----

    /// Remember a width the user dragged, once the drag ends.
    pub(super) fn note_widths(&mut self, ctx: &egui::Context, tree: Option<f32>, ai: Option<f32>) {
        if ctx.input(|i| i.pointer.any_down()) {
            return;
        }
        let next = Layout { tree_width: tree.map(f32::round).or(self.layout.tree_width), ai_width: ai.map(f32::round).or(self.layout.ai_width) };
        if next != self.layout {
            // The first widths egui reports are the defaults, not a drag.
            if self.layout_seen {
                state::save_layout(&next);
            }
            self.layout = next;
        }
        self.layout_seen = true;
    }

    // ---- crash recovery ----

    /// Back up every unsaved buffer (after an internal error). Returns how many.
    pub fn save_recovery(&self) -> usize {
        let dirty: Vec<(PathBuf, String)> = self.buffers.list().iter().filter(|b| b.dirty()).map(|b| (b.path.clone(), b.text.text())).collect();
        state::save_recovery(&state::recovery_dir(&super::state_key(&self.fs, &self.root)), &dirty)
    }

    /// An internal error was caught: say so, with what was backed up.
    pub fn internal_error(&mut self, what: &str, backed_up: usize) {
        self.modal = None;
        let saved = if backed_up > 0 { format!("; unsaved work backed up ({backed_up} file{})", if backed_up == 1 { "" } else { "s" }) } else { String::new() };
        self.notify(format!("Internal error: {what}{saved}"), NoticeKind::Error);
    }

    /// Put back what a crash saved in this project, as an undoable change.
    pub(super) fn restore_recovery(&mut self) {
        let mut restored = vec![];
        for saved in state::take_recovery(&state::recovery_dir(&super::state_key(&self.fs, &self.root))) {
            if self.buffers.open(&saved.path).is_err() {
                continue;
            }
            let Some(b) = self.buffers.active_mut() else { continue };
            if b.text.text() != saved.text {
                b.text.set_text(&saved.text);
                restored.push(b.name.clone());
            }
        }
        if !restored.is_empty() {
            let undo = pretty_keys("ctrl+z", self.keymap.mac);
            self.notify(format!("Restored unsaved changes from a crash: {} ({undo} drops them)", restored.join(", ")), NoticeKind::Warn);
        }
    }

    // ---- keyboard shortcuts ----

    /// Grouped cheat sheet, two columns when the window is wide enough.
    pub(super) fn help_ui(&mut self, ui: &mut egui::Ui) {
        let mac = self.keymap.mac;
        let title = |id: &str| -> String { duet_core::commands::COMMANDS.iter().find(|(c, _)| *c == id).map(|(_, t)| t.to_string()).unwrap_or_else(|| id.to_string()) };
        // One row per command, its keys joined: "⌥1…9 / ⌘1…9".
        let keys = |layer: Layer, skip_global: bool| -> Vec<(String, String)> {
            let mut rows: Vec<(String, Vec<String>, String)> = vec![];
            for (k, id) in &self.keymap.layers[&layer] {
                if skip_global && self.keymap.layers[&Layer::Global].contains_key(k) {
                    continue;
                }
                let (key, text, group) = match id.strip_prefix("buffer.goto").and_then(|n| n.parse::<u8>().ok()) {
                    Some(2..=9) => continue,
                    Some(1) => (format!("{}…9", pretty_keys(k, mac)), "Go to tab 1–9 (9: the last)".to_string(), "buffer.goto"),
                    _ => (pretty_keys(k, mac), title(id), id.as_str()),
                };
                match rows.iter_mut().find(|r| r.0 == group) {
                    Some(r) => {
                        if !r.1.contains(&key) {
                            r.1.push(key);
                        }
                    }
                    None => rows.push((group.to_string(), vec![key], text)),
                }
            }
            rows.into_iter().map(|(_, k, t)| (k.join(" / "), t)).collect()
        };
        let owned = |rows: &[(&str, &str)]| rows.iter().map(|(k, t)| (k.to_string(), t.to_string())).collect::<Vec<_>>();
        let click = if mac { "⌘+click" } else { "Ctrl+click" };
        let mouse = owned(&[
            ("Click", "Focus a pane, place the cursor"),
            ("Drag border", "Resize panes (remembered)"),
            ("Line numbers", "Click or drag to select lines"),
            (click, "Go to definition"),
            ("Right-click", "Menu in editor, tree, AI pane"),
        ]);
        let tips = owned(&[("! cmd", "In Claude: run a shell command"), ("▎ in gutter", "Changed since last commit")]);
        let left = vec![("General", keys(Layer::Global, false)), ("Editor", keys(Layer::Editor, false))];
        let right = vec![("File tree (when focused)", keys(Layer::Tree, true)), ("AI pane (other keys go to the AI)", keys(Layer::Ai, true)), ("Mouse", mouse), ("Tips", tips)];
        let section = |ui: &mut egui::Ui, title: &str, rows: &[(String, String)]| {
            if rows.is_empty() {
                return;
            }
            ui.label(RichText::new(title).color(c(col::WARN)).size(13.0));
            for (k, t) in rows {
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(egui::vec2(170.0, 18.0), egui::Sense::hover());
                    ui.painter().with_clip_rect(r).text(r.left_center(), egui::Align2::LEFT_CENTER, k, FontId::monospace(12.5), c(col::ACCENT));
                    ui.label(RichText::new(t).size(12.5));
                });
            }
            ui.add_space(10.0);
        };
        let two = ui.available_width() > 900.0;
        let max_h = ui.ctx().content_rect().height() * 0.7;
        egui::ScrollArea::vertical().max_height(max_h).auto_shrink([false, true]).show(ui, |ui| {
            if two {
                ui.columns(2, |cols| {
                    for (t, r) in &left {
                        section(&mut cols[0], t, r);
                    }
                    for (t, r) in &right {
                        section(&mut cols[1], t, r);
                    }
                });
            } else {
                for (t, r) in left.iter().chain(&right) {
                    section(ui, t, r);
                }
            }
        });
    }

    // ---- resources ----

    pub(super) fn resources_on(&self) -> bool {
        self.resources_override.unwrap_or(self.config.status_bar.resources)
    }

    pub(super) fn toggle_resources(&mut self, ctx: &egui::Context) {
        let on = !self.resources_on();
        self.resources_override = Some(on);
        let keep = if on == self.config.status_bar.resources { String::new() } else { format!(" for this session (statusBar.resources: {on} keeps it)") };
        self.notify(format!("Resource usage {}{keep}", if on { "on" } else { "off" }), NoticeKind::Info);
        self.sync_resources(ctx);
    }

    /// Start or stop the sampler to match the setting.
    pub(super) fn sync_resources(&mut self, ctx: &egui::Context) {
        match (self.resources_on(), self.resources.is_some()) {
            (true, false) => self.resources = Some(Resources::start(ctx)),
            (false, true) => self.resources = None,
            _ => {}
        }
    }
}

// ---- resource sampling (port of app/resources.ts) ----

/// A row of the breakdown: Duet itself, or a process it started with everything under it.
#[derive(Clone, Debug, PartialEq)]
pub struct UsageRow {
    pub pid: u32,
    pub name: String,
    pub rss: u64,
    pub cpu: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Usage {
    pub me: UsageRow,
    pub children: Vec<UsageRow>,
    /// Memory in bytes, CPU % of one core.
    pub total: (u64, f32),
}

/// One process: memory in bytes and CPU % of one core since the last sample.
#[derive(Clone, Debug)]
pub struct ProcInfo {
    pub pid: u32,
    pub ppid: u32,
    pub name: String,
    pub rss: u64,
    pub cpu: f32,
}

fn subtree(procs: &[ProcInfo], p: &ProcInfo, depth: usize) -> (u64, f32) {
    let (mut rss, mut cpu) = (p.rss, p.cpu);
    if depth < 64 {
        for c in procs.iter().filter(|c| c.ppid == p.pid && c.pid != p.pid) {
            let (r, u) = subtree(procs, c, depth + 1);
            rss += r;
            cpu += u;
        }
    }
    (rss, cpu)
}

/// Group processes under `root`: the root alone, then each direct child with all its descendants,
/// biggest first.
pub fn aggregate(procs: &[ProcInfo], root: u32) -> Usage {
    let me = procs.iter().find(|p| p.pid == root);
    let me = UsageRow { pid: root, name: "duet".into(), rss: me.map_or(0, |p| p.rss), cpu: me.map_or(0.0, |p| p.cpu) };
    let mut children: Vec<UsageRow> = procs
        .iter()
        .filter(|c| c.ppid == root && c.pid != root)
        .map(|c| {
            let (rss, cpu) = subtree(procs, c, 0);
            UsageRow { pid: c.pid, name: c.name.clone(), rss, cpu }
        })
        .collect();
    children.sort_by_key(|c| std::cmp::Reverse(c.rss));
    let total = children.iter().fold((me.rss, me.cpu), |(r, u), c| (r + c.rss, u + c.cpu));
    Usage { me, children, total }
}

/// Runtimes and shells that wrap the program worth naming (`node …/typescript-language-server`).
const WRAPPERS: &[&str] = &["node", "bun", "bunx", "npx", "deno", "python", "python3", "sh", "bash", "zsh", "env"];

fn base_name(s: &str) -> String {
    Path::new(s).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| s.to_string())
}

/// A readable name for a process: the program it runs rather than `node`.
pub fn command_name(args: &[String], fallback: &str) -> String {
    let n = args.len();
    args.iter()
        .enumerate()
        .find(|(i, a)| !a.starts_with('-') && !(WRAPPERS.contains(&base_name(a).as_str()) && *i + 1 < n))
        .map(|(_, a)| base_name(a))
        .unwrap_or_else(|| fallback.to_string())
}

/// 1.2G, 340M, 900K.
pub fn format_bytes(n: u64) -> String {
    let n = n as f64;
    let (g, m) = (1024f64.powi(3), 1024f64.powi(2));
    if n >= g {
        format!("{:.1}G", n / g)
    } else if n >= m {
        format!("{}M", (n / m).round())
    } else {
        format!("{}K", (n / 1024.0).round())
    }
}

/// The breakdown shown when the status-bar segment is clicked.
pub fn describe_usage(u: &Usage) -> String {
    let rows: Vec<&UsageRow> = std::iter::once(&u.me).chain(&u.children).collect();
    let width = rows.iter().map(|r| r.name.chars().count()).max().unwrap_or(0).max(5);
    let line = |name: &str, rss: u64, cpu: f32| format!("{name:<width$}  {:>6}  {:>5}", format_bytes(rss), format!("{}%", cpu.round()));
    let mut out = vec![format!("{:<width$}  {:>6}  {:>5}", "", "memory", "cpu")];
    out.extend(rows.iter().map(|r| line(&r.name, r.rss, r.cpu)));
    out.push(line("total", u.total.0, u.total.1));
    out.push(String::new());
    out.push("CPU is % of one core.".into());
    out.push("Turn this off: “Toggle resource usage” (palette) or statusBar.resources.".into());
    out.join("\n")
}

/// CPU at or above this (% of one core) shows in red, as Doctor Mac State's 90%.
const CPU_ALERT: f32 = 90.0;

/// The status bar item: "<cpu> 3%    <memory>  1.2G", with SF Symbols' `cpu` and `memorychip`
/// on macOS (as Doctor Mac State's menu bar) and look-alike font glyphs elsewhere. The numbers
/// are monospaced and padded so the item keeps its width as they change.
pub fn usage_item(ui: &mut egui::Ui, u: &Usage) -> egui::Response {
    let num = |t: String, color| egui::Label::new(RichText::new(t).font(FontId::monospace(12.0)).color(c(color))).selectable(false);
    let icon = |ui: &mut egui::Ui, name: &str, glyph: &str| {
        // The point size of the numbers' text, as Doctor Mac State's; drawn at the screen's
        // pixel density and shown at its own size, so it stays sharp.
        let ppp = ui.ctx().pixels_per_point();
        match crate::sf_symbols::texture(ui.ctx(), name, (12.0 * ppp).round()) {
            Some(t) => {
                ui.add(egui::Image::new((t.id(), t.resolution_vec2() / ppp)).tint(c(col::HEADER_FG)));
            }
            None => {
                ui.add(egui::Label::new(RichText::new(glyph).font(FontId::monospace(13.0)).color(c(col::HEADER_FG))).selectable(false));
            }
        }
    };
    let cpu = u.total.1.round();
    let bg = ui.painter().add(egui::Shape::Noop);
    let r = ui
        .horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 3.0;
            icon(ui, "cpu", style::icon::CPU);
            // Left aligned against its icon; the padding after it keeps the memory icon in place.
            ui.add(num(format!("{:<4}", format!("{}%", cpu as u32)), if cpu >= CPU_ALERT { col::ERROR } else { col::HEADER_FG }));
            ui.add_space(4.0);
            icon(ui, "memorychip", style::icon::MEMORY);
            // format_bytes is at most 5 wide ("12.3G", "1000M").
            ui.add(num(format!("{:>5}", format_bytes(u.total.0)), col::HEADER_FG));
        })
        .response
        .interact(egui::Sense::click());
    if r.hovered() {
        ui.painter().set(bg, egui::epaint::RectShape::filled(r.rect.expand2(egui::vec2(4.0, 1.0)), 3.0, ui.visuals().widgets.hovered.weak_bg_fill));
    }
    r
}

/// Samples Duet's usage every 2 s on a thread while it is alive.
pub struct Resources {
    usage: Arc<Mutex<Option<Usage>>>,
}

impl Resources {
    pub fn start(ctx: &egui::Context) -> Self {
        let usage: Arc<Mutex<Option<Usage>>> = Arc::new(Mutex::new(None));
        let weak = Arc::downgrade(&usage);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
            let root = std::process::id();
            let Ok(mut sys) = System::new() else { return };
            let mut names: std::collections::HashMap<u32, String> = Default::default();
            loop {
                sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing().with_cpu().with_memory().with_cmd(UpdateKind::OnlyIfNotSet));
                let procs: Vec<ProcInfo> = sys
                    .processes()
                    .iter()
                    .map(|(pid, p)| {
                        let pid = pid.as_u32();
                        let ppid = p.parent().map_or(0, |pp| pp.as_u32());
                        let fallback = p.name().to_string_lossy().into_owned();
                        let name = if ppid == root {
                            let args: Vec<String> = p.cmd().iter().map(|a| a.to_string_lossy().into_owned()).collect();
                            names.entry(pid).or_insert_with(|| command_name(&args, &fallback)).clone()
                        } else {
                            fallback
                        };
                        ProcInfo { pid, ppid, name, rss: p.memory(), cpu: p.cpu_usage() }
                    })
                    .collect();
                let u = aggregate(&procs, root);
                let Some(slot) = weak.upgrade() else { return };
                if let Ok(mut s) = slot.lock() {
                    *s = Some(u);
                }
                drop(slot);
                ctx.request_repaint();
                std::thread::sleep(Duration::from_secs(2));
            }
        });
        Self { usage }
    }

    pub fn latest(&self) -> Option<Usage> {
        self.usage.lock().ok()?.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pid: u32, ppid: u32, name: &str, rss: u64, cpu: f32) -> ProcInfo {
        ProcInfo { pid, ppid, name: name.into(), rss, cpu }
    }

    #[test]
    fn groups_children_with_their_descendants() {
        let procs = vec![p(10, 1, "duet", 100, 1.0), p(11, 10, "zsh", 10, 0.0), p(12, 11, "claude", 300, 5.0), p(13, 10, "clangd", 50, 2.0), p(99, 1, "other", 999, 9.0)];
        let u = aggregate(&procs, 10);
        assert_eq!(u.me.rss, 100);
        assert_eq!(u.children.iter().map(|c| (c.name.as_str(), c.rss)).collect::<Vec<_>>(), vec![("zsh", 310), ("clangd", 50)]);
        assert_eq!(u.total, (460, 8.0));
    }

    #[test]
    fn names_skip_wrappers() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(command_name(&a(&["/usr/bin/node", "/x/typescript-language-server", "--stdio"]), "node"), "typescript-language-server");
        assert_eq!(command_name(&a(&["clangd"]), "clangd"), "clangd");
        assert_eq!(command_name(&a(&["node"]), "node"), "node");
        assert_eq!(command_name(&[], "x"), "x");
    }

    #[test]
    fn bytes_like_copane() {
        assert_eq!(format_bytes(900 * 1024), "900K");
        assert_eq!(format_bytes(340 * 1024 * 1024), "340M");
        assert_eq!(format_bytes(1_288_490_188), "1.2G");
    }
}
