//! Project tabs: several folders open in one window, each with its own tree, tabs, agents,
//! language servers and git, as copane in several terminal tabs. `main.rs` (`Shell`) owns the
//! projects; each one draws the tab strip in its title bar and asks the shell to switch, open or
//! close through `project_req`. Projects in the background keep running: their agents' alerts
//! and turn ends, file changes and git still update every frame.

use super::{CopaneApp, Leave, NoticeKind};
use crate::style::{self, RADIUS_CHIP, c, icon};
use duet_core::ai::StretchEnd;
use duet_core::theme::ui as col;
use egui::{Align2, FontId, Rect, Sense, Stroke, pos2, vec2};
use std::path::PathBuf;

/// One project as the tab strip shows it.
#[derive(Clone, Debug)]
pub struct ProjectTab {
    pub name: String,
    pub root: PathBuf,
    /// The server the project is on (None: this machine).
    pub host: Option<String>,
    /// An agent finished or waits for you.
    pub attention: Option<StretchEnd>,
    pub dirty: bool,
}

/// What a project asks of the shell.
#[derive(Clone, Debug, PartialEq)]
pub enum ProjectReq {
    Switch(usize),
    Open(PathBuf),
    /// Show Open Remote (a folder on a server over SSH).
    OpenRemote,
    /// Connect to this host and open this folder there (a recent project).
    OpenRemoteAt(String, PathBuf),
    /// Connect to this host again, asking for a passphrase if ssh needs one.
    Reconnect(String),
    /// Close the tab at this index (the shell asks that project about unsaved work first).
    Close(usize),
}

