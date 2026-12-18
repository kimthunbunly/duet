//! Which language server runs for a file (copane's `servers.ts`): candidates per filetype in
//! order of preference (the first one installed wins), run in the file's package, with the
//! config's `lsp` overrides (`false` turns a language off, `{ command }` replaces its server).

use crate::project_root::project_root;
use duet_core::config::LspEntry;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

/// How a server's process starts when it isn't run on this machine as `command` in `root`: a
/// server's project runs it over ssh, started here in `cwd`.
#[derive(Debug, Clone, PartialEq)]
pub struct Launch {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
}

/// A language server command for one or more filetypes.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ServerSpec {
    /// Stable key: one process per key per root.
    pub key: String,
    pub command: Vec<String>,
    /// LSP languageId for each filetype this server handles.
    pub languages: BTreeMap<String, String>,
    /// The folder it runs in (a package in a monorepo, else the workspace).
    pub root: PathBuf,
    /// Sent with `initialize`.
    pub initialization_options: Option<Value>,
    /// Set for a server on another machine: how to start it from here.
    #[serde(skip)]
    pub launch: Option<Launch>,
}

impl ServerSpec {
    fn new(key: &str, command: Vec<String>, languages: &[(&str, &str)]) -> Self {
        Self {
            key: key.into(),
            command,
            languages: languages
                .iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect(),
            root: PathBuf::new(),
            initialization_options: None,
            launch: None,
        }
    }

    pub fn language_id(&self, filetype: &str) -> String {
        self.languages
            .get(filetype)
            .cloned()
            .unwrap_or_else(|| filetype.to_owned())
    }

    /// For the status bar: the key, plus the package's folder name when it isn't the workspace
    /// ("typescript:backend").
    pub fn label(&self, workspace: &Path) -> String {
        match self.root.file_name() {
            Some(name) if self.root != workspace => {
                format!("{}:{}", self.key, name.to_string_lossy())
            }
            _ => self.key.clone(),
        }
    }
}

const TS_LANGS: &[(&str, &str)] = &[
    ("typescript", "typescript"),
    ("typescriptreact", "typescriptreact"),
    ("javascript", "javascript"),
    ("javascriptreact", "javascriptreact"),
];

fn is_ts(ft: &str) -> bool {
    TS_LANGS.iter().any(|(f, _)| *f == ft)
}

/// A path's filetype, in copane's (OpenTUI's) names, for the languages servers handle.
pub fn filetype_of(path: &Path) -> Option<&'static str> {
    let name = path.file_name()?.to_string_lossy().to_ascii_lowercase();
    let ext = name.rsplit_once('.').map(|(_, e)| e)?;
    Some(match ext {
        "ts" | "mts" | "cts" => "typescript",
        "tsx" => "typescriptreact",
        "js" | "mjs" | "cjs" => "javascript",
        "jsx" => "javascriptreact",
        "vue" => "vue",
        "rs" => "rust",
        "go" => "go",
        "py" | "pyi" | "pyw" => "python",
        "zig" | "zon" => "zig",
        "c" | "h" => "c",
        "cc" | "cpp" | "cxx" | "c++" | "hpp" | "hh" | "hxx" | "h++" | "ino" => "cpp",
        "css" => "css",
        "scss" => "scss",
        "less" => "less",
        "html" | "htm" | "xhtml" => "html",
        "json" | "jsonc" => "json",
        _ => return None,
    })
}

/// What to install when a language has no server: shown once, so a missing server is not silent.
pub fn install_hint(filetype: &str) -> Option<&'static str> {
    // TypeScript 7 alone has a server (`tsc --lsp`); Vue needs TypeScript 6's tsserver for its plugin.
    Some(match filetype {
        f if is_ts(f) => "npm i -g typescript",
        "vue" => "npm i -g typescript-language-server typescript@6 @vue/language-server",
        "python" => "npm i -g pyright",
        "go" => "go install golang.org/x/tools/gopls@latest",
        "rust" => "rustup component add rust-analyzer",
        _ => return None,
    })
}

