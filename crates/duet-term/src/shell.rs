//! Shell integration: the user's shell, started so that it marks its prompts and commands with
//! OSC 133 (`ESC ] 133 ; A/C/D[;code] BEL`), and the scanner that reads those marks from the PTY
//! output (alacritty_terminal ignores them). A tab then knows when a command starts and ends, and
//! how it ended, like VS Code's and iTerm2's shell integration.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// One OSC 133 mark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mark {
    /// `A`: the prompt is being drawn.
    Prompt,
    /// `C`: a command started.
    Start,
    /// `D[;code]`: the command finished.
    Done(Option<i32>),
}

/// Finds OSC 133 marks in a byte stream that arrives in chunks of any size.
#[derive(Default)]
pub(crate) struct Osc133 {
    state: State,
    buf: Vec<u8>,
    /// The OSC is longer than any mark: not one of ours, skipped to its end.
    skip: bool,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum State {
    #[default]
    Ground,
    Esc,
    Osc,
    OscEsc,
}

const MAX_MARK: usize = 32;

impl Osc133 {
    pub(crate) fn feed(&mut self, bytes: &[u8], out: &mut Vec<Mark>) {
        for &b in bytes {
            self.state = match self.state {
                State::Ground => {
                    if b == 0x1b {
                        State::Esc
                    } else {
                        State::Ground
                    }
                }
                State::Esc => match b {
                    b']' => {
                        self.buf.clear();
                        self.skip = false;
                        State::Osc
                    }
                    0x1b => State::Esc,
                    _ => State::Ground,
                },
                State::Osc => match b {
                    0x07 => {
                        self.finish(out);
                        State::Ground
                    }
                    0x1b => State::OscEsc,
                    0x18 | 0x1a => State::Ground,
                    _ => {
                        if self.buf.len() < MAX_MARK {
                            self.buf.push(b);
                        } else {
                            self.skip = true;
                        }
                        State::Osc
                    }
                },
                State::OscEsc => match b {
                    b'\\' => {
                        self.finish(out);
                        State::Ground
                    }
                    b']' => {
                        self.buf.clear();
                        self.skip = false;
                        State::Osc
                    }
                    0x1b => State::Esc,
                    _ => State::Ground,
                },
            };
        }
    }

