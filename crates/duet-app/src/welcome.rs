//! The welcome page (port of copane's `app/Welcome.tsx`): shown when Duet starts without a folder
//! (`startup.welcome`), and over the editor for Open Recent Folder (Ctrl+Alt+O). Recent folders
//! with their branch and when they were opened, Open folder… (the system's folder dialog stands in
//! for copane's terminal folder browser), and the folder Duet was started in. Your home folder or
//! / takes a second go, after a warning: the AI would get all of it.
//!
//! Keys as copane: ↑↓ (or k j), PgUp/PgDn, Enter opens, Delete removes from the list, o browses,
//! . opens the current folder, 1–9 open that row, Esc quits (or goes back over the editor).
//! r: Open Remote (a folder on a server over SSH).

use crate::style::{self, c};
use duet_core::config::short_path;
use duet_core::state::{self, RecentFolder};
use duet_core::theme::ui as col;
use egui::{Align2, FontId, Key, Rect, Sense, pos2, vec2};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub enum WelcomeAction {
    Open(PathBuf),
    /// A recent folder on a server: connect, then open it.
    OpenRemoteAt { host: String, root: PathBuf },
    /// Open Remote: a folder on a server over SSH.
    OpenRemote,
    Quit,
}

pub struct Welcome {
    recent: Vec<RecentFolder>,
    branches: HashMap<PathBuf, String>,
    cwd: PathBuf,
    home: PathBuf,
    /// Offer "Open current folder" (not over the editor, where it is open already).
    here: bool,
    sel: usize,
    top: usize,
    /// A too-big folder clicked once: the next open goes ahead.
    pending: Option<PathBuf>,
}

/// The branch checked out in a folder, from `.git/HEAD` (a detached HEAD shows its short sha).
fn branch_of(dir: &Path) -> Option<String> {
    let head = std::fs::read_to_string(dir.join(".git").join("HEAD")).ok()?;
    for line in head.lines() {
        if let Some(b) = line.strip_prefix("ref: refs/heads/") {
            return Some(b.trim().to_string());
        }
    }
    let t = head.trim();
    (!t.is_empty()).then(|| t.chars().take(7).collect())
}

impl Welcome {
    pub fn new(recent: Vec<RecentFolder>, cwd: PathBuf, here: bool) -> Self {
        // Read from this machine's disk: not for a server's folders.
        let branches = recent.iter().filter(|r| r.host.is_none()).filter_map(|r| Some((r.path.clone(), branch_of(&r.path)?))).collect();
        Self { recent, branches, cwd, home: dirs::home_dir().unwrap_or_default(), here, sel: 0, top: 0, pending: None }
    }

    fn too_big(&self, p: &Path) -> bool {
        p == self.home || p == Path::new("/")
    }

    /// Open the recent entry `i`.
    fn open_recent(&mut self, i: usize) -> Option<WelcomeAction> {
        let r = self.recent.get(i)?.clone();
        match r.host {
            Some(host) => Some(WelcomeAction::OpenRemoteAt { host, root: r.path }),
            None => self.open(r.path),
        }
    }

    fn open(&mut self, p: PathBuf) -> Option<WelcomeAction> {
        if self.too_big(&p) && self.pending.as_deref() != Some(&p) {
            self.pending = Some(p);
            return None;
        }
        Some(WelcomeAction::Open(p))
    }

    fn browse(&mut self) -> Option<WelcomeAction> {
        let dir = rfd::FileDialog::new().set_directory(&self.cwd).pick_folder()?;
        self.open(dir)
    }

    fn open_here(&mut self) -> Option<WelcomeAction> {
        // Started in ~ (or /): browse it rather than open all of it.
        if self.too_big(&self.cwd.clone()) { self.browse() } else { self.open(self.cwd.clone()) }
    }

    fn forget(&mut self, i: usize) {
        if i >= self.recent.len() {
            return;
        }
        let r = self.recent.remove(i);
        state::forget_recent(r.host.as_deref(), &r.path);
        self.sel = i.min(self.recent.len().saturating_sub(1));
    }

    fn move_to(&mut self, i: isize, list_h: usize) {
        if self.recent.is_empty() {
            return;
        }
        self.sel = i.clamp(0, self.recent.len() as isize - 1) as usize;
        if self.sel < self.top {
            self.top = self.sel;
        } else if self.sel >= self.top + list_h {
            self.top = self.sel + 1 - list_h;
        }
    }

