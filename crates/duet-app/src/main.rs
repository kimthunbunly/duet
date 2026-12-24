//! Duet: copane as a desktop app. `duet [folder | file]`, like VS Code's `code`.
// No console window behind the app on Windows.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod ai_pane;
mod app;
mod editor_view;
mod image_view;
mod keys;
mod line_ops;
mod markdown_view;
mod os_notify;
mod remote_dialog;
mod sf_symbols;
mod style;
mod tab_fit;
mod watcher;
mod welcome;
mod updates;

use std::path::{Path, PathBuf};

/// The path with the home folder shown as ~.
pub fn short_root(p: &Path) -> String {
    duet_core::config::short_path(p)
}

/// The workspace folder and the file to open from the command line (None: no argument). A file
/// opens in its project: the nearest folder above it with a `.git`, else its own folder.
fn resolve_args() -> Result<Option<(PathBuf, Option<PathBuf>)>, String> {
    // Finder adds a process serial number argument on older macOS.
    let mut args = std::env::args().skip(1).filter(|a| !a.starts_with("-psn_"));
    let arg = args.next();
    if matches!(arg.as_deref(), Some("--version" | "-v")) {
        println!("duet {}", env!("CARGO_PKG_VERSION"));
        std::process::exit(0);
    }
    if matches!(arg.as_deref(), Some("--help" | "-h")) {
        println!("duet [folder | file | ssh://host/path]\n\nOpens the folder or the file in its project. With neither, the welcome page\n(recent folders), or the current folder when startup.welcome is false.\nssh://host/path opens a folder on a server (host as in ~/.ssh/config).");
        std::process::exit(0);
    }
    let Some(arg) = arg else { return Ok(None) };
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let target = cwd.join(arg);
    if target.is_dir() {
        return Ok(Some((target.canonicalize().map_err(|e| e.to_string())?, None)));
    }
    // A file (or a new one to create): its project is the folder with .git above it.
    let parent = target.parent().unwrap_or(&cwd).to_path_buf();
    let parent = parent.canonicalize().map_err(|_| format!("{}: no such folder", parent.display()))?;
    let file = parent.join(target.file_name().unwrap_or_default());
    let root = parent.ancestors().find(|d| d.join(".git").exists()).map(Path::to_path_buf).unwrap_or(parent);
    Ok(Some((root, Some(file))))
}

/// The window: its project tabs (each a whole workspace), or the welcome page until a folder is
/// chosen. Projects in the background keep running.
struct Shell {
    projects: Vec<app::CopaneApp>,
    active: usize,
    /// Shown when no project is open (at startup, or after the last tab closed).
    welcome: Option<welcome::Welcome>,
    /// Open Remote, over everything while it's open.
    remote: Option<remote_dialog::RemoteDialog>,
    /// Background update checks (stop when dropped).
    _updates: duet_core::update::AutoUpdate,
}

impl Shell {
    fn open(&mut self, ctx: &egui::Context, root: PathBuf) {
        if let Some(i) = self.projects.iter().position(|p| p.host().is_none() && p.root() == root) {
            self.switch(i);
            return;
        }
        self.projects.push(app::CopaneApp::new(ctx, root, None, None));
        self.switch(self.projects.len() - 1);
    }

    /// Draw Open Remote when it's open and act on what was chosen.
    fn remote_ui(&mut self, ctx: &egui::Context) {
        let Some(dialog) = &mut self.remote else { return };
        match dialog.ui(ctx) {
            Some(remote_dialog::RemoteAction::Close) => self.remote = None,
            Some(remote_dialog::RemoteAction::Open { host, root, fs }) => {
                self.remote = None;
                self.open_remote(ctx, &host, root, fs);
            }
            Some(remote_dialog::RemoteAction::Reconnected { host, fs }) => {
                self.remote = None;
                // Every project on that host takes the new connection.
                for p in self.projects.iter_mut().filter(|p| p.host() == Some(host.as_str())) {
                    p.reconnected(&fs, ctx);
                }
            }
            None => {}
        }
    }

    /// A folder on a server, over the connection Open Remote made.
    fn open_remote(&mut self, ctx: &egui::Context, host: &str, root: PathBuf, fs: std::sync::Arc<duet_core::remote::RemoteFs>) {
        if let Some(i) = self.projects.iter().position(|p| p.host() == Some(host) && p.root() == root) {
            self.switch(i);
            return;
        }
        self.welcome = None;
        self.projects.push(app::CopaneApp::new_remote(ctx, fs, root));
        self.switch(self.projects.len() - 1);
    }

    fn switch(&mut self, i: usize) {
        if i < self.projects.len() {
            self.active = i;
            self.projects[i].activated();
        }
    }
}