/// The server family a filetype belongs to (which project markers find its root).
pub fn family_of(filetype: &str) -> &str {
    match filetype {
        f if is_ts(f) || f == "vue" => "typescript",
        "cpp" => "c",
        "scss" | "less" => "css",
        f => f,
    }
}

/// A program on PATH. Looked up once per name: PATH searches are slow on WSL, where PATH
/// includes the Windows folders under /mnt/c.
pub fn which(cmd: &str) -> Option<PathBuf> {
    static CACHE: OnceLock<Mutex<HashMap<String, Option<PathBuf>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some(hit) = cache.lock().ok().and_then(|c| c.get(cmd).cloned()) {
        return hit;
    }
    let found = which_uncached(cmd);
    if let Ok(mut c) = cache.lock() {
        c.insert(cmd.to_owned(), found.clone());
    }
    found
}

fn which_uncached(cmd: &str) -> Option<PathBuf> {
    which_in(&std::env::var_os("PATH")?, cmd)
}

/// A program in the folders of `path` (a PATH value).
pub fn which_in(path: &std::ffi::OsStr, cmd: &str) -> Option<PathBuf> {
    if cmd.contains('/') || (cfg!(windows) && cmd.contains('\\')) {
        let p = PathBuf::from(cmd);
        return is_executable(&p).then_some(p);
    }
    let exts: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".EXE;.CMD;.BAT;.COM".into())
            .split(';')
            .map(|e| e.to_owned())
            .chain([String::new()])
            .collect()
    } else {
        vec![String::new()]
    };
    std::env::split_paths(path).find_map(|dir| {
        exts.iter()
            .map(|e| dir.join(format!("{cmd}{e}")))
            .find(|p| is_executable(p))
    })
}