impl CopaneApp {
    pub fn tab(&self) -> ProjectTab {
        ProjectTab {
            name: {
                let name = self.root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| self.root.display().to_string());
                match self.fs.host() {
                    Some(h) => format!("{h}: {name}"),
                    None => name,
                }
            },
            root: self.root.clone(),
            host: self.fs.host().map(str::to_string),
            attention: self.ai.attention(),
            dirty: self.buffers.has_dirty(),
        }
    }

    pub fn root(&self) -> &std::path::Path {
        &self.root
    }

    /// The server the project is on (None: this machine).
    pub fn host(&self) -> Option<&str> {
        self.fs.host()
    }

    /// Unsaved work that hasn't been settled by the quit question.
    pub fn blocks_close(&self) -> bool {
        self.buffers.has_dirty() && !self.allow_close
    }

    /// The shell made this project the visible one.
    pub fn activated(&mut self) {
        self.title.clear();
    }

    /// Quit the window (asking about this project's unsaved work first).
    pub fn leave_quit(&mut self, ctx: &egui::Context) {
        self.leave(Leave::Quit, ctx);
    }

    pub fn notify_from_shell(&mut self, msg: String, warn: bool) {
        self.notify(msg, if warn { NoticeKind::Warn } else { NoticeKind::Info });
    }

    /// Ask about unsaved work, then close this project's tab.
    pub fn request_close(&mut self, ctx: &egui::Context) {
        self.leave(Leave::CloseProject, ctx);
    }

    /// Every frame while another project is in front: what keeps a project alive. Returns a
    /// notice for the visible project (an agent finished, or waits).
    pub fn background_tick(&mut self, ctx: &egui::Context) -> Option<(String, bool)> {
        self.link_tick(ctx);
        self.handle_fs_changes();
        self.review_tick(ctx);
        self.git_tick();
        self.lsp_tick();
        self.format_tick();
        let focused = ctx.input(|i| i.viewport().focused.unwrap_or(true));
        let out = self.ai.tick_hidden(focused);
        if out.turn_end {
            self.rv.turns.end();
            self.rv.review.take(&self.rv.turns);
        }
        out.notice.map(|(msg, warn)| (format!("{}: {msg}", self.tab().name), warn))
    }

    /// Stop what this project started: agents, servers; review state saved.
    pub fn shutdown(&mut self) {
        let root = self.root.clone();
        self.rv.save_now(&root);
        self.ai.shutdown();
        self.lsp.mgr.shutdown();
    }

    pub(super) fn project_command(&mut self, id: &str, ctx: &egui::Context) -> bool {
        let n = self.project_tabs.len().max(1);
        let i = self.active_project;
        match id {
            "project.next" | "project.prev" => {
                if n < 2 {
                    self.notify("One project open: Open a folder in a new project tab adds another", NoticeKind::Info);
                } else {
                    let next = if id == "project.next" { (i + 1) % n } else { (i + n - 1) % n };
                    self.project_req = Some(ProjectReq::Switch(next));
                }
            }
            "project.open" => self.open_recent_page(true),
            "project.openRemote" => self.project_req = Some(ProjectReq::OpenRemote),
            "project.reconnect" => self.reconnect_command(),
            "project.close" => self.request_close(ctx),
            _ => return false,
        }
        true
    }

    /// The strip of project tabs at the left of the title bar. Returns its right edge.
    pub(super) fn project_strip(&mut self, ui: &mut egui::Ui) -> f32 {
        let tabs = if self.project_tabs.is_empty() { vec![self.tab()] } else { self.project_tabs.clone() };
        let single = tabs.len() == 1;
        let mut req = None;
        let mut x = ui.max_rect().left();
        let cy = ui.max_rect().center().y;
        let max_w = if single { 260.0 } else { (ui.max_rect().width() * 0.5 / tabs.len() as f32).clamp(90.0, 200.0) };
        for (i, t) in tabs.iter().enumerate() {
            let active = i == self.active_project;
            let label = if single { format!("{}  {}", t.name, icon::CHEVRON_DOWN) } else { t.name.clone() };
            let g = ui.painter().layout_no_wrap(label.clone(), FontId::proportional(12.5), c(col::TEXT));
            let w = (g.size().x + 44.0 + if single { 0.0 } else { 16.0 }).min(max_w);
            let r = Rect::from_min_size(pos2(x, cy - 13.0), vec2(w, 26.0));
            let resp = ui.interact(r, ui.scope_id().with(("project-tab", i)), Sense::click());
            let place = match &t.host {
                Some(h) => format!("{h}:{}", t.root.display()),
                None => crate::short_root(&t.root),
            };
            let tip = format!("{place}{}", if single { "\nOpen another folder" } else { "" });
            let resp = resp.on_hover_text(tip);
            let p = ui.painter();
            if active && !single {
                p.rect(r, RADIUS_CHIP, c(col::RAISED_BG), Stroke::new(1.0, c(col::BORDER)), egui::StrokeKind::Inside);
            } else if resp.hovered() {
                p.rect_filled(r, RADIUS_CHIP, c(col::HOVER_BG));
            }
            // Folder icon, or the agent's call for attention.
            let (glyph, gc) = match t.attention {
                Some(StretchEnd::Waiting) if !active => ("●", c(col::WARN)),
                Some(_) if !active => ("●", c(col::OK)),
                _ => (icon::FOLDER, c(col::ICON_FOLDER)),
            };
            p.text(pos2(r.left() + 10.0, cy), Align2::LEFT_CENTER, glyph, FontId::monospace(13.0), gc);
            let text_right = if single { r.right() - 8.0 } else { r.right() - 24.0 };
            let clip = Rect::from_min_max(pos2(r.left() + 28.0, r.top()), pos2(text_right, r.bottom()));
            let fg = if active { c(col::TEXT) } else { c(col::DIM) };
            let dirty = if t.dirty && !single { "● " } else { "" };
            p.with_clip_rect(clip).text(pos2(r.left() + 28.0, cy), Align2::LEFT_CENTER, format!("{dirty}{label}"), FontId::proportional(12.5), fg);
            // × on hover (or on the active tab).
            let mut closed = false;
            if !single && (resp.hovered() || active) {
                let xr = Rect::from_center_size(pos2(r.right() - 13.0, cy), vec2(18.0, 18.0));
                let xresp = ui.interact(xr, ui.scope_id().with(("project-x", i)), Sense::click()).on_hover_text("Close this project tab");
                if xresp.hovered() {
                    ui.painter().rect_filled(xr, style::RADIUS_CONTROL, c(col::HOVER_BG));
                }
                ui.painter().text(xr.center(), Align2::CENTER_CENTER, icon::CLOSE, FontId::monospace(12.0), c(col::DIM));
                if xresp.clicked() {
                    req = Some(ProjectReq::Close(i));
                    closed = true;
                }
            }
            if !closed && resp.clicked() {
                if active {
                    self.open_recent_page(false);
                } else {
                    req = Some(ProjectReq::Switch(i));
                }
            }
            if !closed && resp.middle_clicked() && !single {
                req = Some(ProjectReq::Close(i));
            }
            x = r.right() + 4.0;
        }
        // + : another project in a new tab.
        let keys = self.keymap.shortcut_for("project.open").map(|s| format!(" ({s})")).unwrap_or_default();
        let pr = Rect::from_min_size(pos2(x + 2.0, cy - 12.0), vec2(24.0, 24.0));
        let presp = ui.interact(pr, ui.scope_id().with("project-add"), Sense::click()).on_hover_text(format!("Open a folder in a new project tab{keys}"));
        if presp.hovered() {
            ui.painter().rect_filled(pr, style::RADIUS_CONTROL, c(col::HOVER_BG));
        }
        ui.painter().text(pr.center(), Align2::CENTER_CENTER, icon::ADD, FontId::monospace(13.0), c(col::DIM));
        if presp.clicked() {
            self.open_recent_page(true);
        }
        if req.is_some() {
            self.project_req = req;
        }
        pr.right()
    }

    /// The welcome page over the editor: pick a folder for this tab, or for a new one.
    pub(super) fn open_recent_page(&mut self, new_tab: bool) {
        let open: Vec<(Option<String>, PathBuf)> =
            if self.project_tabs.is_empty() { vec![(self.fs.host().map(str::to_string), self.root.clone())] } else { self.project_tabs.iter().map(|t| (t.host.clone(), t.root.clone())).collect() };
        let list = duet_core::state::load_recent().into_iter().filter(|r| !open.contains(&(r.host.clone(), r.path.clone()))).collect();
        self.recent_page = Some(crate::welcome::Welcome::new(list, self.root.clone(), false));
        self.recent_new_tab = new_tab;
    }
}
