//! Duet: copane as a desktop app. `duet [folder | file]`, like VS Code's `code`.
// No console window behind the app on Windows.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod ai_pane;
mod app;
mod editor_view;
mod keys;
mod line_ops;
mod style;
mod watcher;
mod welcome;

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
        println!("duet [folder | file]\n\nOpens the folder or the file in its project. With neither, the welcome page\n(recent folders), or the current folder when startup.welcome is false.");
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

/// The welcome page until a folder is chosen, then the editor.
enum Shell {
    Welcome(welcome::Welcome),
    App(Box<app::CopaneApp>),
}

impl eframe::App for Shell {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        match self {
            Shell::App(app) => {
                // An internal error must not take unsaved work down with it: back it up, say so,
                // and carry on (copane's recovery.ts).
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| eframe::App::ui(&mut **app, ui, frame)));
                if let Err(e) = r {
                    let what = e.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| e.downcast_ref::<String>().cloned()).unwrap_or_else(|| "unknown error".into());
                    let n = app.save_recovery();
                    app.internal_error(&what, n);
                }
            }
            Shell::Welcome(page) => {
                let ctx = ui.ctx().clone();
                let act = egui::CentralPanel::default().frame(egui::Frame::new()).show(ui, |ui| page.ui(ui, env!("CARGO_PKG_VERSION"), true)).inner;
                match act {
                    Some(welcome::WelcomeAction::Open(root)) => {
                        let _ = std::env::set_current_dir(&root);
                        *self = Shell::App(Box::new(app::CopaneApp::new(&ctx, root, None, None)));
                    }
                    Some(welcome::WelcomeAction::Quit) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                    None => {}
                }
            }
        }
    }
}

fn main() -> eframe::Result {
    let args = match resolve_args() {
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
            .with_fullsize_content_view(true)
            .with_title_shown(false)
            .with_titlebar_shown(false),
        ..Default::default()
    };
    eframe::run_native(
        "Duet",
        options,
        Box::new(move |cc| {
            Ok(Box::new(match start {
                Ok((root, open)) => {
                    let restored = restored.filter(|r| r.root.as_ref() == Some(&root));
                    Shell::App(Box::new(app::CopaneApp::new(&cc.egui_ctx, root, open, restored)))
                }
                Err(()) => {
                    style::install(&cc.egui_ctx);
                    Shell::Welcome(welcome::Welcome::new(duet_core::state::load_recent(), cwd, true))
                }
            }))
        }),
    )
}
