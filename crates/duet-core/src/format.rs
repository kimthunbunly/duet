//! Formatting a file: the project's Prettier, Bun's formatter (`bun fmt`) or the language
//! server, chosen as copane does. Ported from copane `editor/prettier.ts`, `editor/bunFmt.ts`
//! and `formatDocument` in `lsp/lspActions.ts`. The language server's formatting is the app's
//! part; this module says when to use it.

use crate::config::Formatter as FormatterSetting;
use regex::Regex;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

/// A formatter that hangs (a plugin waiting on something) would block format-on-save forever.
pub const TIMEOUT: Duration = Duration::from_secs(20);

pub const ALREADY_FORMATTED: &str = "Already formatted";
pub const NO_FILE_OPEN: &str = "No file open";
pub const NO_FORMATTER: &str = "No formatter for this file";
pub const NO_LSP_FORMATTER: &str = "No language server that formats this file";
pub const PRETTIER_NOT_FOUND: &str = "Prettier not found for this file";

/// One step of a format chain.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Formatter {
    /// The Prettier binary to run.
    Prettier(PathBuf),
    /// Bun's formatter (`bun fmt`).
    BunFmt,
    /// The language server's document formatting (run by the app).
    Lsp,
}

impl Formatter {
    /// The name used in notices ("" for the language server).
    pub fn label(&self) -> &'static str {
        match self {
            Formatter::Prettier(_) => "Prettier",
            Formatter::BunFmt => "bun fmt",
            Formatter::Lsp => "",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormatError {
    /// The formatter can't handle this file (bun fmt has no parser for it, or bun isn't
    /// installed; for the language server: it can't format). Move on to the next step.
    NoParser,
    /// It ran and failed (a syntax error, a timeout): show [`error_notice`], keep the text.
    Failed(String),
}

impl std::fmt::Display for FormatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FormatError::NoParser => f.write_str("no parser for this file"),
            FormatError::Failed(m) => f.write_str(m),
        }
    }
}

/// "Formatted with Prettier (Ctrl+Z undoes)", "Formatted (Ctrl+Z undoes)" for the language server.
pub fn formatted_notice(f: &Formatter) -> String {
    match f.label() {
        "" => "Formatted (Ctrl+Z undoes)".to_string(),
        by => format!("Formatted with {by} (Ctrl+Z undoes)"),
    }
}

/// An error notice: "Prettier: …", "bun fmt: …", "Format: …" (language server).
pub fn error_notice(f: &Formatter, message: &str) -> String {
    let by = match f.label() {
        "" => "Format",
        by => by,
    };
    format!("{by}: {message}")
}

/// The warning when the chain is empty, or every step said it can't format the file.
pub fn no_formatter_notice(setting: FormatterSetting) -> &'static str {
    match setting {
        FormatterSetting::Lsp => NO_LSP_FORMATTER,
        FormatterSetting::Prettier => PRETTIER_NOT_FOUND,
        FormatterSetting::Auto | FormatterSetting::Bun => NO_FORMATTER,
    }
}

/// A formatter's output as the buffer should get it (CRLF → LF), or None when it equals
/// `before` (then show [`ALREADY_FORMATTED`]). copane also drops the result when the buffer
/// changed while the formatter ran.
pub fn formatted_text(before: &str, output: &str) -> Option<String> {
    let after = output.replace("\r\n", "\n");
    (after != before).then_some(after)
}

