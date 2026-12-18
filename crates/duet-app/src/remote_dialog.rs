//! Open Remote…: pick a host from `~/.ssh/config` (or type `user@host`), connect, then pick a
//! folder on the server. Connecting and listing run on threads; the dialog never waits on the
//! network.
//!
//! Keys: type to filter hosts, ↑↓ choose, Enter connects / goes into a folder, Backspace (with
//! an empty path field) goes up, Ctrl/Cmd+Enter opens the folder shown, Esc goes back or closes.

use crate::style::{self, c};
use duet_core::pfs::ProjectFs;
use duet_core::remote::askpass::Question;
use duet_core::remote::{self, ConnectError, Prompter, RemoteFs, SshHost, Step};
use duet_core::theme::ui as col;
use egui::{Align2, FontId, Frame, Key, Margin, Modifiers, Rect, RichText, Sense, Stroke, pos2, vec2};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

pub enum RemoteAction {
    /// Open this folder on this server as a project.
    Open { host: String, root: PathBuf, fs: Arc<RemoteFs> },
    /// Connected again to a host whose connection was lost: its projects take this one.
    Reconnected { host: String, fs: RemoteFs },
    Close,
}

enum ConnMsg {
    Step(Step),
    /// ssh asks something: answer on the sender (`None`: cancel).
    Ask(Question, Sender<Option<String>>),
    Done(Box<Result<RemoteFs, ConnectError>>),
}

/// A folder listing that finished on a thread.
struct Listing {
    dir: PathBuf,
    result: Result<Vec<String>, String>,
}

enum Stage {
    Hosts,
    Connecting { host: String, step: Step, rx: Receiver<ConnMsg>, ask: Option<Ask> },
    Failed { host: String, msg: String },
    Browse(Browse),
}

/// A question from ssh on screen, with what's typed so far.
struct Ask {
    q: Question,
    typed: String,
    reply: Sender<Option<String>>,
}

struct Browse {
    host: String,
    fs: Arc<RemoteFs>,
    /// The folder shown; its listing may still be on the way.
    dir: PathBuf,
    folders: Option<Result<Vec<String>, String>>,
    rx: Receiver<Listing>,
    tx: std::sync::mpsc::Sender<Listing>,
    sel: usize,
    /// The path field: a folder to go to, typed.
    typed: String,
}

impl Browse {
    fn go(&mut self, dir: PathBuf, ctx: &egui::Context) {
        self.dir = dir.clone();
        self.folders = None;
        self.sel = 0;
        self.typed = dir.display().to_string();
        let (fs, tx, ctx) = (Arc::clone(&self.fs), self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let result = fs
                .read_dir(&dir)
                .map(|es| {
                    let mut names: Vec<String> = es.into_iter().filter(|e| e.is_dir).map(|e| e.name).collect();
                    // Hidden folders after the others.
                    names.sort_by(|a, b| a.starts_with('.').cmp(&b.starts_with('.')).then_with(|| a.to_lowercase().cmp(&b.to_lowercase())));
                    names
                })
                .map_err(|e| e.to_string());
            let _ = tx.send(Listing { dir, result });
            ctx.request_repaint();
        });
    }
}

pub struct RemoteDialog {
    hosts: Vec<SshHost>,
    query: String,
    sel: usize,
    stage: Stage,
    /// What connecting is for.
    goal: Goal,
}

/// What the dialog does once connected.
#[derive(Clone, PartialEq)]
enum Goal {
    /// Pick a folder on the server.
    Browse,
    /// Hand the connection to the open projects on that host (theirs was lost).
    Reconnect,
    /// Open this folder (a recent one); browse when it's gone.
    Open(PathBuf),
}

impl RemoteDialog {
    pub fn new() -> Self {
        Self { hosts: remote::user_hosts(), query: String::new(), sel: 0, stage: Stage::Hosts, goal: Goal::Browse }
    }

    /// Connect to `host` now, then pick a folder.
    pub fn connect_to(&mut self, host: &str, ctx: &egui::Context) {
        self.connect(host.to_string(), ctx);
    }

    /// Connect to `host` and open `root` there (a recent project): ssh's questions are asked
    /// here.
    pub fn open_at(host: &str, root: &Path, ctx: &egui::Context) -> Self {
        let mut d = Self::new();
        d.goal = Goal::Open(root.to_path_buf());
        d.connect(host.to_string(), ctx);
        d
    }