fn is_executable(p: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(p) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

type Which = Arc<dyn Fn(&str) -> Option<PathBuf> + Send + Sync>;

/// The project's files are on a server: its helper finds the servers, ssh runs them.
struct Remote {
    fs: duet_core::pfs::Fs,
    host: String,
}

/// Finds the server for a file. Answers are cached per (project folder, filetype), project
/// roots per (family, folder): opening files asks again for every file.
pub struct ServerResolver {
    root: PathBuf,
    overrides: BTreeMap<String, LspEntry>,
    which: Which,
    roots: HashMap<(String, PathBuf), PathBuf>,
    lookups: HashMap<(PathBuf, String), Option<ServerSpec>>,
    vue_plugin: Option<Option<PathBuf>>,
    remote: Option<Remote>,
}

impl ServerResolver {
    pub fn new(root: impl Into<PathBuf>, overrides: BTreeMap<String, LspEntry>) -> Self {
        Self::with_which(root, overrides, which)
    }

    /// With another PATH lookup (tests).
    pub fn with_which(
        root: impl Into<PathBuf>,
        overrides: BTreeMap<String, LspEntry>,
        which: impl Fn(&str) -> Option<PathBuf> + Send + Sync + 'static,
    ) -> Self {
        Self {
            root: root.into(),
            overrides,
            which: Arc::new(which),
            roots: HashMap::new(),
            lookups: HashMap::new(),
            vue_plugin: None,
            remote: None,
        }
    }

    /// For a project on a server (`fs` is its connection): the server's helper looks the
    /// servers up there, and each runs over ssh.
    pub fn remote(fs: duet_core::pfs::Fs, root: impl Into<PathBuf>, overrides: BTreeMap<String, LspEntry>) -> Self {
        let mut r = Self::with_which(root, overrides, |_| None);
        r.remote = fs.host().map(str::to_string).map(|host| Remote { fs, host });
        r
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The config overrides the language off or replaces its server.
    pub fn is_overridden(&self, filetype: &str) -> bool {
        matches!(
            self.overrides.get(filetype),
            Some(LspEntry::Off(false) | LspEntry::Server { .. })
        )
    }

    /// Forget cached lookups (a server was installed, a marker file added).
    pub fn clear_cache(&mut self) {
        self.roots.clear();
        self.lookups.clear();
        self.vue_plugin = None;
    }

    /// The server for a file: run in the file's project (its package in a monorepo), or in the
    /// workspace root when the file is not given or has none of its own.
    pub fn server_for(&mut self, filetype: &str, file: Option<&Path>) -> Option<ServerSpec> {
        if self.remote.is_some() {
            return self.remote_server_for(filetype, file);
        }
        match self.overrides.get(filetype) {
            Some(LspEntry::Off(false)) => return None,
            Some(LspEntry::Server { command }) => {
                if command.is_empty() {
                    return None;
                }
                let mut spec = ServerSpec::new(
                    &format!("custom:{filetype}"),
                    command.clone(),
                    &[(filetype, filetype)],
                );
                spec.root = self.root.clone();
                return Some(spec);
            }
            _ => {}
        }
        let dir = match file {
            Some(f) => {
                let family = family_of(filetype).to_owned();
                let parent = f.parent().unwrap_or(f).to_owned();
                let key = (family.clone(), parent);
                match self.roots.get(&key) {
                    Some(d) => d.clone(),
                    None => {
                        let d = project_root(&family, f, &self.root);
                        self.roots.insert(key, d.clone());
                        d
                    }
                }
            }
            None => self.root.clone(),
        };
        let key = (dir.clone(), filetype.to_owned());
        if let Some(hit) = self.lookups.get(&key) {
            return hit.clone();
        }
        let found = self.candidates(filetype, &dir).map(|mut spec| {
            spec.root = dir.clone();
            spec
        });
        self.lookups.insert(key, found.clone());
        found
    }

    /// [`server_for`](Self::server_for) on the server: asked once per (folder, filetype).
    fn remote_server_for(&mut self, filetype: &str, file: Option<&Path>) -> Option<ServerSpec> {
        let remote = self.remote.as_ref()?;
        let dir = file.and_then(Path::parent).unwrap_or(&self.root).to_owned();
        let key = (dir, filetype.to_owned());
        if let Some(hit) = self.lookups.get(&key) {
            return hit.clone();
        }
        let args = json!({ "root": self.root, "overrides": self.overrides, "filetype": filetype, "file": file });
        let found = match remote.fs.ext(crate::remote::RESOLVE, args) {
            Ok(v) => serde_json::from_value::<Option<ServerSpec>>(v).ok().flatten(),
            // Lost connection or an old helper: asked again after a rescan.
            Err(_) => None,
        };
        let found = found.map(|mut spec| {
            spec.launch = Some(crate::remote::launch(&remote.host, &spec));
            spec
        });
        self.lookups.insert(key, found.clone());
        found
    }

    fn has(&self, cmd: &str, args: &[&str]) -> Option<Vec<String>> {
        let bin = (self.which)(cmd)?;
        Some(
            std::iter::once(bin.to_string_lossy().into_owned())
                .chain(args.iter().map(|a| a.to_string()))
                .collect(),
        )
    }

    /// The first installed candidate for a filetype.
    fn candidates(&mut self, filetype: &str, root: &Path) -> Option<ServerSpec> {
        let simple = |s: &Self, key: &str, cmd: &str, args: &[&str], langs: &[(&str, &str)]| {
            s.has(cmd, args).map(|c| ServerSpec::new(key, c, langs))
        };
        match filetype {
            f if is_ts(f) => {
                // TypeScript 7+ ships a language server in `tsc --lsp`; prefer the package's own copy.
                if let Some(tsc) = workspace_tsc(root) {
                    return Some(ServerSpec::new("typescript", tsc_command(&tsc), TS_LANGS));
                }
                if let Some(spec) = self.ts_language_server(root) {
                    return Some(spec);
                }
                // A global TypeScript 7 (`npm i -g typescript`).
                let tsc = (self.which)("tsc")?;
                (ts_major(&tsc) >= 7)
                    .then(|| ServerSpec::new("typescript", tsc_command(&tsc), TS_LANGS))
            }
            // .vue goes to the TypeScript server with Vue's plugin (TS7's tsc has no plugins).
            "vue" => self
                .ts_language_server(root)
                .filter(|s| s.languages.contains_key("vue")),
            "rust" => simple(self, "rust", "rust-analyzer", &[], &[("rust", "rust")]),
            "go" => simple(self, "go", "gopls", &[], &[("go", "go")]),
            "python" => simple(
                self,
                "python",
                "pyright-langserver",
                &["--stdio"],
                &[("python", "python")],
            )
            .or_else(|| simple(self, "python", "pylsp", &[], &[("python", "python")])),
            "zig" => simple(self, "zig", "zls", &[], &[("zig", "zig")]),
            "c" | "cpp" => simple(self, "c", "clangd", &[], &[("c", "c"), ("cpp", "cpp")]),
            // Not in copane: the servers of vscode-langservers-extracted, when installed.
            "css" | "scss" | "less" => simple(
                self,
                "css",
                "vscode-css-language-server",
                &["--stdio"],
                &[("css", "css"), ("scss", "scss"), ("less", "less")],
            ),
            "html" => simple(
                self,
                "html",
                "vscode-html-language-server",
                &["--stdio"],
                &[("html", "html")],
            ),
            "json" => simple(
                self,
                "json",
                "vscode-json-language-server",
                &["--stdio"],
                &[("json", "json")],
            ),
            _ => None,
        }
    }

    /// `typescript-language-server` with the package's own TypeScript (so each package
    /// type-checks with its version), and Vue's TypeScript plugin when Vue's language server is
    /// installed: then the same server also understands the script blocks of `.vue` files.
    fn ts_language_server(&mut self, root: &Path) -> Option<ServerSpec> {
        let cmd = (self.which)("typescript-language-server")?;
        let tsserver = find_tsserver(root, &cmd);
        let vue = self.vue_typescript_plugin();
        let mut langs = TS_LANGS.to_vec();
        if vue.is_some() {
            langs.push(("vue", "vue"));
        }
        let mut spec = ServerSpec::new(
            "typescript",
            vec![cmd.to_string_lossy().into_owned(), "--stdio".into()],
            &langs,
        );
        let mut opts = serde_json::Map::new();
        if let Some(ts) = tsserver {
            opts.insert("tsserver".into(), json!({ "path": ts }));
        }
        if let Some(dir) = vue {
            opts.insert(
                "plugins".into(),
                json!([{ "name": "@vue/typescript-plugin", "location": dir, "languages": ["vue"] }]),
            );
        }
        spec.initialization_options = Some(Value::Object(opts));
        Some(spec)
    }

    /// Where `@vue/typescript-plugin` is: inside the installed `@vue/language-server`, or beside it.
    fn vue_typescript_plugin(&mut self) -> Option<PathBuf> {
        if let Some(hit) = &self.vue_plugin {
            return hit.clone();
        }
        let found = (|| {
            let bin = (self.which)("vue-language-server")?;
            // …/lib/node_modules/@vue/language-server/bin/vue-language-server.js
            let real = std::fs::canonicalize(bin).ok()?;
            let pkg = real.parent()?.parent()?;
            let beside = pkg.parent()?.parent()?;
            [pkg.join("node_modules"), beside.to_owned()]
                .into_iter()
                .find(|dir| dir.join("@vue/typescript-plugin/package.json").is_file())
        })();
        self.vue_plugin = Some(found.clone());
        found
    }
}

fn tsc_command(tsc: &Path) -> Vec<String> {
    vec![
        tsc.to_string_lossy().into_owned(),
        "--lsp".into(),
        "--stdio".into(),
    ]
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

fn major(pkg: &Value) -> u32 {
    pkg.get("version")
        .and_then(Value::as_str)
        .and_then(|v| v.split('.').next())
        .and_then(|m| m.parse().ok())
        .unwrap_or(0)
}

/// The package's own TypeScript 7+ `tsc`.
fn workspace_tsc(root: &Path) -> Option<PathBuf> {
    let bin = root.join("node_modules/.bin/tsc");
    let pkg = read_json(&root.join("node_modules/typescript/package.json"))?;
    (major(&pkg) >= 7 && bin.is_file()).then_some(bin)
}

/// The major version of the TypeScript a `tsc` belongs to (0 when unknown).
fn ts_major(tsc: &Path) -> u32 {
    // …/node_modules/typescript/bin/tsc
    let Some(pkg) = std::fs::canonicalize(tsc)
        .ok()
        .and_then(|real| Some(real.parent()?.parent()?.join("package.json")))
        .and_then(|p| read_json(&p))
    else {
        return 0;
    };
    if pkg.get("name").and_then(Value::as_str) == Some("typescript") {
        major(&pkg)
    } else {
        0
    }
}

/// The TypeScript to run: the package's own, else the one installed with the language server
/// (`npm i -g typescript-language-server typescript`). A package without TypeScript (a Nuxt
/// app often has none) would otherwise fail to start the server at all.
fn find_tsserver(root: &Path, server_bin: &Path) -> Option<PathBuf> {
    let lib = |node_modules: &Path| node_modules.join("typescript/lib/tsserver.js");
    let mut dirs = vec![root.join("node_modules")];
    // …/node_modules/typescript-language-server/lib/cli.mjs → …/node_modules
    if let Some(d) = std::fs::canonicalize(server_bin)
        .ok()
        .and_then(|real| Some(real.parent()?.parent()?.parent()?.to_owned()))
    {
        dirs.push(d);
    }
    dirs.iter().map(|d| lib(d)).find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project_root::tests::TempDir;

    /// A PATH lookup that only finds the given programs, in `bin`.
    fn fake_which(
        bin: &Path,
        names: &[&str],
    ) -> impl Fn(&str) -> Option<PathBuf> + Send + Sync + 'static {
        let bin = bin.to_owned();
        let names: Vec<String> = names.iter().map(|s| s.to_string()).collect();
        move |cmd| names.iter().any(|n| n == cmd).then(|| bin.join(cmd))
    }

    #[test]
    fn filetypes() {
        assert_eq!(filetype_of(Path::new("/a/b.tsx")), Some("typescriptreact"));
        assert_eq!(filetype_of(Path::new("x.MJS")), Some("javascript"));
        assert_eq!(filetype_of(Path::new("lib.rs")), Some("rust"));
        assert_eq!(filetype_of(Path::new("a.hpp")), Some("cpp"));
        assert_eq!(filetype_of(Path::new("tsconfig.jsonc")), Some("json"));
        assert_eq!(filetype_of(Path::new("README.md")), None);
        assert_eq!(filetype_of(Path::new("Makefile")), None);
        assert_eq!(family_of("cpp"), "c");
        assert_eq!(family_of("javascriptreact"), "typescript");
        assert_eq!(
            install_hint("rust"),
            Some("rustup component add rust-analyzer")
        );
        assert_eq!(install_hint("css"), None);
    }

    #[test]
    fn picks_first_installed_candidate() {
        let t = TempDir::new();
        let mut r = ServerResolver::with_which(
            &t.0,
            BTreeMap::new(),
            fake_which(&t.0, &["pylsp", "clangd", "rust-analyzer"]),
        );
        let py = r.server_for("python", None).unwrap();
        assert_eq!(py.key, "python");
        assert_eq!(
            py.command,
            vec![t.0.join("pylsp").to_string_lossy().into_owned()]
        );
        let c = r.server_for("cpp", None).unwrap();
        assert_eq!((c.key.as_str(), c.language_id("cpp")), ("c", "cpp".into()));
        assert!(r.server_for("go", None).is_none());
        assert!(r.server_for("markdown", None).is_none());

        let mut r = ServerResolver::with_which(
            &t.0,
            BTreeMap::new(),
            fake_which(&t.0, &["pylsp", "pyright-langserver"]),
        );
        assert_eq!(
            r.server_for("python", None).unwrap().command[1],
            "--stdio",
            "pyright is preferred"
        );
    }

    #[test]
    fn overrides_disable_or_replace() {
        let t = TempDir::new();
        let mut o = BTreeMap::new();
        o.insert("rust".to_string(), LspEntry::Off(false));
        o.insert(
            "go".to_string(),
            LspEntry::Server {
                command: vec!["my-gopls".into(), "-v".into()],
            },
        );
        let mut r =
            ServerResolver::with_which(&t.0, o, fake_which(&t.0, &["rust-analyzer", "gopls"]));
        assert!(r.server_for("rust", None).is_none());
        let go = r.server_for("go", Some(&t.0.join("a/b.go"))).unwrap();
        assert_eq!(go.key, "custom:go");
        assert_eq!(go.command, ["my-gopls", "-v"]);
        assert_eq!(go.root, t.0);
        assert!(r.is_overridden("go") && r.is_overridden("rust") && !r.is_overridden("c"));
    }

    #[test]
    fn one_root_per_package() {
        let t = TempDir::new();
        t.write("go.mod", "");
        t.write("tools/go.mod", "");
        let a = t.write("cmd/main.go", "");
        let b = t.write("tools/gen/gen.go", "");
        let mut r = ServerResolver::with_which(&t.0, BTreeMap::new(), fake_which(&t.0, &["gopls"]));
        assert_eq!(r.server_for("go", Some(&a)).unwrap().root, t.0);
        let tools = r.server_for("go", Some(&b)).unwrap();
        assert_eq!(tools.root, t.0.join("tools"));
        assert_eq!(tools.label(&t.0), "go:tools");
        assert_eq!(r.server_for("go", Some(&a)).unwrap().label(&t.0), "go");
    }

    #[test]
    fn typescript_prefers_the_packages_tsc_7() {
        let t = TempDir::new();
        t.write("web/package.json", "{}");
        t.write(
            "web/node_modules/typescript/package.json",
            r#"{"name":"typescript","version":"7.0.1"}"#,
        );
        t.write("web/node_modules/.bin/tsc", "");
        t.write("api/package.json", "{}");
        t.write(
            "api/node_modules/typescript/package.json",
            r#"{"name":"typescript","version":"5.6.0"}"#,
        );
        t.write("api/node_modules/typescript/lib/tsserver.js", "");
        let web = t.write("web/src/a.ts", "");
        let api = t.write("api/src/b.tsx", "");
        let mut r = ServerResolver::with_which(
            &t.0,
            BTreeMap::new(),
            fake_which(&t.0, &["typescript-language-server"]),
        );
        let s = r.server_for("typescript", Some(&web)).unwrap();
        assert_eq!(s.command[1..], ["--lsp", "--stdio"]);
        assert_eq!(s.root, t.0.join("web"));
        // TypeScript 5: typescript-language-server, with the package's tsserver.
        let s = r.server_for("typescriptreact", Some(&api)).unwrap();
        assert_eq!(s.command[1], "--stdio");
        assert_eq!(s.language_id("typescriptreact"), "typescriptreact");
        let opts = s.initialization_options.unwrap();
        assert!(
            opts["tsserver"]["path"]
                .as_str()
                .unwrap()
                .ends_with("api/node_modules/typescript/lib/tsserver.js")
        );
        // No Vue language server: .vue has no server.
        assert!(r.server_for("vue", Some(&t.0.join("api/x.vue"))).is_none());
    }

    #[test]
    fn real_which_finds_sh() {
        if cfg!(unix) {
            assert!(which("sh").is_some());
            assert!(which("definitely-not-a-program-duet").is_none());
        }
    }
}