/// The format chain for `path`, in order. Run each step; go on to the next only when a step
/// can't handle the file ([`FormatError::NoParser`], or the language server can't format it);
/// any other error ends the chain with [`error_notice`]. An empty or exhausted chain shows
/// [`no_formatter_notice`].
///
/// - `lsp`: the language server only.
/// - `bun`: bun fmt, then the language server.
/// - `prettier` / `auto`: the project's Prettier, when it formats this type and is installed
///   (else `prettier` stops: "Prettier not found for this file").
/// - `auto`, no Prettier: with a Prettier config or bunfig.toml `[fmt]`, bun fmt then the language
///   server; otherwise the language server, then bun fmt for what it doesn't format (Markdown,
///   YAML, CSS…).
pub fn choose(path: &Path, root: &Path, setting: FormatterSetting, lsp_can_format: bool) -> Vec<Formatter> {
    let lsp = || if lsp_can_format { vec![Formatter::Lsp] } else { vec![] };
    let then = |first: Formatter, rest: Vec<Formatter>| std::iter::once(first).chain(rest).collect();
    match setting {
        FormatterSetting::Lsp => return lsp(),
        FormatterSetting::Bun => return then(Formatter::BunFmt, lsp()),
        _ => {}
    }
    if prettier_handles(path)
        && let Some(bin) = find_prettier(path, root)
    {
        return vec![Formatter::Prettier(bin)];
    }
    if setting == FormatterSetting::Prettier {
        return vec![];
    }
    if has_format_config(path, root) {
        return then(Formatter::BunFmt, lsp());
    }
    let mut chain = lsp();
    chain.push(Formatter::BunFmt);
    chain
}

/// Run a Prettier or bun fmt step on `text` as if it were `path`, in `root`, on the machine
/// `fs` is. [`Formatter::Lsp`] is the app's to run: it gives `NoParser`.
pub fn run(fs: &dyn crate::pfs::ProjectFs, f: &Formatter, path: &Path, text: &str, root: &Path) -> Result<String, FormatError> {
    match f {
        Formatter::Prettier(bin) => prettier_result(tool(fs, &bin.to_string_lossy(), &["--stdin-filepath", &path.to_string_lossy()], text, root, None)),
        Formatter::BunFmt => bun_result(tool(fs, "bun", &["fmt", "--stdin-filepath", &path.to_string_lossy()], text, root, Some(("BUN_BE_BUN", "1")))),
        Formatter::Lsp => Err(FormatError::NoParser),
    }
}

/// `program args` with `text` on stdin, on `fs`'s machine, with the login PATH.
fn tool(fs: &dyn crate::pfs::ProjectFs, program: &str, args: &[&str], text: &str, cwd: &Path, env: Option<(&str, &str)>) -> std::io::Result<ToolOutput> {
    let mut spec = crate::pfs::RunSpec::new(program, args, cwd);
    spec.stdin = Some(text.to_string());
    spec.timeout_ms = Some(TIMEOUT.as_millis() as u64);
    spec.login_path = true;
    spec.env.extend(env.map(|(k, v)| (k.to_string(), v.to_string())));
    let o = fs.run(&spec)?;
    Ok(ToolOutput { code: o.code, stdout: o.stdout, stderr: o.stderr })
}

// ---- Prettier ----

const PRETTIER_CONFIGS: [&str; 12] = [
    ".prettierrc",
    ".prettierrc.json",
    ".prettierrc.yaml",
    ".prettierrc.yml",
    ".prettierrc.json5",
    ".prettierrc.js",
    ".prettierrc.cjs",
    ".prettierrc.mjs",
    ".prettierrc.toml",
    "prettier.config.js",
    "prettier.config.cjs",
    "prettier.config.mjs",
];

/// Extensions Prettier formats without plugins.
const PRETTIER_EXTENSIONS: [&str; 25] = [
    "js", "jsx", "mjs", "cjs", "ts", "tsx", "mts", "cts", "json", "jsonc", "json5", "css", "scss", "less", "html",
    "vue", "md", "markdown", "mdx", "yaml", "yml", "graphql", "gql", "hbs", "handlebars",
];

/// Whether Prettier formats this file type: the text after the path's last ".", lower-cased.
pub fn prettier_handles(path: &Path) -> bool {
    let s = path.to_string_lossy();
    let ext = s.rfind('.').map_or(&s[..], |i| &s[i + 1..]).to_lowercase();
    PRETTIER_EXTENSIONS.contains(&ext.as_str())
}