    /// Connect to `host` again for projects whose connection was lost: ssh's questions are
    /// asked here, as when opening.
    pub fn reconnect(host: &str, ctx: &egui::Context) -> Self {
        let mut d = Self::new();
        d.goal = Goal::Reconnect;
        d.connect(host.to_string(), ctx);
        d
    }

    /// Hosts matching the filter.
    fn matches(&self) -> Vec<usize> {
        let q = self.query.trim().to_lowercase();
        (0..self.hosts.len()).filter(|&i| q.is_empty() || self.hosts[i].alias.to_lowercase().contains(&q) || self.hosts[i].detail().to_lowercase().contains(&q)).collect()
    }

    fn connect(&mut self, host: String, ctx: &egui::Context) {
        let (tx, rx) = channel();
        let (h, ctx2) = (host.clone(), ctx.clone());
        std::thread::spawn(move || {
            let step_tx = tx.clone();
            let c3 = ctx2.clone();
            let (ask_tx, c4) = (std::sync::Mutex::new(tx.clone()), ctx2.clone());
            let ask = move |q: Question| -> Option<String> {
                let (rtx, rrx) = channel();
                ask_tx.lock().unwrap().send(ConnMsg::Ask(q, rtx)).ok()?;
                c4.request_repaint();
                // ssh gives up on its own after a while; so does the question.
                rrx.recv_timeout(Duration::from_secs(300)).ok().flatten()
            };
            let prompter = std::env::current_exe().ok().map(|exe| Prompter { exe, ask: &ask });
            let r = remote::connect(
                &h,
                &move |s| {
                    let _ = step_tx.send(ConnMsg::Step(s));
                    c3.request_repaint();
                },
                prompter.as_ref(),
            );
            let _ = tx.send(ConnMsg::Done(Box::new(r)));
            ctx2.request_repaint();
        });
        self.stage = Stage::Connecting { host, step: Step::Connecting, rx, ask: None };
    }

    fn start_browse(&mut self, host: String, fs: RemoteFs, ctx: &egui::Context) {
        let home = fs.home_dir().unwrap_or_else(|| PathBuf::from("/"));
        let (tx, rx) = channel();
        let mut b = Browse { host, fs: Arc::new(fs), dir: home.clone(), folders: None, rx, tx, sel: 0, typed: String::new() };
        b.go(home, ctx);
        self.stage = Stage::Browse(b);
    }