    fn label(&self, p: &Path) -> String {
        if p == self.home { "~".into() } else { short_path(p) }
    }

    /// Draws the page over `ui`'s whole area. Keys are taken only when `keys` (no other dialog on top).
    pub fn ui(&mut self, ui: &mut egui::Ui, version: &str, keys: bool) -> Option<WelcomeAction> {
        let area = ui.available_rect_before_wrap();
        ui.painter().rect_filled(area, 0.0, c(col::BG));
        let row_h = 28.0;
        let width = 640.0f32.min(area.width() - 32.0).max(320.0);
        let list_h = (((area.height() - 330.0) / row_h).floor() as usize).clamp(1, self.recent.len().max(1));
        let mut act = None;

        if keys {
            let sel = self.sel as isize;
            let (up, down, pgup, pgdn, enter, del, esc) = ui.input_mut(|i| {
                (
                    i.consume_key(Default::default(), Key::ArrowUp) || i.consume_key(Default::default(), Key::K),
                    i.consume_key(Default::default(), Key::ArrowDown) || i.consume_key(Default::default(), Key::J),
                    i.consume_key(Default::default(), Key::PageUp),
                    i.consume_key(Default::default(), Key::PageDown),
                    i.consume_key(Default::default(), Key::Enter),
                    i.consume_key(Default::default(), Key::Delete) || i.consume_key(Default::default(), Key::Backspace),
                    i.consume_key(Default::default(), Key::Escape),
                )
            });
            let typed: String = ui.input(|i| i.events.iter().filter_map(|e| if let egui::Event::Text(t) = e { Some(t.clone()) } else { None }).collect());
            if esc {
                return Some(WelcomeAction::Quit);
            }
            if up {
                self.move_to(sel - 1, list_h);
            } else if down {
                self.move_to(sel + 1, list_h);
            } else if pgup {
                self.move_to(sel - list_h as isize, list_h);
            } else if pgdn {
                self.move_to(sel + list_h as isize, list_h);
            } else if enter {
                act = if self.recent.is_empty() { self.browse() } else { self.open_recent(self.sel) };
            } else if del {
                self.forget(self.sel);
            }
            for ch in typed.chars() {
                match ch {
                    'o' => act = self.browse(),
                    'r' => act = Some(WelcomeAction::OpenRemote),
                    '.' if self.here => act = self.open_here(),
                    '1'..='9' => {
                        act = self.open_recent(ch as usize - '1' as usize).or(act);
                    }
                    _ => {}
                }
            }
        }

        let card_h = 200.0 + list_h as f32 * row_h + if self.pending.is_some() { 22.0 } else { 0.0 };
        let card = Rect::from_center_size(area.center() - vec2(0.0, 14.0), vec2(width, card_h));
        let p = ui.painter().clone();
        p.rect(card, style::RADIUS_POPUP, c(col::PANEL_BG), egui::Stroke::new(1.0, c(col::BORDER)), egui::StrokeKind::Inside);
        let x = card.left() + 24.0;
        let mut y = card.top() + 22.0;
        let w = p.text(pos2(x, y), Align2::LEFT_TOP, "◆ Duet", FontId::proportional(20.0), c(col::ACCENT)).width();
        p.text(pos2(x + w + 10.0, y + 6.0), Align2::LEFT_TOP, format!("v{version}"), FontId::proportional(12.0), c(col::DIM));
        y += 32.0;
        p.text(pos2(x, y), Align2::LEFT_TOP, "A code editor with your AI beside it. Open a project to start.", FontId::proportional(13.0), c(col::DIM));
        y += 22.0;
        if let Some(pend) = &self.pending {
            let what = if pend == Path::new("/") { "/ is the whole disk".to_string() } else { format!("{} is your whole home folder", self.label(pend)) };
            p.text(pos2(x, y), Align2::LEFT_TOP, format!("⚠ {what}: the AI would get all of it. Open it again to go ahead, or pick a project."), FontId::proportional(12.0), c(col::WARN));
            y += 22.0;
        }
        y += 10.0;

        // Buttons.
        let mut bx = x;
        let button = |ui: &mut egui::Ui, label: &str, key: &str, strong: bool, bx: &mut f32| {
            let g = ui.painter().layout_no_wrap(format!("{label}   {key}"), FontId::proportional(13.0), c(col::TEXT));
            let r = Rect::from_min_size(pos2(*bx, y), vec2(g.size().x + 28.0, 30.0));
            let resp = ui.interact(r, ui.scope_id().with(("welcome-btn", label.to_string())), Sense::click());
            let bg = if strong { c(col::ACCENT_DIM) } else if resp.hovered() { c(col::HOVER_BG) } else { c(col::RAISED_BG) };
            ui.painter().rect_filled(r, style::RADIUS_CONTROL, bg);
            let lw = ui.painter().text(pos2(r.left() + 14.0, r.center().y), Align2::LEFT_CENTER, label, FontId::proportional(13.0), c(col::TEXT)).width();
            ui.painter().text(pos2(r.left() + 14.0 + lw + 10.0, r.center().y), Align2::LEFT_CENTER, key, FontId::proportional(12.0), c(col::DIM));
            *bx = r.right() + 12.0;
            resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
        };
        if button(ui, "Open folder…", "o", true, &mut bx) {
            act = self.browse();
        }
        if button(ui, "Open remote…", "r", false, &mut bx) {
            act = Some(WelcomeAction::OpenRemote);
        }
        if self.here {
            let at_home = self.too_big(&self.cwd);
            let name = self.cwd.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| self.cwd.display().to_string());
            let label = if at_home { format!("Browse {}", self.label(&self.cwd)) } else { format!("Open {name}") };
            if button(ui, &label, ".", false, &mut bx) {
                act = self.open_here();
            }
        }
        y += 48.0;

