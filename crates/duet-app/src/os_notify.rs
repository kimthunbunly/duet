//! System notifications. On macOS they are posted as Duet (`dev.duet.app`), so they carry its
//! icon; `osascript` would post them as Script Editor. Elsewhere, and when that fails (a build
//! not installed as Duet.app), the platform command from `duet_core::ai::notify_command`.

/// Show a notification without waiting for it.
pub fn send(title: &str, body: &str) {
    let (title, body) = (title.to_string(), body.to_string());
    std::thread::spawn(move || {
        #[cfg(target_os = "macos")]
        {
            static APP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            let ours = *APP.get_or_init(|| mac_notification_sys::set_application("dev.duet.app").is_ok());
            if ours && mac_notification_sys::send_notification(&title, None, &body, None).is_ok() {
                return;
            }
        }
        if let Some(cmd) = duet_core::ai::notify_command(&title, &body) {
            let _ = std::process::Command::new(&cmd[0]).args(&cmd[1..]).status();
        }
    });
}