/// Folders from the file's up to the project root (inclusive); just the file's folder when it is
/// outside the root.
pub fn folders_up(path: &Path, root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Some(mut dir) = path.parent().map(Path::to_path_buf) else { return out };
    loop {
        out.push(dir.clone());
        if dir == root || !dir.starts_with(root) {
            break;
        }
        match dir.parent() {
            Some(up) if up != dir => dir = up.to_path_buf(),
            _ => break,
        }
    }
    out
}

/// A Prettier config file in `dir`, or a "prettier" key in its package.json.
pub fn has_prettier_config(dir: &Path) -> bool {
    if PRETTIER_CONFIGS.iter().any(|name| dir.join(name).is_file()) {
        return true;
    }
    let Ok(pkg) = std::fs::read_to_string(dir.join("package.json")) else { return false };
    serde_json::from_str::<serde_json::Value>(&pkg).is_ok_and(|v| v.get("prettier").is_some())
}

/// The Prettier binary to use for `path`, or None when the project doesn't use Prettier: a
/// `node_modules/.bin/prettier` from the file's folder up to the root, else a `prettier` on PATH
/// when there's a Prettier config on the way up.
pub fn find_prettier(path: &Path, root: &Path) -> Option<PathBuf> {
    find_prettier_with(path, root, which("prettier"))
}

fn find_prettier_with(path: &Path, root: &Path, global: Option<PathBuf>) -> Option<PathBuf> {
    let dirs = folders_up(path, root);
    if let Some(bin) = dirs.iter().map(|d| d.join("node_modules/.bin/prettier")).find(|b| b.is_file()) {
        return Some(bin);
    }
    let global = global?;
    dirs.iter().any(|d| has_prettier_config(d)).then_some(global)
}

/// Run Prettier on `text` as if it were `path`. Fails with the first line of Prettier's message.
pub fn run_prettier(bin: &Path, path: &Path, text: &str, cwd: &Path) -> Result<String, FormatError> {
    let mut cmd = Command::new(bin);
    cmd.arg("--stdin-filepath").arg(path).current_dir(cwd);
    prettier_result(run_tool(cmd, text, TIMEOUT))
}

fn prettier_result(out: std::io::Result<ToolOutput>) -> Result<String, FormatError> {
    let out = out.map_err(|e| FormatError::Failed(e.to_string()))?;
    match out.code {
        None => Err(FormatError::Failed("prettier took too long and was stopped".into())),
        Some(0) => Ok(out.stdout),
        Some(code) => {
            let first = out.stderr.trim().split('\n').next().unwrap_or("");
            Err(FormatError::Failed(if first.is_empty() {
                format!("prettier exited with {code}")
            } else {
                first.to_string()
            }))
        }
    }
}

// ---- bun fmt ----

static BUNFIG_FMT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^\s*\[fmt[\].]").unwrap());
static AT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^at .*:(\d+:\d+)$").unwrap());

/// Whether the project says how to format: a Prettier config or bunfig.toml's `[fmt]`, from the
/// file's folder up to the root.
pub fn has_format_config(path: &Path, root: &Path) -> bool {
    folders_up(path, root).iter().any(|dir| {
        has_prettier_config(dir)
            || std::fs::read_to_string(dir.join("bunfig.toml")).is_ok_and(|t| BUNFIG_FMT.is_match(&t))
    })
}

/// Run `bun fmt` (Prettier-compatible; reads Prettier config, .editorconfig and bunfig.toml's
/// `[fmt]`) on `text` as if it were `path`. `NoParser` for file types it doesn't know, and when
/// bun isn't installed (copane is Bun itself, so it always had one).
pub fn run_bun_fmt(path: &Path, text: &str, cwd: &Path) -> Result<String, FormatError> {
    let mut cmd = Command::new("bun");
    cmd.arg("fmt").arg("--stdin-filepath").arg(path).current_dir(cwd).env("BUN_BE_BUN", "1");
    bun_result(run_tool(cmd, text, TIMEOUT))
}