    /// Draws the dialog; returns what the user chose.
    pub fn ui(&mut self, ctx: &egui::Context) -> Option<RemoteAction> {
        // Thread results first.
        let mut next: Option<Stage> = None;
        let mut browse_with: Option<(String, RemoteFs)> = None;
        match &mut self.stage {
            Stage::Connecting { host, step, rx, ask } => {
                while let Ok(m) = rx.try_recv() {
                    match m {
                        ConnMsg::Step(s) => *step = s,
                        ConnMsg::Ask(q, reply) => *ask = Some(Ask { q, typed: String::new(), reply }),
                        ConnMsg::Done(r) => match *r {
                            Ok(fs) => browse_with = Some((host.clone(), fs)),
                            Err(e) => next = Some(Stage::Failed { host: host.clone(), msg: e.to_string() }),
                        },
                    }
                }
            }
            Stage::Browse(b) => {
                while let Ok(l) = b.rx.try_recv() {
                    if l.dir == b.dir {
                        b.folders = Some(l.result);
                    }
                }
            }
            _ => {}
        }
        if let Some((host, fs)) = browse_with {
            match self.goal.clone() {
                Goal::Reconnect => return Some(RemoteAction::Reconnected { host, fs }),
                Goal::Open(root) if fs.is_dir(&root) => return Some(RemoteAction::Open { host, root, fs: Arc::new(fs) }),
                // Gone (moved, deleted): pick it again.
                Goal::Open(_) | Goal::Browse => self.start_browse(host, fs, ctx),
            }
        } else if let Some(s) = next {
            self.stage = s;
        }

        // Taken before the text fields see them: Enter acts on the list, not the field.
        let (esc, up, down, open_here, enter) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::Escape),
                i.consume_key(Modifiers::NONE, Key::ArrowUp),
                i.consume_key(Modifiers::NONE, Key::ArrowDown),
                i.consume_key(Modifiers::COMMAND, Key::Enter) || i.consume_key(Modifiers::CTRL, Key::Enter),
                i.consume_key(Modifiers::NONE, Key::Enter),
            )
        });
        let mut act = None;
        let width = 620.0f32.min(ctx.content_rect().width() - 40.0);
        egui::Area::new(egui::Id::unique("duet-remote-dialog")).order(egui::Order::Foreground).anchor(Align2::CENTER_TOP, vec2(0.0, style::TITLE_H + 12.0)).show(ctx, |ui| {
            Frame::popup(ui.style()).fill(c(col::RAISED_BG)).stroke(Stroke::new(1.0, c(col::BORDER))).corner_radius(style::RADIUS_POPUP).inner_margin(Margin::same(12)).show(ui, |ui| {
                ui.set_width(width);
                act = match &self.stage {
                    Stage::Hosts => self.hosts_ui(ui, esc, up, down, enter),
                    Stage::Connecting { .. } | Stage::Failed { .. } => self.connecting_ui(ui, esc, enter),
                    Stage::Browse(_) => self.browse_ui(ui, esc, up, down, enter, open_here),
                };
            });
        });
        act
    }

    fn title(ui: &mut egui::Ui, text: &str, sub: &str) {
        ui.horizontal(|ui| {
            ui.label(RichText::new(text).size(15.0).color(c(col::TEXT)).strong());
            ui.label(RichText::new(sub).size(12.0).color(c(col::DIM)));
        });
        ui.add_space(6.0);
    }

    fn hosts_ui(&mut self, ui: &mut egui::Ui, esc: bool, up: bool, down: bool, enter: bool) -> Option<RemoteAction> {
        if esc {
            return Some(RemoteAction::Close);
        }
        Self::title(ui, "Open Remote", "a folder on a server, over SSH");
        let before = self.query.clone();
        let id = egui::Id::unique("duet-remote-host");
        // Focus first, so the field has it while it draws: a field behind can't take it.
        ui.memory_mut(|m| m.request_focus(id));
        ui.add(egui::TextEdit::singleline(&mut self.query).id(id).hint_text("Host from ~/.ssh/config, or user@host").font(FontId::proportional(14.5)).margin(Margin::symmetric(10, 7)).desired_width(f32::INFINITY));
        if self.query != before {
            self.sel = 0;
        }
        let m = self.matches();
        if up {
            self.sel = self.sel.saturating_sub(1);
        }
        if down && self.sel + 1 < m.len() {
            self.sel += 1;
        }
        let typed = self.query.trim().to_string();
        // A typed host that isn't in the list is offered as the first row.
        let offer_typed = !typed.is_empty() && !self.hosts.iter().any(|h| h.alias == typed);
        let mut chosen: Option<String> = None;
        ui.add_space(6.0);
        if offer_typed && row(ui, &format!("Connect to {typed}"), "", m.is_empty()) {
            chosen = Some(typed.clone());
        }
        egui::ScrollArea::vertical().max_height(360.0).auto_shrink([false, true]).show(ui, |ui| {
            for (k, &i) in m.iter().enumerate() {
                let h = &self.hosts[i];
                if row(ui, &h.alias, &h.detail(), k == self.sel) {
                    chosen = Some(h.alias.clone());
                }
            }
        });
        if m.is_empty() && !offer_typed {
            ui.label(RichText::new("No hosts in ~/.ssh/config: type user@host").color(c(col::DIM)));
        }
        if enter {
            chosen = m.get(self.sel).map(|&i| self.hosts[i].alias.clone()).or_else(|| (!typed.is_empty()).then(|| typed.clone()));
        }
        ui.add_space(4.0);
        ui.label(RichText::new("Signs in with your SSH keys and agent · Linux x64 servers").size(11.5).color(c(col::DIM)));
        if let Some(h) = chosen {
            self.connect(h, ui.ctx());
        }
        None
    }

    fn connecting_ui(&mut self, ui: &mut egui::Ui, esc: bool, enter: bool) -> Option<RemoteAction> {
        match &mut self.stage {
            Stage::Connecting { host, step, ask: Some(a), .. } => {
                let _ = step;
                Self::title(ui, host, "ssh asks");
                ui.label(RichText::new(&a.q.text).color(c(col::TEXT)));
                ui.add_space(6.0);
                let id = egui::Id::unique("duet-remote-ask");
                ui.memory_mut(|m| m.request_focus(id));
                ui.add(
                    egui::TextEdit::singleline(&mut a.typed)
                        .id(id)
                        .password(a.q.secret)
                        .hint_text(if a.q.secret { "" } else { "yes" })
                        .font(FontId::proportional(14.0))
                        .margin(Margin::symmetric(8, 6))
                        .desired_width(f32::INFINITY),
                );
                ui.add_space(8.0);
                let (mut ok, mut cancel) = (enter, esc);
                ui.horizontal(|ui| {
                    ok |= style::primary_button(ui, "OK", 120.0).clicked();
                    cancel |= ui.button("Cancel").clicked();
                    ui.label(RichText::new("Sent to ssh only; Duet doesn't keep it.").size(11.5).color(c(col::DIM)));
                });
                if ok {
                    let a = self.take_ask();
                    if let Some(a) = a {
                        let _ = a.reply.send(Some(a.typed));
                    }
                } else if cancel {
                    // ssh carries on (another key, or it gives up and says why).
                    if let Some(a) = self.take_ask() {
                        let _ = a.reply.send(None);
                    }
                }
            }
            Stage::Connecting { host, step, .. } => {
                Self::title(ui, host, "");
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new(step.label()).color(c(col::TEXT)));
                });
                if esc {
                    // The thread finishes on its own; its answer is dropped.
                    if self.goal != Goal::Browse {
                        return Some(RemoteAction::Close);
                    }
                    self.stage = Stage::Hosts;
                }
            }
            Stage::Failed { host, msg } => {
                let host = host.clone();
                Self::title(ui, &host, "couldn't connect");
                ui.label(RichText::new(msg.as_str()).color(c(col::ERROR)));
                ui.add_space(8.0);
                let mut retry = enter;
                let mut back = esc;
                ui.horizontal(|ui| {
                    retry |= ui.button("Try again").clicked();
                    back |= ui.button(if self.goal != Goal::Browse { "Close" } else { "Back" }).clicked();
                });
                if back {
                    if self.goal != Goal::Browse {
                        return Some(RemoteAction::Close);
                    }
                    self.stage = Stage::Hosts;
                } else if retry {
                    self.connect(host, ui.ctx());
                }
            }
            _ => {}
        }
        None
    }

    /// The question on screen, answered: back to the spinner.
    fn take_ask(&mut self) -> Option<Ask> {
        match &mut self.stage {
            Stage::Connecting { ask, .. } => ask.take(),
            _ => None,
        }
    }

    fn browse_ui(&mut self, ui: &mut egui::Ui, esc: bool, up: bool, down: bool, enter: bool, open_here: bool) -> Option<RemoteAction> {
        let Stage::Browse(b) = &mut self.stage else { return None };
        if esc {
            self.stage = Stage::Hosts;
            return None;
        }
        let ctx = ui.ctx().clone();
        Self::title(ui, &b.host, "choose the project folder");
        let field = ui.add(egui::TextEdit::singleline(&mut b.typed).font(FontId::monospace(13.0)).margin(Margin::symmetric(8, 6)).desired_width(f32::INFINITY));
        let mut go: Option<PathBuf> = None;
        let typing = field.has_focus();
        if typing && enter {
            go = Some(remote::ssh::resolve_remote_path(&b.typed, b.fs.home_dir().as_deref()));
            field.surrender_focus();
        }
        if !typing && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Backspace)) {
            go = b.dir.parent().map(Path::to_path_buf);
        }
        ui.add_space(6.0);
        let mut into: Option<String> = None;
        let mut up_row = false;
        match &b.folders {
            None => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new("Reading the folder…").color(c(col::DIM)));
                });
            }
            Some(Err(e)) => {
                ui.label(RichText::new(e).color(c(col::ERROR)));
                if b.dir.parent().is_some() && row(ui, "..", "up a folder", true) {
                    up_row = true;
                }
            }
            Some(Ok(folders)) => {
                let n = folders.len() + usize::from(b.dir.parent().is_some());
                if up && !typing {
                    b.sel = b.sel.saturating_sub(1);
                }
                if down && !typing && b.sel + 1 < n {
                    b.sel += 1;
                }
                let has_up = b.dir.parent().is_some();
                egui::ScrollArea::vertical().max_height(360.0).auto_shrink([false, true]).show(ui, |ui| {
                    if has_up && row(ui, "..", "up a folder", b.sel == 0) {
                        up_row = true;
                    }
                    for (k, name) in folders.iter().enumerate() {
                        let i = k + usize::from(has_up);
                        if row(ui, &format!("\u{f07b}  {name}"), "", b.sel == i) {
                            into = Some(name.clone());
                        }
                    }
                });
                if folders.is_empty() {
                    ui.label(RichText::new("No folders here").color(c(col::DIM)));
                }
                if enter && !typing {
                    if has_up && b.sel == 0 {
                        up_row = true;
                    } else if let Some(name) = folders.get(b.sel - usize::from(has_up)) {
                        into = Some(name.clone());
                    }
                }
            }
        }
        if up_row {
            go = b.dir.parent().map(Path::to_path_buf);
        }
        if let Some(name) = into {
            go = Some(b.dir.join(name));
        }
        ui.add_space(8.0);
        let mut open = open_here;
        ui.horizontal(|ui| {
            let label = format!("Open {}", b.dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| b.dir.display().to_string()));
            open |= style::primary_button(ui, &label, 220.0).clicked();
            let keys = if cfg!(target_os = "macos") { "⌘⏎" } else { "Ctrl+⏎" };
            ui.label(RichText::new(format!("{keys} open · ⏎ into folder · ⌫ up · Esc back")).size(11.5).color(c(col::DIM)));
        });
        if open {
            return Some(RemoteAction::Open { host: b.host.clone(), root: b.dir.clone(), fs: b.fs.clone() });
        }
        if let Some(d) = go {
            b.go(d, &ctx);
        }
        None
    }
}