    fn finish(&mut self, out: &mut Vec<Mark>) {
        if self.skip {
            return;
        }
        if let Some(m) = parse(&self.buf) {
            out.push(m);
        }
    }
}

fn parse(osc: &[u8]) -> Option<Mark> {
    let rest = osc.strip_prefix(b"133;")?;
    let text = std::str::from_utf8(rest).ok()?;
    let mut parts = text.split(';');
    match parts.next()? {
        "A" => Some(Mark::Prompt),
        "C" => Some(Mark::Start),
        "D" => Some(Mark::Done(parts.next().and_then(|c| c.trim().parse().ok()))),
        _ => None,
    }
}

/// How to start the user's shell in a tab: program, arguments and extra environment.
pub struct ShellCommand {
    pub program: String,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
}

/// The user's login shell, with Duet's OSC 133 hooks when it is zsh, bash or fish (and
/// `DUET_NO_SHELL_INTEGRATION` isn't set). Otherwise the plain login shell.
pub fn shell_command() -> ShellCommand {
    if std::env::var_os("DUET_NO_SHELL_INTEGRATION").is_some() {
        return ShellCommand { program: crate::user_shell(), args: vec!["-l".into()], env: HashMap::new() };
    }
    for_shell(&crate::user_shell())
}

fn for_shell(shell: &str) -> ShellCommand {
    let shell = shell.to_string();
    let plain = || ShellCommand { program: shell.clone(), args: vec!["-l".into()], env: HashMap::new() };
    let name = Path::new(&shell).file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
    let Some(dir) = scripts_dir() else { return plain() };
    let made = match name.as_str() {
        "zsh" => zsh(&shell, &dir),
        "bash" => bash(&shell, &dir),
        "fish" => fish(&shell, &dir),
        _ => None,
    };
    made.unwrap_or_else(plain)
}

fn scripts_dir() -> Option<PathBuf> {
    #[cfg(unix)]
    let user = unsafe { libc::getuid() }.to_string();
    #[cfg(not(unix))]
    let user = "user".to_string();
    let dir = std::env::temp_dir().join(format!("duet-shell-{user}"));
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

/// Writes `text` to `path` unless it already holds it.
fn put(path: &Path, text: &str) -> Option<()> {
    if std::fs::read_to_string(path).ok().as_deref() != Some(text) {
        std::fs::write(path, text).ok()?;
    }
    Some(())
}

// zsh: ZDOTDIR points at Duet's folder, whose startup files source the user's own (from their
// ZDOTDIR, or $HOME) and then add the hooks; the last one puts ZDOTDIR back.
const ZSH_SOURCE: &str = r#"__duet_src() { ZDOTDIR=$__duet_user; [[ -f $ZDOTDIR/$1 ]] && source $ZDOTDIR/$1; __duet_user=$ZDOTDIR; ZDOTDIR=$__duet_dir; }"#;

const ZSH_RC_HOOKS: &str = r#"
if [[ $HISTFILE == $__duet_dir/.zsh_history ]]; then HISTFILE=$__duet_user/.zsh_history; fi
__duet_precmd() {
  local ret=$?
  if [[ -n $__duet_ran ]]; then printf '\e]133;D;%s\a' $ret; fi
  __duet_ran=
  printf '\e]133;A\a'
}
__duet_preexec() { __duet_ran=1; printf '\e]133;C\a'; }
precmd_functions=(__duet_precmd ${precmd_functions[@]})
preexec_functions+=(__duet_preexec)
"#;

fn zsh(shell: &str, dir: &Path) -> Option<ShellCommand> {
    let zdir = dir.join("zsh");
    std::fs::create_dir_all(&zdir).ok()?;
    let zd = zdir.to_string_lossy();
    let env_file = format!(
        "__duet_dir={zd:?}\n__duet_user=${{DUET_USER_ZDOTDIR:-$HOME}}\n{ZSH_SOURCE}\n__duet_src .zshenv\n"
    );
    put(&zdir.join(".zshenv"), &env_file)?;
    put(&zdir.join(".zprofile"), "__duet_src .zprofile\n")?;
    put(&zdir.join(".zshrc"), &format!("__duet_src .zshrc\n{ZSH_RC_HOOKS}"))?;
    // The last file a login shell reads: ZDOTDIR goes back to what the user had.
    let login = r#"__duet_src .zlogin
if [[ -n $DUET_USER_ZDOTDIR ]]; then ZDOTDIR=$__duet_user; else unset ZDOTDIR; fi
unset DUET_USER_ZDOTDIR
unfunction __duet_src
"#;
    put(&zdir.join(".zlogin"), login)?;
    let mut env = HashMap::new();
    if let Ok(z) = std::env::var("ZDOTDIR")
        && !z.is_empty()
    {
        env.insert("DUET_USER_ZDOTDIR".into(), z);
    }
    env.insert("ZDOTDIR".into(), zd.into_owned());
    Some(ShellCommand { program: shell.into(), args: vec!["-l".into()], env })
}

// bash: `--init-file` replaces the startup files, so it reads the login ones itself. The DEBUG
// trap marks a command's start (PS0 is too new for macOS's bash 3.2); it is armed by the last
// thing PROMPT_COMMAND runs, so the prompt's own commands don't count. Newer bash (unlike 3.2)
// also runs the trap for PROMPT_COMMAND, so after an empty line it fires while still armed:
// the prompt's own functions are skipped, and `__duet_prompt` disarms before the user's part.
// An array PROMPT_COMMAND (bash 5.1+) keeps its items, between ours: arming before one of them
// would mark it as a command at every prompt.
const BASH_RC: &str = r#"[ -r /etc/profile ] && . /etc/profile
for __duet_f in ~/.bash_profile ~/.bash_login ~/.profile; do
  if [ -r "$__duet_f" ]; then . "$__duet_f"; break; fi
done
unset __duet_f
__duet_prompt() {
  local ret=$?
  __duet_armed=
  if [ -n "$__duet_ran" ]; then printf '\e]133;D;%s\a' "$ret"; fi
  __duet_ran=
  printf '\e]133;A\a'
  return $ret
}
__duet_arm() { __duet_armed=1; }
__duet_debug() {
  # An empty line: the next thing run is the prompt's own function, not a command.
  case "$BASH_COMMAND" in __duet_prompt*|__duet_arm) return ;; esac
  if [ -n "$__duet_armed" ]; then
    __duet_armed=
    __duet_ran=1
    printf '\e]133;C\a'
  fi
}
if [ -z "$(trap -p DEBUG)" ]; then
  trap '__duet_debug' DEBUG
  # bash 5.1+ runs every item of an array PROMPT_COMMAND: ours go first and last.
  if [[ "$(declare -p PROMPT_COMMAND 2>/dev/null)" == "declare -a"* ]] && (( BASH_VERSINFO[0] > 5 || (BASH_VERSINFO[0] == 5 && BASH_VERSINFO[1] >= 1) )); then
    PROMPT_COMMAND=(__duet_prompt "${PROMPT_COMMAND[@]}" __duet_arm)
  else
    PROMPT_COMMAND="__duet_prompt${PROMPT_COMMAND:+;$PROMPT_COMMAND};__duet_arm"
  fi
fi
"#;

fn bash(shell: &str, dir: &Path) -> Option<ShellCommand> {
    let rc = dir.join("bashrc");
    put(&rc, BASH_RC)?;
    Some(ShellCommand { program: shell.into(), args: vec!["--init-file".into(), rc.to_string_lossy().into_owned()], env: HashMap::new() })
}

const FISH_RC: &str = r#"function __duet_preexec --on-event fish_preexec; set -g __duet_ran 1; printf '\e]133;C\a'; end
function __duet_postexec --on-event fish_postexec; set -l ret $status; if set -q __duet_ran; printf '\e]133;D;%s\a' $ret; set -e __duet_ran; end; end
function __duet_prompt --on-event fish_prompt; printf '\e]133;A\a'; end
"#;

fn fish(shell: &str, dir: &Path) -> Option<ShellCommand> {
    let rc = dir.join("duet.fish");
    put(&rc, FISH_RC)?;
    let cmd = format!("source {}", rc.to_string_lossy().replace('\'', "\\'"));
    Some(ShellCommand { program: shell.into(), args: vec!["-l".into(), "--init-command".into(), cmd], env: HashMap::new() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marks(chunks: &[&[u8]]) -> Vec<Mark> {
        let mut s = Osc133::default();
        let mut out = vec![];
        for c in chunks {
            s.feed(c, &mut out);
        }
        out
    }

    /// A real shell started with the hooks (the user's startup files in a scratch folder) marks
    /// a failing command's start and end.
    #[cfg(unix)]
    fn runs_in(shell: &str, profile: &str) {
        use crate::{SpawnOptions, Terminal};
        use std::time::{Duration, Instant};
        if !Path::new(shell).exists() {
            return;
        }
        let home = std::env::temp_dir().join(format!("duet-shell-test-{}-{}-{}", std::process::id(), shell.replace('/', "_"), profile.len()));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join(".zshrc"), "PS1='$ '\nprecmd() { true; }\n").unwrap();
        std::fs::write(home.join(".bash_profile"), format!("PS1='$ '\n{profile}")).unwrap();
        let cmd = for_shell(shell);
        let mut env = cmd.env.clone();
        env.insert("HOME".into(), home.to_string_lossy().into_owned());
        env.insert("DUET_USER_ZDOTDIR".into(), home.to_string_lossy().into_owned());
        let t = Terminal::spawn(SpawnOptions {
            program: cmd.program,
            args: cmd.args,
            cwd: home.clone(),
            env,
            cols: 80,
            rows: 10,
            cell_width: 8,
            cell_height: 16,
            scrollback: 1000,
            on_wakeup: Box::new(|| {}),
        })
        .unwrap();
        let wait = |cond: &dyn Fn() -> bool| {
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(8) {
                if cond() {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            false
        };
        assert!(wait(&|| t.command().marks), "{shell}: no prompt mark: {:?}", t.text_lines(10));
        t.write(b"sleep 0.3; (exit 7)\r".to_vec());
        assert!(wait(&|| t.command().running_since.is_some() || t.command().finished > 0), "{shell}: no start mark");
        assert!(wait(&|| t.command().finished == 1), "{shell}: {:?} {:?}", t.command(), t.text_lines(10));
        assert_eq!(t.command().last_code, Some(7), "{shell}");
        // An empty line runs nothing: no finished command.
        t.write(b"\r".to_vec());
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(t.command().finished, 1, "{shell}");
        t.kill();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    #[cfg(unix)]
    fn zsh_marks_commands() {
        runs_in("/bin/zsh", "");
    }

    #[test]
    #[cfg(unix)]
    fn bash_marks_commands() {
        runs_in("/bin/bash", "");
    }

    /// The user's PROMPT_COMMAND as an array with several items (bash 5.1+ runs them all).
    #[test]
    #[cfg(unix)]
    fn bash_marks_commands_with_prompt_command_array() {
        runs_in("/bin/bash", "PROMPT_COMMAND=(true 'history -a')\n");
    }

    #[test]
    fn reads_marks_split_across_chunks() {
        assert_eq!(marks(&[b"$ \x1b]133;A\x07ls\r\n\x1b]13", b"3;C\x07out\x1b]133;D;", b"2\x1b\\"]), vec![
            Mark::Prompt,
            Mark::Start,
            Mark::Done(Some(2))
        ]);
    }

    #[test]
    fn ignores_other_oscs_and_long_ones() {
        let long = format!("\x1b]133;D;{}\x07", "9".repeat(100));
        assert_eq!(marks(&[b"\x1b]0;title\x07\x1b]8;;http://x\x1b\\", long.as_bytes()]), vec![]);
        assert_eq!(marks(&[b"\x1b]133;D\x07"]), vec![Mark::Done(None)]);
    }
}