        // Recent folders.
        p.text(pos2(x, y), Align2::LEFT_TOP, "RECENT", FontId::proportional(11.5), c(col::HEADER_FG));
        let shown = self.recent.len().min(self.top + list_h) - self.top.min(self.recent.len());
        if self.recent.len() > list_h {
            p.text(pos2(card.right() - 24.0, y), Align2::RIGHT_TOP, format!("{}–{} of {}", self.top + 1, self.top + shown, self.recent.len()), FontId::proportional(11.5), c(col::DIM));
        }
        y += 22.0;
        let list_rect = Rect::from_min_size(pos2(card.left() + 12.0, y), vec2(width - 24.0, list_h as f32 * row_h));
        // Scrolling the list.
        let list_resp = ui.interact(list_rect, ui.scope_id().with("welcome-list"), Sense::hover());
        if list_resp.hovered() {
            let dy = ui.input(|i| i.smooth_scroll_delta.y);
            if dy.abs() > 0.5 {
                let max_top = self.recent.len().saturating_sub(list_h);
                self.top = if dy > 0.0 { self.top.saturating_sub(1) } else { (self.top + 1).min(max_top) };
            }
        }
        if self.recent.is_empty() {
            p.text(pos2(x, y + 4.0), Align2::LEFT_TOP, "Nothing yet: folders you open show up here.", FontId::proportional(13.0), c(col::DIM));
        }
        let now = state::now_ms();
        let name_w = 200.0f32;
        let mut forget = None;
        for i in self.top..self.top + shown {
            let r = self.recent[i].clone();
            let row = Rect::from_min_size(pos2(list_rect.left(), y + (i - self.top) as f32 * row_h), vec2(list_rect.width(), row_h - 2.0));
            let resp = ui.interact(row, ui.scope_id().with(("welcome-row", i)), Sense::click());
            if resp.hovered() && ui.input(|inp| inp.pointer.delta() != egui::Vec2::ZERO) {
                self.sel = i;
            }
            let on = i == self.sel;
            if on {
                p.rect_filled(row, style::RADIUS_CHIP, c(col::SELECTION_BG));
            }
            let cy = row.center().y;
            if i < 9 {
                p.text(pos2(row.left() + 10.0, cy), Align2::LEFT_CENTER, (i + 1).to_string(), FontId::monospace(12.0), if on { c(col::ACCENT) } else { c(col::DIM) });
            }
            let name = r.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| r.path.display().to_string());
            p.text(pos2(row.left() + 32.0, cy), Align2::LEFT_CENTER, &name, FontId::proportional(13.5), if on { c(col::TEXT) } else { c(col::TEXT).gamma_multiply(0.9) });
            let parent = match &r.host {
                Some(h) => format!("{h}:{}", r.path.parent().map(|d| d.display().to_string()).unwrap_or_default()),
                None => r.path.parent().map(|d| self.label(d)).unwrap_or_default(),
            };
            let right_edge = row.right() - 34.0;
            let ago = state::ago(r.opened_at, now);
            let ago_w = p.text(pos2(right_edge, cy), Align2::RIGHT_CENTER, &ago, FontId::proportional(12.0), c(col::DIM)).width();
            let mut text_right = right_edge - ago_w - 16.0;
            if let Some(b) = self.branches.get(&r.path) {
                let b = if b.chars().count() > 18 { format!("{}…", b.chars().take(17).collect::<String>()) } else { b.clone() };
                let bw = p.text(pos2(text_right, cy), Align2::RIGHT_CENTER, format!("\u{e725} {b}"), FontId::proportional(12.0), c(col::OK)).width();
                text_right -= bw + 16.0;
            }
            let dir_left = row.left() + 32.0 + name_w;
            if text_right > dir_left + 20.0 {
                let clip = Rect::from_min_max(pos2(dir_left, row.top()), pos2(text_right, row.bottom()));
                ui.painter().with_clip_rect(clip).text(pos2(dir_left, cy), Align2::LEFT_CENTER, &parent, FontId::proportional(12.5), c(col::DIM));
            }
            // Remove from the list: on the row under the pointer or the selection.
            if on || resp.hovered() {
                let xr = Rect::from_center_size(pos2(row.right() - 14.0, cy), vec2(22.0, 22.0));
                let xresp = ui.interact(xr, ui.scope_id().with(("welcome-x", i)), Sense::click()).on_hover_text("Remove from the list");
                if xresp.hovered() {
                    p.rect_filled(xr, style::RADIUS_CONTROL, c(col::ACCENT_DIM));
                }
                p.text(xr.center(), Align2::CENTER_CENTER, "×", FontId::proportional(15.0), c(col::ERROR));
                if xresp.clicked() {
                    forget = Some(i);
                    continue;
                }
            }
            if resp.clicked() {
                act = self.open_recent(i);
            }
        }
        if let Some(i) = forget {
            self.forget(i);
        }
        let more = self.recent.len().saturating_sub(self.top + shown);
        if more > 0 {
            p.text(pos2(x + 20.0, list_rect.bottom() + 2.0), Align2::LEFT_TOP, format!("↓ {more} more (scroll)"), FontId::proportional(12.0), c(col::DIM));
        }

        // Hints under the card; the ones with an action are buttons too.
        let mut hx = card.left() + 4.0;
        let hy = card.bottom() + 14.0;
        let at_home = self.too_big(&self.cwd);
        let mut hints: Vec<(&str, String, u8)> = vec![("↑↓", "choose".into(), 0), ("⏎", "open".into(), 0), ("Del", "remove".into(), 1), ("o", "browse".into(), 2)];
        if self.here {
            hints.push((".", if at_home { format!("browse {}", self.label(&self.cwd)) } else { "this folder".into() }, 3));
        }
        hints.push(("Esc", if self.here { "quit".into() } else { "back".into() }, 4));
        for (key, what, action) in hints {
            let kg = p.layout_no_wrap(key.to_string(), FontId::proportional(12.0), c(col::HEADER_FG));
            let wg = p.layout_no_wrap(format!(" {what}"), FontId::proportional(12.0), c(col::DIM));
            let r = Rect::from_min_size(pos2(hx, hy), vec2(kg.size().x + wg.size().x, 18.0));
            let resp = ui.interact(r, ui.scope_id().with(("welcome-hint", key)), if action > 0 { Sense::click() } else { Sense::hover() });
            p.galley(r.left_top(), kg.clone(), c(col::HEADER_FG));
            p.galley(r.left_top() + vec2(kg.size().x, 0.0), wg, c(col::DIM));
            if resp.clicked() {
                act = match action {
                    1 => {
                        self.forget(self.sel);
                        None
                    }
                    2 => self.browse(),
                    3 => self.open_here(),
                    4 => Some(WelcomeAction::Quit),
                    _ => None,
                };
            }
            hx = r.right() + 18.0;
        }
        act
    }
}