impl eframe::App for Shell {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if self.projects.is_empty() {
            let page = self.welcome.get_or_insert_with(|| welcome::Welcome::new(duet_core::state::load_recent(), dirs::home_dir().unwrap_or_default(), false));
            // Under Open Remote the page takes no keys: they're typed into the dialog.
            let keys = self.remote.is_none();
            let held = if keys { vec![] } else { remote_dialog::hold_keys(&ctx) };
            let act = egui::CentralPanel::default().frame(egui::Frame::new()).show(ui, |ui| page.ui(ui, env!("CARGO_PKG_VERSION"), keys)).inner;
            match act {
                Some(welcome::WelcomeAction::Open(root)) => {
                    self.welcome = None;
                    self.open(&ctx, root);
                }
                Some(welcome::WelcomeAction::OpenRemote) => self.remote = Some(remote_dialog::RemoteDialog::new()),
                Some(welcome::WelcomeAction::OpenRemoteAt { host, root }) => self.remote = Some(remote_dialog::RemoteDialog::open_at(&host, &root, &ctx)),
                Some(welcome::WelcomeAction::Quit) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                None => {}
            }
            remote_dialog::give_keys(&ctx, held);
            // A folder dropped on the welcome page opens as a project (a file: its folder).
            let dropped = ctx.input(|i| i.raw.dropped_files.first().map(|f| f.path().to_path_buf()));
            if let Some(p) = dropped.filter(|p| p.is_absolute() && self.remote.is_none()) {
                let dir = if p.is_dir() { Some(p) } else { p.parent().map(std::path::Path::to_path_buf) };
                if let Some(dir) = dir {
                    self.welcome = None;
                    self.open(&ctx, dir);
                    return;
                }
            }
            self.remote_ui(&ctx);
            return;
        }

        // Closing the window: each project with unsaved work asks in turn.
        if ctx.input(|i| i.viewport().close_requested()) && !self.projects[self.active].blocks_close() {
            if let Some(i) = self.projects.iter().position(|p| p.blocks_close()) {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.switch(i);
                self.projects[i].leave_quit(&ctx);
            } else {
                for (i, p) in self.projects.iter_mut().enumerate() {
                    if i != self.active {
                        p.shutdown();
                    }
                }
            }
        }

        // The ones behind keep running; their alerts show in front.
        let tabs: Vec<app::ProjectTab> = self.projects.iter().map(|p| p.tab()).collect();
        let mut notices = vec![];
        for (i, p) in self.projects.iter_mut().enumerate() {
            if i != self.active
                && let Some(n) = p.background_tick(&ctx)
            {
                notices.push(n);
            }
        }
        let active = self.active;
        let app = &mut self.projects[active];
        app.project_tabs = tabs;
        app.active_project = active;
        app.input_blocked = self.remote.is_some();
        let held = if app.input_blocked { remote_dialog::hold_keys(&ctx) } else { vec![] };
        for (msg, warn) in notices {
            app.notify_from_shell(msg, warn);
        }
        // An internal error must not take unsaved work down with it: back it up, say so,
        // and carry on (copane's recovery.ts).
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| eframe::App::ui(&mut *app, ui, frame)));
        if let Err(e) = r {
            let what = e.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| e.downcast_ref::<String>().cloned()).unwrap_or_else(|| "unknown error".into());
            let n = app.save_recovery();
            app.internal_error(&what, n);
        }

        // What the project asked for.
        if app.closed {
            let mut gone = self.projects.remove(active);
            gone.shutdown();
            if self.projects.is_empty() {
                self.welcome = None;
            } else {
                self.switch(active.min(self.projects.len() - 1));
            }
            ctx.request_repaint();
            return;
        }
        match self.projects[active].project_req.take() {
            Some(app::ProjectReq::Switch(i)) => self.switch(i),
            Some(app::ProjectReq::Open(root)) => self.open(&ctx, root),
            Some(app::ProjectReq::OpenRemote) => self.remote = Some(remote_dialog::RemoteDialog::new()),
            Some(app::ProjectReq::OpenRemoteAt(host, root)) => match self.projects.iter().position(|p| p.host() == Some(host.as_str()) && p.root() == root) {
                Some(i) => self.switch(i),
                None => self.remote = Some(remote_dialog::RemoteDialog::open_at(&host, &root, &ctx)),
            },
            Some(app::ProjectReq::Reconnect(host)) => self.remote = Some(remote_dialog::RemoteDialog::reconnect(&host, &ctx)),
            Some(app::ProjectReq::Close(i)) if i < self.projects.len() => {
                self.switch(i);
                self.projects[i].request_close(&ctx);
            }
            _ => {}
        }
        remote_dialog::give_keys(&ctx, held);
        self.remote_ui(&ctx);
    }
}

