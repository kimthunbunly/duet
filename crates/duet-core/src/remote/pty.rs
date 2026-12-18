//! Terminals on a server: the AI agent, shells and dev servers of a remote project run there,
//! in a terminal ssh opens (`ssh -t`), on the connection Open Remote made.
//!
//! What runs on the server is a small `sh` script: go to the folder, take PATH from the user's
//! login shell (where tools like `claude` installed with npm or nvm are found), then start the
//! agent or the user's shell. It's sh whatever the login shell is, so it works the same under
//! bash, zsh or fish.

use std::path::Path;

/// What a terminal on the server runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteRun {
    /// The user's login shell.
    Shell,
    /// A program (an AI CLI) with its arguments.
    Exec { command: String, args: Vec<String> },
}

/// sh lines that set PATH as the user's interactive login shell does (.profile, .bashrc, nvm):
/// commands ssh runs get only the system's. The marker skips whatever the rc files print.
pub const LOGIN_PATH: &str = "p=$(\"${SHELL:-/bin/sh}\" -ilc 'printf \"\\n_DUET_PATH_=%s\\n\" \"$PATH\"' </dev/null 2>/dev/null | sed -n 's/^_DUET_PATH_=//p' | tail -n 1)\n[ -n \"$p\" ] && PATH=$p && export PATH\n";

/// `s` as one word for sh: single-quoted, with its own single quotes escaped.
pub fn sh_quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_./=:@%+,".contains(c)) {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// The sh script for `run` in `cwd`.
pub fn script(cwd: &Path, run: &RemoteRun) -> String {
    let mut s = String::new();
    s.push_str(&format!("cd {} || exit 1\n", sh_quote(&cwd.to_string_lossy())));
    // Colours and the program name ssh doesn't pass on (TERM it does).
    s.push_str("export COLORTERM=truecolor TERM_PROGRAM=duet\n");
    match run {
        RemoteRun::Shell => {
            s.push_str("exec \"${SHELL:-/bin/sh}\" -l\n");
        }
        RemoteRun::Exec { command, args } => {
            s.push_str(LOGIN_PATH);
            let cmd = sh_quote(command);
            let words: Vec<String> = std::iter::once(cmd.clone()).chain(args.iter().map(|a| sh_quote(a))).collect();
            s.push_str(&format!("if command -v {cmd} >/dev/null 2>&1; then exec {}; fi\n", words.join(" ")));
            s.push_str(&format!(
                "printf '\\r\\n  %s is not installed on this server (or not on its PATH).\\r\\n  Install it there, or open a terminal from + and run your AI from it.\\r\\n' {cmd}\n"
            ));
            s.push_str("exit 127\n");
        }
    }
    s
}

/// The program and arguments that open a terminal on `host` running `run` in `cwd`: ssh with a
/// terminal (`-tt`), on the shared connection, running [`script`] under sh.
pub fn ssh_command(host: &str, cwd: &Path, run: &RemoteRun) -> (String, Vec<String>) {
    ssh_run(host, cwd, run, true)
}

/// As [`ssh_command`]; `tty` false runs it on plain pipes (`-T`), for a program that speaks a
/// protocol on stdio (a language server).
pub fn ssh_run(host: &str, cwd: &Path, run: &RemoteRun, tty: bool) -> (String, Vec<String>) {
    let mut args = super::ssh::base_args();
    args.push(if tty { "-tt" } else { "-T" }.into());
    args.push("--".into());
    args.push(host.into());
    args.push(format!("sh -c {}", sh_quote(&script(cwd, run))));
    ("ssh".into(), args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn quoting() {
        assert_eq!(sh_quote("claude"), "claude");
        assert_eq!(sh_quote("/srv/my app"), "'/srv/my app'");
        assert_eq!(sh_quote("it's"), r"'it'\''s'");
        assert_eq!(sh_quote(""), "''");
        assert_eq!(sh_quote("$HOME"), "'$HOME'");
    }

    /// The script, run here by sh, with a fake login shell.
    fn run(cwd: &Path, run: &RemoteRun, shell: &Path) -> (i32, String) {
        let out = Command::new("sh").arg("-c").arg(script(cwd, run)).env("SHELL", shell).output().unwrap();
        (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned())
    }

    #[test]
    fn runs_the_program_in_the_folder_with_the_login_path() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("my project");
        let bin = d.path().join("login bin");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        // The "agent", only on the login shell's PATH: prints where it runs and its arguments.
        let agent = bin.join("agent");
        std::fs::write(&agent, "#!/bin/sh\necho \"in $(pwd)\"\nfor a; do echo \"arg <$a>\"; done\necho \"color $COLORTERM\"\n").unwrap();
        std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
        // A login shell whose rc prints noise before PATH.
        let shell = d.path().join("fakesh");
        std::fs::write(&shell, format!("#!/bin/sh\necho 'Welcome!'\nPATH=\"{}:$PATH\"\nexport PATH\nshift\nexec sh -c \"$1\"\n", bin.display())).unwrap();
        std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();

        let (code, out) = run(&dir, &RemoteRun::Exec { command: "agent".into(), args: vec!["--x".into(), "it's two words".into()] }, &shell);
        assert_eq!(code, 0, "{out}");
        assert!(out.contains(&format!("in {}", dir.display())), "{out}");
        assert!(out.contains("arg <--x>") && out.contains("arg <it's two words>"), "{out}");
        assert!(out.contains("color truecolor"), "{out}");

        let (code, out) = run(&dir, &RemoteRun::Exec { command: "no-such-ai".into(), args: vec![] }, &shell);
        assert_eq!(code, 127);
        assert!(out.contains("no-such-ai is not installed on this server"), "{out}");

        let (code, _) = run(&d.path().join("missing"), &RemoteRun::Shell, &shell);
        assert_eq!(code, 1, "a missing folder stops before anything runs");
    }

    #[test]
    fn the_ssh_command_has_a_terminal_and_the_host() {
        let (prog, args) = ssh_command("box", Path::new("/srv/app"), &RemoteRun::Shell);
        assert_eq!(prog, "ssh");
        let host_at = args.iter().position(|a| a == "box").unwrap();
        assert_eq!(args[host_at - 1], "--");
        assert!(args.contains(&"-tt".to_string()));
        assert!(args.contains(&"BatchMode=yes".to_string()));
        assert!(args.last().unwrap().starts_with("sh -c '"));
        assert!(args.last().unwrap().contains("cd /srv/app"));
    }
}