fn bun_result(out: std::io::Result<ToolOutput>) -> Result<String, FormatError> {
    let out = match out {
        Ok(out) => out,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(FormatError::NoParser),
        Err(e) => return Err(FormatError::Failed(e.to_string())),
    };
    let code = match out.code {
        None => return Err(FormatError::Failed("took too long and was stopped".into())),
        Some(0) => return Ok(out.stdout),
        Some(code) => code,
    };
    if out.stderr.contains("No parser could be inferred") {
        return Err(FormatError::NoParser);
    }
    Err(FormatError::Failed(bun_error_message(&out.stderr, code)))
}

/// A syntax error comes as the code frame, then "error: …", then "at file:line:col".
fn bun_error_message(stderr: &str, code: i32) -> String {
    let lines: Vec<&str> = stderr.trim().split('\n').map(str::trim).collect();
    let message = lines.iter().find_map(|l| l.strip_prefix("error:")).map(str::trim);
    let at = lines.iter().find_map(|l| AT.captures(l).map(|c| c[1].to_string()));
    match (message, at) {
        (Some(m), Some(at)) if !m.is_empty() => format!("{m} ({at})"),
        (Some(m), None) if !m.is_empty() => m.to_string(),
        _ => format!("exited with {code}"),
    }
}

// ---- running a tool ----

struct ToolOutput {
    /// None when it was killed (timed out, or a signal).
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// Run `cmd` with `input` on stdin; kill it after `timeout`.
fn run_tool(mut cmd: Command, input: &str, timeout: Duration) -> std::io::Result<ToolOutput> {
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let mut stdin = child.stdin.take();
    let input = input.as_bytes().to_vec();
    let writer = std::thread::spawn(move || {
        if let Some(s) = stdin.as_mut() {
            let _ = s.write_all(&input);
        }
        // Dropping stdin closes it.
    });
    let reader = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut p) = pipe {
                let _ = p.read_to_end(&mut buf);
            }
            String::from_utf8_lossy(&buf).into_owned()
        })
    };
    let out = reader(child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let err = reader(child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        if start.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let _ = writer.join();
    let stdout = out.join().unwrap_or_default();
    let stderr = err.join().unwrap_or_default();
    Ok(ToolOutput { code: status.and_then(|s| s.code()), stdout, stderr })
}

/// An executable named `name` on PATH (like `Bun.which`).
fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(name)).find(|p| is_executable(p))
}

