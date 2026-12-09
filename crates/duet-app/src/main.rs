//! Duet: copane as a desktop app. `duet [folder | file]`, like VS Code's `code`.

mod ai_pane;
mod app;
mod editor_view;
mod keys;
mod line_ops;
mod style;
mod watcher;

use std::path::{Path, PathBuf};

/// The path with the home folder shown as ~.
pub fn short_root(p: &Path) -> String {
    duet_core::config::short_path(p)
}

/// The workspace folder and the file to open from the command line. A file opens in its
/// project: the nearest folder above it with a `.git`, else its own folder.
fn resolve_args() -> Result<(PathBuf, Option<PathBuf>), String> {
    let mut args = std::env::args().skip(1);
    let arg = args.next();
    if matches!(arg.as_deref(), Some("--version" | "-v")) {
        println!("duet {}", env!("CARGO_PKG_VERSION"));
        std::process::exit(0);
    }
    if matches!(arg.as_deref(), Some("--help" | "-h")) {
        println!("duet [folder | file]\n\nOpens the folder (default: the current one) or the file in its project.");
        std::process::exit(0);
    }
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let target = arg.map(|a| cwd.join(a)).unwrap_or_else(|| cwd.clone());
    if target.is_dir() {
        return Ok((target.canonicalize().map_err(|e| e.to_string())?, None));
    }
    // A file (or a new one to create): its project is the folder with .git above it.
    let parent = target.parent().unwrap_or(&cwd).to_path_buf();
    let parent = parent.canonicalize().map_err(|_| format!("{}: no such folder", parent.display()))?;
    let file = parent.join(target.file_name().unwrap_or_default());
    let root = parent.ancestors().find(|d| d.join(".git").exists()).map(Path::to_path_buf).unwrap_or(parent);
    Ok((root, Some(file)))
}

fn main() -> eframe::Result {
    let (root, open) = match resolve_args() {
        Ok(v) => v,
        Err(e) => {
            eprintln!("duet: {e}");
            std::process::exit(1);
        }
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
    eframe::run_native("Duet", options, Box::new(move |cc| Ok(Box::new(app::CopaneApp::new(cc, root, open)))))
}