/// `ssh://host/abs/path` (or `ssh://host` for the home folder): a folder on a server.
fn remote_arg(arg: &str) -> Option<(String, PathBuf)> {
    let rest = arg.strip_prefix("ssh://")?;
    let (host, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    (!host.is_empty()).then(|| (host.to_string(), PathBuf::from(path)))
}

fn main() -> eframe::Result {
    // Started by ssh to ask the user something (a passphrase): ask the window, then exit.
    if let Some(code) = duet_core::remote::askpass::run_if_asked() {
        std::process::exit(code);
    }
    let remote_start = std::env::args().nth(1).as_deref().and_then(remote_arg);
    let args = if remote_start.is_some() { Ok(None) } else { resolve_args() };
    let args = match args {
        Ok(v) => v,
        Err(e) => {
            eprintln!("duet: {e}");
            std::process::exit(1);
        }
    };
    // A restart (Restart, an update) brings its folder and tabs back.
    let restored = duet_core::state::take_restore_state();
    let cwd = std::env::current_dir().unwrap_or_else(|_| dirs::home_dir().unwrap_or_default());
    let welcome_on = duet_core::config::load_config(&duet_core::config::config_read_path()).0.startup.welcome;
    let start: Result<(PathBuf, Option<PathBuf>), ()> = match (args, restored.as_ref().and_then(|r| r.root.clone())) {
        _ if remote_start.is_some() => Err(()),
        (Some(a), _) => Ok(a),
        (None, Some(root)) if root.is_dir() => Ok((root, None)),
        (None, _) if welcome_on => Err(()),
        (None, _) => Ok((cwd.clone(), None)),
    };
    let options = eframe::NativeOptions {
        // macOS: Duet draws its own title bar (DESIGN.md) under the traffic lights.
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1400.0, 900.0])
            .with_min_inner_size([720.0, 400.0])
            .with_title("Duet")
            .with_icon(eframe::icon_data::from_png_bytes(include_bytes!("../../../packaging/icon.png")).unwrap_or_default())
            .with_fullsize_content_view(true)
            .with_title_shown(false)
            .with_titlebar_shown(false),
        ..Default::default()
    };
    eframe::run_native(
        "Duet",
        options,
        Box::new(move |cc| {
            let updates = || updates::start(duet_core::config::load_config(&duet_core::config::config_read_path()).0.update, &cc.egui_ctx);
            Ok(Box::new(match start {
                Ok((root, open)) => {
                    let restored = restored.filter(|r| r.root.as_ref() == Some(&root));
                    let others = restored.as_ref().map(|r| r.projects.clone()).unwrap_or_default();
                    let mut shell = Shell { projects: vec![app::CopaneApp::new(&cc.egui_ctx, root, open, restored)], active: 0, welcome: None, remote: None, _updates: updates() };
                    // A restart brings the other project tabs back too.
                    for r in others.into_iter().filter(|r| r.is_dir()) {
                        shell.open(&cc.egui_ctx, r);
                    }
                    shell.switch(0);
                    shell
                }
                Err(()) => {
                    style::install(&cc.egui_ctx);
                    // ssh://host/path: connect (asking in the dialog), then open it; an empty path
                    // picks a folder from the home folder.
                    let remote = remote_start.map(|(host, path)| {
                        if path.as_os_str().is_empty() {
                            let mut d = remote_dialog::RemoteDialog::new();
                            d.connect_to(&host, &cc.egui_ctx);
                            d
                        } else {
                            remote_dialog::RemoteDialog::open_at(&host, &path, &cc.egui_ctx)
                        }
                    });
                    Shell { projects: vec![], active: 0, welcome: Some(welcome::Welcome::new(duet_core::state::load_recent(), cwd, true)), remote, _updates: updates() }
                }
            }))
        }),
    )
}

#[cfg(test)]
mod remote_arg_tests {
    use super::remote_arg;
    use std::path::PathBuf;

    #[test]
    fn ssh_urls() {
        assert_eq!(remote_arg("ssh://box/srv/app"), Some(("box".into(), PathBuf::from("/srv/app"))));
        assert_eq!(remote_arg("ssh://dev@10.0.0.2/home/dev"), Some(("dev@10.0.0.2".into(), PathBuf::from("/home/dev"))));
        assert_eq!(remote_arg("ssh://box"), Some(("box".into(), PathBuf::new())));
        assert_eq!(remote_arg("ssh://"), None);
        assert_eq!(remote_arg("./src"), None);
    }
}