#[cfg(unix)]
fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(p: &Path) -> bool {
    p.is_file()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::tests::fixture;

    // A stand-in Prettier: upper-cases its input, and fails on "syntax error".
    const FAKE: &str = "#!/bin/sh\nin=$(cat)\ncase \"$in\" in *\"syntax error\"*) echo \"[error] a.ts: SyntaxError: bad (1:1)\" >&2; exit 2;; esac\nprintf \"%s\\n\" \"$in\" | tr a-z A-Z\n";

    #[cfg(unix)]
    fn make_executable(p: &Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn bun_available() -> bool {
        which("bun").is_some()
    }

    #[test]
    fn prettier_is_found_from_the_file_up_to_the_root() {
        let d = fixture(&[("src/deep/a.ts", ""), ("node_modules/.bin/prettier", FAKE)]);
        let root = d.path();
        assert_eq!(
            find_prettier(&root.join("src/deep/a.ts"), root),
            Some(root.join("node_modules/.bin/prettier"))
        );
        let bare = fixture(&[("a.ts", "")]);
        assert_eq!(find_prettier_with(&bare.path().join("a.ts"), bare.path(), None), None);
        // A global Prettier counts only with a config on the way up.
        let g = Some(PathBuf::from("/usr/bin/prettier"));
        assert_eq!(find_prettier_with(&bare.path().join("a.ts"), bare.path(), g.clone()), None);
        let cfg = fixture(&[(".prettierrc", "{}"), ("src/a.ts", "")]);
        assert_eq!(find_prettier_with(&cfg.path().join("src/a.ts"), cfg.path(), g.clone()), g);
    }

    #[cfg(unix)]
    #[test]
    fn runs_prettier_on_stdin_and_reports_its_error() {
        let d = fixture(&[("src/a.ts", ""), ("node_modules/.bin/prettier", FAKE)]);
        let root = d.path();
        let bin = root.join("node_modules/.bin/prettier");
        make_executable(&bin);
        let f = Formatter::Prettier(bin.clone());
        let path = root.join("src/a.ts");
        assert_eq!(run(&crate::pfs::LocalFs, &f, &path, "const a = 1\n", root), Ok("CONST A = 1\n".into()));
        let err = run_prettier(&bin, &path, "syntax error\n", root).unwrap_err();
        assert_eq!(error_notice(&f, &err.to_string()), "Prettier: [error] a.ts: SyntaxError: bad (1:1)");
        assert_eq!(formatted_notice(&f), "Formatted with Prettier (Ctrl+Z undoes)");
        assert_eq!(choose(&path, root, FormatterSetting::Auto, true), vec![f.clone()]);
        assert_eq!(choose(&path, root, FormatterSetting::Prettier, true), vec![f]);
    }

    #[cfg(unix)]
    #[test]
    fn a_hanging_tool_is_stopped() {
        let d = fixture(&[("slow", "#!/bin/sh\nsleep 5\n")]);
        let bin = d.path().join("slow");
        make_executable(&bin);
        let out = run_tool(Command::new(&bin), "", Duration::from_millis(100)).unwrap();
        assert_eq!(out.code, None);
        let missing = run_prettier(Path::new("/nonexistent/prettier"), Path::new("a.ts"), "", d.path());
        assert!(matches!(missing, Err(FormatError::Failed(_))));
    }

    #[test]
    fn bun_fmt_formats_from_stdin_with_the_projects_config() {
        if !bun_available() {
            return;
        }
        let d = fixture(&[("bunfig.toml", "[fmt]\nsemi = false\n"), ("src/deep/a.ts", "")]);
        let root = d.path();
        assert_eq!(run_bun_fmt(&root.join("src/deep/a.ts"), "const   x = 1;\n", root), Ok("const x = 1\n".into()));
        assert_eq!(run_bun_fmt(&root.join("a.py"), "x = 1\n", root), Err(FormatError::NoParser));
        let err = run_bun_fmt(&root.join("a.ts"), "const = ;\n", root).unwrap_err().to_string();
        assert!(err.contains("Variable declaration expected"), "{err}");
    }

    #[test]
    fn bun_error_message_takes_error_and_position() {
        let stderr = "1 | const = ;\n          ^\nerror: Variable declaration expected.\n    at /x/a.ts:1:7\n";
        assert_eq!(bun_error_message(stderr, 1), "Variable declaration expected. (1:7)");
        assert_eq!(bun_error_message("error: oops\n", 1), "oops");
        assert_eq!(bun_error_message("", 3), "exited with 3");
    }

    #[test]
    fn format_config_counts_from_the_file_up_to_the_root() {
        let with_bunfig = fixture(&[("bunfig.toml", "[test]\n\n[fmt]\nprintWidth = 120\n"), ("src/a.ts", "")]);
        assert!(has_format_config(&with_bunfig.path().join("src/a.ts"), with_bunfig.path()));
        let with_pkg = fixture(&[("package.json", "{ \"prettier\": {} }"), ("src/a.ts", "")]);
        assert!(has_format_config(&with_pkg.path().join("src/a.ts"), with_pkg.path()));
        let bare = fixture(&[("bunfig.toml", "[test]\n"), ("a.ts", "")]);
        assert!(!has_format_config(&bare.path().join("a.ts"), bare.path()));
        let dotted = fixture(&[("bunfig.toml", "  [fmt.x]\n"), ("a.ts", "")]);
        assert!(has_format_config(&dotted.path().join("a.ts"), dotted.path()));
    }

    #[test]
    fn folders_up_stops_at_the_root() {
        let got = folders_up(Path::new("/p/src/deep/a.ts"), Path::new("/p"));
        assert_eq!(got, [Path::new("/p/src/deep"), Path::new("/p/src"), Path::new("/p")]);
        assert_eq!(folders_up(Path::new("/q/a.ts"), Path::new("/p")), [Path::new("/q")]);
    }

    #[test]
    fn prettier_handles_by_extension() {
        assert!(prettier_handles(Path::new("/a/b.TSX")));
        assert!(prettier_handles(Path::new("/a/README.md")));
        assert!(!prettier_handles(Path::new("/a/x.py")));
        assert!(!prettier_handles(Path::new("/a.b/Makefile")));
    }

    #[test]
    fn the_chain_per_setting() {
        use FormatterSetting::*;
        let d = fixture(&[("a.ts", ""), ("a.md", ""), ("a.py", "")]);
        let (root, ts, md) = (d.path(), d.path().join("a.ts"), d.path().join("a.md"));
        // Without Prettier or a format config: the server, then bun fmt (Markdown, YAML, CSS…).
        assert_eq!(choose(&ts, root, Auto, true), [Formatter::Lsp, Formatter::BunFmt]);
        assert_eq!(choose(&md, root, Auto, false), [Formatter::BunFmt]);
        // "lsp" never uses bun fmt.
        assert_eq!(choose(&md, root, Lsp, false), []);
        assert_eq!(no_formatter_notice(Lsp), "No language server that formats this file");
        assert_eq!(choose(&ts, root, Lsp, true), [Formatter::Lsp]);
        assert_eq!(choose(&ts, root, Bun, true), [Formatter::BunFmt, Formatter::Lsp]);
        assert_eq!(choose(&ts, root, Bun, false), [Formatter::BunFmt]);
        if which("prettier").is_none() {
            assert_eq!(choose(&ts, root, Prettier, true), []);
            assert_eq!(no_formatter_notice(Prettier), "Prettier not found for this file");
        }
        assert_eq!(no_formatter_notice(Auto), "No formatter for this file");
        // A [fmt] config, no Prettier: bun fmt first, the server for what it can't parse.
        let cfg = fixture(&[("bunfig.toml", "[fmt]\nsemi = false\n"), ("a.ts", "")]);
        assert_eq!(choose(&cfg.path().join("a.ts"), cfg.path(), Auto, true), [Formatter::BunFmt, Formatter::Lsp]);
    }

    #[test]
    fn a_markdown_file_without_a_server_formats_with_bun_fmt() {
        if !bun_available() {
            return;
        }
        let d = fixture(&[("a.md", "# T\n*  a\n"), ("a.py", "x  =  1\n")]);
        let root = d.path();
        let md = root.join("a.md");
        let chain = choose(&md, root, FormatterSetting::Auto, false);
        let out = run(&crate::pfs::LocalFs, &chain[0], &md, "# T\n*  a\n", root).unwrap();
        assert_eq!(formatted_text("# T\n*  a\n", &out).as_deref(), Some("# T\n\n- a\n"));
        assert_eq!(formatted_notice(&chain[0]), "Formatted with bun fmt (Ctrl+Z undoes)");
        // Nothing formats Python: the chain is exhausted.
        let py = root.join("a.py");
        let chain = choose(&py, root, FormatterSetting::Auto, false);
        assert_eq!(run(&crate::pfs::LocalFs, &chain[0], &py, "x  =  1\n", root), Err(FormatError::NoParser));
    }

    #[test]
    fn notices_and_output() {
        assert_eq!(formatted_notice(&Formatter::Lsp), "Formatted (Ctrl+Z undoes)");
        assert_eq!(error_notice(&Formatter::Lsp, "x"), "Format: x");
        assert_eq!(error_notice(&Formatter::BunFmt, "x"), "bun fmt: x");
        assert_eq!(formatted_text("a\n", "a\r\n"), None);
        assert_eq!(formatted_text("a\n", "b\r\n").as_deref(), Some("b\n"));
        assert_eq!(ALREADY_FORMATTED, "Already formatted");
    }
}