/// While the dialog is open the keyboard is its alone: take this frame's keyboard events away
/// before the window behind it draws (its fields may grab focus every frame), and give them
/// back with [`give_keys`] just before the dialog draws. Pointer events stay.
pub fn hold_keys(ctx: &egui::Context) -> Vec<egui::Event> {
    ctx.input_mut(|i| {
        let (keys, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut i.events).into_iter().partition(|e| {
            matches!(e, egui::Event::Text(_) | egui::Event::Key { .. } | egui::Event::Paste(_) | egui::Event::Copy | egui::Event::Cut | egui::Event::Ime(_))
        });
        i.events = rest;
        keys
    })
}

pub fn give_keys(ctx: &egui::Context, keys: Vec<egui::Event>) {
    if !keys.is_empty() {
        ctx.input_mut(|i| i.events.extend(keys));
    }
}

/// One selectable row: a name and a dim detail. Returns whether it was clicked.
fn row(ui: &mut egui::Ui, name: &str, detail: &str, selected: bool) -> bool {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::click());
    let rect = Rect::from_min_size(rect.min, vec2(rect.width(), 26.0));
    if selected {
        ui.painter().rect_filled(rect, style::RADIUS_CHIP, c(col::SELECTION_BG));
        if ui.input(|i| i.key_pressed(Key::ArrowDown) || i.key_pressed(Key::ArrowUp)) {
            resp.scroll_to_me(None);
        }
    } else if resp.hovered() {
        ui.painter().rect_filled(rect, style::RADIUS_CHIP, c(col::HOVER_BG));
    }
    let cy = rect.center().y;
    let w = ui.painter().text(pos2(rect.left() + 10.0, cy), Align2::LEFT_CENTER, name, FontId::proportional(13.5), c(col::TEXT)).width();
    if !detail.is_empty() {
        ui.painter().text(pos2(rect.left() + 10.0 + w + 12.0, cy), Align2::LEFT_CENTER, detail, FontId::proportional(12.0), c(col::DIM));
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(ctx: &egui::Context, d: &mut RemoteDialog, events: Vec<egui::Event>) -> Option<RemoteAction> {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1200.0, 800.0))),
            events,
            ..Default::default()
        };
        let mut act = None;
        let mut full = ctx.run_ui(input, |ui| act = d.ui(ui.ctx()));
        full.textures_delta.clear();
        act
    }

    fn key(k: Key) -> egui::Event {
        egui::Event::Key { key: k, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }
    }

    /// A connection to a helper served on a thread here.
    fn served() -> RemoteFs {
        let (to_r, to_w) = std::io::pipe().unwrap();
        let (from_r, from_w) = std::io::pipe().unwrap();
        std::thread::spawn(move || duet_core::remote::server::serve(std::io::BufReader::new(to_r), from_w, "test"));
        RemoteFs::new("box", duet_core::remote::Conn::new(from_r, to_w)).unwrap()
    }

    /// Connected for a recent folder: it opens if it's still there; otherwise it's picked again.
    #[test]
    fn a_recent_folder_opens_once_connected() {
        let ctx = egui::Context::default();
        let here = std::env::temp_dir().canonicalize().unwrap();
        for (root, opens) in [(here.clone(), true), (here.join("duet-gone-for-sure"), false)] {
            let mut d = RemoteDialog { hosts: vec![], query: String::new(), sel: 0, stage: Stage::Hosts, goal: Goal::Open(root.clone()) };
            let (tx, rx) = channel();
            tx.send(ConnMsg::Done(Box::new(Ok(served())))).unwrap();
            d.stage = Stage::Connecting { host: "box".into(), step: Step::Starting, rx, ask: None };
            match frame(&ctx, &mut d, vec![]) {
                Some(RemoteAction::Open { host, root: r, .. }) => {
                    assert!(opens);
                    assert_eq!((host.as_str(), r), ("box", root));
                }
                None => {
                    assert!(!opens);
                    assert!(matches!(d.stage, Stage::Browse(_)), "a gone folder is picked again");
                }
                _ => panic!("unexpected action"),
            }
        }
        // Reconnecting hands the connection over instead.
        let mut d = RemoteDialog { hosts: vec![], query: String::new(), sel: 0, stage: Stage::Hosts, goal: Goal::Reconnect };
        let (tx, rx) = channel();
        tx.send(ConnMsg::Done(Box::new(Ok(served())))).unwrap();
        d.stage = Stage::Connecting { host: "box".into(), step: Step::Starting, rx, ask: None };
        assert!(matches!(frame(&ctx, &mut d, vec![]), Some(RemoteAction::Reconnected { .. })));
    }

    #[test]
    fn a_passphrase_is_typed_into_the_question_and_sent() {
        let ctx = egui::Context::default();
        let mut d = RemoteDialog { hosts: vec![], query: String::new(), sel: 0, stage: Stage::Hosts, goal: Goal::Browse };
        let (tx, rx) = channel();
        let (reply_tx, reply_rx) = channel();
        tx.send(ConnMsg::Ask(Question::new("Enter passphrase for key '/k': "), reply_tx)).unwrap();
        d.stage = Stage::Connecting { host: "box".into(), step: Step::Connecting, rx, ask: None };
        frame(&ctx, &mut d, vec![]);
        frame(&ctx, &mut d, vec![]);
        for ch in ["r", "o", "1", " ", "x"] {
            frame(&ctx, &mut d, vec![egui::Event::Text(ch.into())]);
        }
        match &d.stage {
            Stage::Connecting { ask: Some(a), .. } => assert_eq!(a.typed, "ro1 x"),
            _ => panic!("left the question"),
        }
        assert!(d.query.is_empty(), "nothing went to the host filter");
        frame(&ctx, &mut d, vec![key(Key::Enter)]);
        assert_eq!(reply_rx.try_recv().unwrap(), Some("ro1 x".into()));
        assert!(matches!(d.stage, Stage::Connecting { ask: None, .. }));
        drop(tx);
    }

    #[test]
    fn a_field_behind_that_grabs_focus_gets_none_of_the_typing() {
        let ctx = egui::Context::default();
        let mut d = RemoteDialog { hosts: vec![], query: String::new(), sel: 0, stage: Stage::Hosts, goal: Goal::Browse };
        let (tx, rx) = channel();
        let (reply_tx, _reply_rx) = channel();
        tx.send(ConnMsg::Ask(Question::new("Enter passphrase for key '/k': "), reply_tx)).unwrap();
        d.stage = Stage::Connecting { host: "box".into(), step: Step::Connecting, rx, ask: None };
        let mut behind = String::new();
        for ch in ["", "", "p", "a", "s", "s"] {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1200.0, 800.0))),
                events: if ch.is_empty() { vec![] } else { vec![egui::Event::Text(ch.into())] },
                ..Default::default()
            };
            let mut full = ctx.run_ui(input, |ui| {
                // As the window does: keys held while the project draws.
                let keys = hold_keys(ui.ctx());
                egui::CentralPanel::default().show(ui, |ui| {
                    // A find bar that takes focus every frame.
                    ui.add(egui::TextEdit::singleline(&mut behind)).request_focus();
                });
                give_keys(ui.ctx(), keys);
                d.ui(ui.ctx());
            });
            full.textures_delta.clear();
        }
        assert_eq!(behind, "", "the field behind got nothing");
        match &d.stage {
            Stage::Connecting { ask: Some(a), .. } => assert_eq!(a.typed, "pass"),
            _ => panic!("left the question"),
        }
        drop(tx);
    }
}
