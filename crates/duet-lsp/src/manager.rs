//! The language servers of a workspace (the non-UI part of copane's `LspManager.ts`): starts one
//! per language and project (each package of a monorepo) on first use, keeps open documents in
//! sync, collects diagnostics (pushed or pulled), and asks the servers things.
//!
//! Nothing here blocks: calls send and return, answers come out of [`LspManager::poll`]. The
//! `on_event` callback runs (on another thread) whenever `poll` has something new, including
//! when a timer is due (debounced changes, diagnostics pulls, request timeouts, restarts).

use crate::client::{self, Internal, Process, ReqKind, Wake};
use crate::edits::FileEdits;
use crate::servers::{ServerResolver, ServerSpec, install_hint};
use crate::types::*;
use crate::uri::path_to_uri;
use duet_core::config::LspEntry;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// What happened since the last [`LspManager::poll`].
#[derive(Debug, Clone, PartialEq)]
pub enum LspEvent {
    /// A file's diagnostics changed (hints left out); empty when they were cleared.
    Diagnostics {
        path: PathBuf,
        diagnostics: Vec<Diagnostic>,
    },
    /// The answer to a request. `Err` is the server's error message (or a timeout).
    Response {
        id: RequestId,
        path: PathBuf,
        result: Result<LspResponse, String>,
    },
    /// A server asks to change files (a code action's command). It was told they were applied.
    ApplyEdit {
        label: Option<String>,
        edits: FileEdits,
    },
    /// A file's language has no server installed: told once per language, with what to install.
    Missing { filetype: String, hint: String },
    /// A server answered `initialize`.
    ServerReady { server: String },
    /// A server could not start (binary missing, `initialize` failed): it is not retried.
    ServerFailed { server: String, message: String },
    /// A server exited on its own. It is restarted for the open files unless it crashed 3
    /// times in 5 minutes.
    ServerExited {
        server: String,
        message: String,
        restarting: bool,
    },
    /// A server with no open files was stopped (they can hold a lot of memory).
    ServerStopped { server: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerState {
    Starting,
    Ready,
    Failed,
}

/// A server for the status bar.
#[derive(Debug, Clone, PartialEq)]
pub struct ServerInfo {
    pub key: String,
    pub root: PathBuf,
    /// `key`, or `key:package` for a package's server.
    pub label: String,
    pub state: ServerState,
}

struct Client {
    id: u64,
    spec: ServerSpec,
    state: ServerState,
    proc: Option<Process>,
    caps: Value,
    /// Set while no document is open: the server is stopped then.
    idle_at: Option<Instant>,
    /// Documents changed since their diagnostics were last pulled.
    pull_now: HashSet<PathBuf>,
    pull_at: Option<Instant>,
    pull_others_at: Option<Instant>,
    /// The document that changed last (the others are re-checked after a pause).
    last_changed: Option<PathBuf>,
    last_pull_others: Option<Instant>,
}

impl Client {
    fn pulls_diagnostics(&self) -> bool {
        self.caps
            .get("diagnosticProvider")
            .is_some_and(|v| !v.is_null() && v != &Value::Bool(false))
    }
}

struct Doc {
    client_key: String,
    filetype: String,
    language_id: String,
    version: i64,
    /// The latest text (sent, or waiting in `change_at`).
    text: String,
    /// A change waits to be sent (debounced).
    change_at: Option<Instant>,
}

/// One client per server, project (package) and command: a monorepo gets one per package.
fn client_key(spec: &ServerSpec) -> String {
    format!(
        "{}\0{}\0{}",
        spec.key,
        spec.root.display(),
        spec.command.join(" ")
    )
}

/// Calls `on_event` when the earliest deadline passes.
struct Timer {
    shared: Arc<(Mutex<TimerState>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct TimerState {
    at: Option<Instant>,
    quit: bool,
}

impl Timer {
    fn new(wake: Wake) -> Self {
        let shared: Arc<(Mutex<TimerState>, Condvar)> = Arc::default();
        let s = shared.clone();
        let thread = thread::Builder::new()
            .name("lsp-timer".into())
            .spawn(move || {
                let (m, cv) = &*s;
                loop {
                    let mut st = m.lock().unwrap_or_else(|e| e.into_inner());
                    loop {
                        if st.quit {
                            return;
                        }
                        match st.at {
                            None => st = cv.wait(st).unwrap_or_else(|e| e.into_inner()),
                            Some(t) => {
                                let now = Instant::now();
                                if now >= t {
                                    st.at = None;
                                    break;
                                }
                                st = cv
                                    .wait_timeout(st, t - now)
                                    .unwrap_or_else(|e| e.into_inner())
                                    .0;
                            }
                        }
                    }
                    drop(st);
                    wake();
                }
            })
            .ok();
        Self { shared, thread }
    }

    fn set(&self, at: Option<Instant>) {
        let (m, cv) = &*self.shared;
        let mut st = m.lock().unwrap_or_else(|e| e.into_inner());
        if st.at != at {
            st.at = at;
            cv.notify_one();
        }
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        let (m, cv) = &*self.shared;
        m.lock().unwrap_or_else(|e| e.into_inner()).quit = true;
        cv.notify_one();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

pub struct LspManager {
    root: PathBuf,
    resolver: ServerResolver,
    clients: HashMap<String, Client>,
    docs: HashMap<PathBuf, Doc>,
    diags: HashMap<PathBuf, Vec<Diagnostic>>,
    /// Recent crashes per server: a server that keeps dying is left stopped.
    crashes: HashMap<String, Vec<Instant>>,
    /// Files whose language has no server (looked up once).
    no_server: HashSet<PathBuf>,
    told: HashSet<String>,
    /// Documents of a crashed server, opened again at `restart_at`.
    reopen: Vec<(PathBuf, String, String)>,
    restart_at: Option<Instant>,
    /// The latest diagnostics pull per path: a slow answer to an older one must not overwrite it.
    pulls: HashMap<PathBuf, u64>,
    pull_seq: u64,
    next_client: u64,
    next_request: u64,
    tx: Sender<Internal>,
    rx: Receiver<Internal>,
    wake: Wake,
    timer: Timer,
    events: Vec<LspEvent>,
    stopped: bool,
    /// A server with no open documents is stopped after this long.
    pub idle_stop: Duration,
    /// Changes are sent this long after the last one (requests send a waiting change first).
    pub change_delay: Duration,
}

impl LspManager {
    /// Language servers for the workspace `root`, with the config's `lsp` overrides.
    /// `on_event` is called from other threads when [`poll`](Self::poll) has news.
    pub fn new(
        root: impl Into<PathBuf>,
        overrides: BTreeMap<String, LspEntry>,
        on_event: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let root = root.into();
        let resolver = ServerResolver::new(root.clone(), overrides);
        Self::with_resolver(resolver, on_event)
    }

    /// Language servers for a project on a server (`fs` is its connection): found by its
    /// helper and run there over ssh.
    pub fn new_remote(
        fs: duet_core::pfs::Fs,
        root: impl Into<PathBuf>,
        overrides: BTreeMap<String, LspEntry>,
        on_event: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        Self::with_resolver(ServerResolver::remote(fs, root, overrides), on_event)
    }

    /// With a given server lookup (tests, or a resolver shared with something else).
    pub fn with_resolver(
        resolver: ServerResolver,
        on_event: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let wake: Wake = Arc::new(on_event);
        let (tx, rx) = channel();
        Self {
            root: resolver.root().to_owned(),
            resolver,
            clients: HashMap::new(),
            docs: HashMap::new(),
            diags: HashMap::new(),
            crashes: HashMap::new(),
            no_server: HashSet::new(),
            told: HashSet::new(),
            reopen: Vec::new(),
            restart_at: None,
            pulls: HashMap::new(),
            pull_seq: 0,
            next_client: 1,
            next_request: 1,
            tx,
            rx,
            timer: Timer::new(wake.clone()),
            wake,
            events: Vec::new(),
            stopped: false,
            idle_stop: Duration::from_secs(60),
            change_delay: Duration::from_millis(120),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    // -----------------------------------------------------------------------------------------
    // Documents

    /// A file was opened: start its server (once per language and package) and open it there.
    /// `filetype` in copane's names ("typescriptreact", "rust"…); `None` guesses from the path.
    /// Looking up the server touches the disk (PATH, package markers) the first time per folder.
    pub fn open(&mut self, path: &Path, filetype: Option<&str>, text: &str) {
        if self.stopped || self.docs.contains_key(path) || self.no_server.contains(path) {
            return;
        }
        let Some(ft) = filetype.or_else(|| crate::servers::filetype_of(path)) else {
            self.no_server.insert(path.to_owned());
            return;
        };
        let Some(spec) = self.resolver.server_for(ft, Some(path)) else {
            self.no_server.insert(path.to_owned());
            self.missing(ft);
            return;
        };
        self.start(path, ft, spec, text);
        self.rearm();
    }

    fn missing(&mut self, filetype: &str) {
        if self.resolver.is_overridden(filetype) {
            return;
        }
        let Some(hint) = install_hint(filetype) else {
            return;
        };
        if self.told.insert(hint.to_owned()) {
            self.events.push(LspEvent::Missing {
                filetype: filetype.to_owned(),
                hint: hint.to_owned(),
            });
            (self.wake)();
        }
    }

    fn start(&mut self, path: &Path, filetype: &str, spec: ServerSpec, text: &str) {
        let key = client_key(&spec);
        if !self.clients.contains_key(&key) {
            if self.gave_up(&key) {
                return;
            }
            let id = self.next_client;
            self.next_client += 1;
            let label = spec.label(&self.root);
            let (state, proc) = match client::spawn(id, &spec, self.tx.clone(), self.wake.clone()) {
                Ok(p) => (ServerState::Starting, Some(p)),
                Err(e) => {
                    let program = spec.command.first().map(String::as_str).unwrap_or("");
                    let message = if e.kind() == std::io::ErrorKind::NotFound {
                        format!("{label}: `{program}` not found")
                    } else {
                        format!("{label}: could not start `{program}`: {e}")
                    };
                    self.events.push(LspEvent::ServerFailed {
                        server: label,
                        message,
                    });
                    (self.wake)();
                    (ServerState::Failed, None)
                }
            };
            let client = Client {
                id,
                spec: spec.clone(),
                state,
                proc,
                caps: Value::Null,
                idle_at: None,
                pull_now: HashSet::new(),
                pull_at: None,
                pull_others_at: None,
                last_changed: None,
                last_pull_others: None,
            };
            self.clients.insert(key.clone(), client);
        }
        let Some(client) = self.clients.get_mut(&key) else {
            return;
        };
        let Some(proc) = client
            .proc
            .as_ref()
            .filter(|_| client.state != ServerState::Failed)
        else {
            return;
        };
        client.idle_at = None;
        let doc = Doc {
            client_key: key.clone(),
            filetype: filetype.to_owned(),
            language_id: spec.language_id(filetype),
            version: 1,
            text: text.to_owned(),
            change_at: None,
        };
        // Sent once the server answered `initialize`.
        proc.conn.notify(
            "textDocument/didOpen",
            json!({ "textDocument": {
                "uri": path_to_uri(path), "languageId": doc.language_id, "version": doc.version, "text": doc.text,
            } }),
        );
        let ready = client.state == ServerState::Ready;
        self.docs.insert(path.to_owned(), doc);
        if ready {
            self.schedule_pull(&key, path);
        }
    }

    /// The text of an open file changed (full text; sent after `change_delay` of quiet).
    pub fn change(&mut self, path: &Path, text: &str) {
        let delay = self.change_delay;
        let Some(doc) = self.docs.get_mut(path) else {
            return;
        };
        if doc.text == text && doc.change_at.is_none() {
            return;
        }
        doc.text = text.to_owned();
        doc.change_at = Some(Instant::now() + delay);
        self.rearm();
    }

    /// Send a waiting change now (before asking the server something).
    fn flush(&mut self, path: &Path) {
        let Some(doc) = self.docs.get_mut(path) else {
            return;
        };
        if doc.change_at.take().is_none() {
            return;
        }
        doc.version += 1;
        let Some(client) = self.clients.get(&doc.client_key) else {
            return;
        };
        let Some(proc) = &client.proc else { return };
        proc.conn.notify(
            "textDocument/didChange",
            json!({
                "textDocument": { "uri": path_to_uri(path), "version": doc.version },
                "contentChanges": [{ "text": doc.text }],
            }),
        );
        let key = doc.client_key.clone();
        self.schedule_pull(&key, path);
    }

    /// The file was saved (sent when the server asks for saves).
    pub fn save(&mut self, path: &Path) {
        self.flush(path);
        let Some(doc) = self.docs.get(path) else {
            return;
        };
        let Some(client) = self.clients.get(&doc.client_key) else {
            return;
        };
        let Some(proc) = &client.proc else { return };
        let save = &client.caps["textDocumentSync"]["save"];
        if save.is_null() || save == &Value::Bool(false) {
            return;
        }
        let mut params = json!({ "textDocument": { "uri": path_to_uri(path) } });
        if save["includeText"] == Value::Bool(true) {
            params["text"] = Value::String(doc.text.clone());
        }
        proc.conn.notify("textDocument/didSave", params);
    }

    /// The file was closed: its diagnostics go, and its server stops after `idle_stop` when no
    /// other file uses it.
    pub fn close(&mut self, path: &Path) {
        self.no_server.remove(path);
        self.reopen.retain(|(p, _, _)| p != path);
        self.pulls.remove(path);
        let Some(doc) = self.docs.remove(path) else {
            return;
        };
        if self.diags.remove(path).is_some() {
            self.events.push(LspEvent::Diagnostics {
                path: path.to_owned(),
                diagnostics: Vec::new(),
            });
            (self.wake)();
        }
        let in_use = self.docs.values().any(|d| d.client_key == doc.client_key);
        if let Some(client) = self.clients.get_mut(&doc.client_key) {
            client.pull_now.remove(path);
            if let Some(proc) = &client.proc {
                proc.conn.notify(
                    "textDocument/didClose",
                    json!({ "textDocument": { "uri": path_to_uri(path) } }),
                );
            }
            if !in_use {
                client.idle_at = Some(Instant::now() + self.idle_stop);
            }
        }
        self.rearm();
    }

    /// A file was renamed or moved: closed under its old path, opened under the new one.
    pub fn rename_file(&mut self, from: &Path, to: &Path, text: &str) {
        let filetype = self.docs.get(from).map(|d| d.filetype.clone());
        self.close(from);
        self.open(
            to,
            filetype
                .as_deref()
                .filter(|_| crate::servers::filetype_of(to).is_none()),
            text,
        );
    }

    /// Forget cached "no server" answers and lookups (after installing a server).
    pub fn rescan(&mut self) {
        self.no_server.clear();
        self.told.clear();
        self.resolver.clear_cache();
    }

    // -----------------------------------------------------------------------------------------
    // Diagnostics and status

    pub fn diagnostics(&self, path: &Path) -> &[Diagnostic] {
        self.diags.get(path).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Every diagnostic in open files: errors first, then by path and line.
    pub fn all_diagnostics(&self) -> Vec<(PathBuf, Diagnostic)> {
        let mut out: Vec<(PathBuf, Diagnostic)> = self
            .diags
            .iter()
            .flat_map(|(p, list)| list.iter().map(move |d| (p.clone(), d.clone())))
            .collect();
        out.sort_by(|a, b| {
            a.1.severity
                .cmp(&b.1.severity)
                .then_with(|| a.0.cmp(&b.0))
                .then(a.1.range.start.line.cmp(&b.1.range.start.line))
        });
        out
    }

    /// Diagnostics touching a line, most severe first.
    pub fn diagnostics_at_line(&self, path: &Path, line: u32) -> Vec<&Diagnostic> {
        let mut out: Vec<&Diagnostic> = self
            .diagnostics(path)
            .iter()
            .filter(|d| d.range.start.line <= line && line <= d.range.end.line)
            .collect();
        out.sort_by_key(|d| d.severity);
        out
    }

    /// (errors, warnings) in open files.
    pub fn counts(&self) -> (usize, usize) {
        let all = self.diags.values().flatten();
        all.fold((0, 0), |(e, w), d| match d.severity {
            Severity::Error => (e + 1, w),
            Severity::Warning => (e, w + 1),
            _ => (e, w),
        })
    }

    pub fn servers(&self) -> Vec<ServerInfo> {
        let mut out: Vec<ServerInfo> = self
            .clients
            .values()
            .map(|c| ServerInfo {
                key: c.spec.key.clone(),
                root: c.spec.root.clone(),
                label: c.spec.label(&self.root),
                state: c.state,
            })
            .collect();
        out.sort_by(|a, b| a.label.cmp(&b.label));
        out
    }

    /// Short status for the status bar: which servers run (`rust`), start (`rust…`) or failed (`rust ✗`).
    pub fn status(&self) -> String {
        let mut parts: Vec<String> = self
            .servers()
            .into_iter()
            .map(|s| match s.state {
                ServerState::Ready => s.label,
                ServerState::Starting => format!("{}…", s.label),
                ServerState::Failed => format!("{} ✗", s.label),
            })
            .collect();
        let now = Instant::now();
        for (key, times) in &self.crashes {
            let recent = times
                .iter()
                .filter(|t| now.duration_since(**t) < Duration::from_secs(300))
                .count();
            if !self.clients.contains_key(key) && recent >= 3 {
                parts.push(format!("{} ✗", key.split('\0').next().unwrap_or(key)));
            }
        }
        parts.join(" ")
    }

    /// The file is open in a server that hasn't failed.
    pub fn has_server(&self, path: &Path) -> bool {
        self.docs
            .get(path)
            .and_then(|d| self.clients.get(&d.client_key))
            .is_some_and(|c| c.state != ServerState::Failed)
    }

    // -----------------------------------------------------------------------------------------
    // Requests: each returns at once with an id (None: no server for the file); the answer
    // comes from `poll` as `LspEvent::Response`.

    fn request(
        &mut self,
        path: &Path,
        method: &str,
        params: Value,
        kind: ReqKind,
    ) -> Option<RequestId> {
        self.request_with_timeout(path, method, params, kind, REQUEST_TIMEOUT)
    }

    fn request_with_timeout(
        &mut self,
        path: &Path,
        method: &str,
        params: Value,
        kind: ReqKind,
        timeout: Duration,
    ) -> Option<RequestId> {
        if !self.has_server(path) {
            return None;
        }
        self.flush(path);
        let doc = self.docs.get(path)?;
        let proc = self.clients.get(&doc.client_key)?.proc.as_ref()?;
        let id = RequestId(self.next_request);
        self.next_request += 1;
        proc.conn.request(method, params, kind, id, path, timeout);
        self.rearm();
        Some(id)
    }

    /// An answer known without asking the server.
    fn answer_now(&mut self, path: &Path, response: LspResponse) -> Option<RequestId> {
        let id = RequestId(self.next_request);
        self.next_request += 1;
        self.events.push(LspEvent::Response {
            id,
            path: path.to_owned(),
            result: Ok(response),
        });
        (self.wake)();
        Some(id)
    }

    fn at(path: &Path, pos: Position) -> Value {
        json!({ "textDocument": { "uri": path_to_uri(path) }, "position": pos })
    }

    pub fn completion(&mut self, path: &Path, pos: Position) -> Option<RequestId> {
        self.request(
            path,
            "textDocument/completion",
            Self::at(path, pos),
            ReqKind::Completion,
        )
    }

    pub fn hover(&mut self, path: &Path, pos: Position) -> Option<RequestId> {
        self.request(
            path,
            "textDocument/hover",
            Self::at(path, pos),
            ReqKind::Hover,
        )
    }

    pub fn signature_help(&mut self, path: &Path, pos: Position) -> Option<RequestId> {
        self.request(
            path,
            "textDocument/signatureHelp",
            Self::at(path, pos),
            ReqKind::SignatureHelp,
        )
    }

    pub fn definition(&mut self, path: &Path, pos: Position) -> Option<RequestId> {
        self.request(
            path,
            "textDocument/definition",
            Self::at(path, pos),
            ReqKind::Definition,
        )
    }

    /// Every use of the symbol, its declaration included.
    pub fn references(&mut self, path: &Path, pos: Position) -> Option<RequestId> {
        let mut params = Self::at(path, pos);
        params["context"] = json!({ "includeDeclaration": true });
        self.request(path, "textDocument/references", params, ReqKind::References)
    }

    pub fn rename(&mut self, path: &Path, pos: Position, new_name: &str) -> Option<RequestId> {
        let mut params = Self::at(path, pos);
        params["newName"] = json!(new_name);
        self.request(path, "textDocument/rename", params, ReqKind::Rename)
    }

    /// Quick fixes, refactors and source actions for a range (with the diagnostics touching
    /// it); `only` filters by kind (e.g. `["source.organizeImports"]`).
    pub fn code_actions(
        &mut self,
        path: &Path,
        range: Range,
        only: Option<&[&str]>,
    ) -> Option<RequestId> {
        let client = self
            .docs
            .get(path)
            .and_then(|d| self.clients.get(&d.client_key))?;
        if client.state == ServerState::Ready && client.caps["codeActionProvider"].is_null() {
            return self.answer_now(path, LspResponse::CodeActions(Vec::new()));
        }
        let diagnostics: Vec<Value> = self
            .diagnostics(path)
            .iter()
            .filter(|d| d.range.touches(&range))
            .map(|d| d.raw.clone())
            .collect();
        let mut context = json!({ "diagnostics": diagnostics, "triggerKind": 1 });
        if let Some(only) = only {
            context["only"] = json!(only);
        }
        let params = json!({ "textDocument": { "uri": path_to_uri(path) }, "range": range, "context": context });
        self.request(
            path,
            "textDocument/codeAction",
            params,
            ReqKind::CodeActions,
        )
    }

    /// Fill in a code action's edit when the server sends it lazily (answered at once when
    /// there is nothing to resolve).
    pub fn resolve_code_action(&mut self, path: &Path, action: &CodeAction) -> Option<RequestId> {
        let client = self
            .docs
            .get(path)
            .and_then(|d| self.clients.get(&d.client_key))?;
        let resolves = client.caps["codeActionProvider"]["resolveProvider"] == Value::Bool(true);
        let bare_command = action.raw.get("command").is_some_and(Value::is_string);
        if action.edit.is_some() || bare_command || !resolves {
            return self.answer_now(path, LspResponse::ResolvedCodeAction(action.clone()));
        }
        let raw = action.raw.clone();
        self.request(
            path,
            "codeAction/resolve",
            raw,
            ReqKind::ResolveCodeAction(Box::new(action.clone())),
        )
    }

    /// Run a server command; edits it makes arrive as `LspEvent::ApplyEdit`.
    pub fn execute_command(&mut self, path: &Path, command: &LspCommand) -> Option<RequestId> {
        let mut params = json!({ "command": command.command });
        if let Some(args) = &command.arguments {
            params["arguments"] = args.clone();
        }
        self.request(
            path,
            "workspace/executeCommand",
            params,
            ReqKind::ExecuteCommand,
        )
    }

    /// Format the whole file; the edits are for the text as sent now.
    pub fn formatting(
        &mut self,
        path: &Path,
        tab_size: u32,
        insert_spaces: bool,
    ) -> Option<RequestId> {
        let params = json!({
            "textDocument": { "uri": path_to_uri(path) },
            "options": { "tabSize": tab_size, "insertSpaces": insert_spaces },
        });
        self.request(path, "textDocument/formatting", params, ReqKind::Formatting)
    }

    /// Every symbol in a file, flattened (classes and their members), in file order.
    pub fn document_symbols(&mut self, path: &Path) -> Option<RequestId> {
        let params = json!({ "textDocument": { "uri": path_to_uri(path) } });
        self.request(
            path,
            "textDocument/documentSymbol",
            params,
            ReqKind::DocumentSymbols,
        )
    }

    /// Symbols across the project matching `query`, through the server of an open file.
    pub fn workspace_symbols(&mut self, query: &str, via_path: &Path) -> Option<RequestId> {
        let params = json!({ "query": query });
        self.request_with_timeout(
            via_path,
            "workspace/symbol",
            params,
            ReqKind::WorkspaceSymbols,
            Duration::from_secs(15),
        )
    }

    // -----------------------------------------------------------------------------------------
    // Pull diagnostics

    /// Servers with pull diagnostics: re-ask for the changed document soon, and for the server's
    /// other open documents (an edit can fix or break them too) once typing has been quiet a
    /// while, at most every 10 s.
    fn schedule_pull(&mut self, key: &str, changed: &Path) {
        let Some(c) = self.clients.get_mut(key) else {
            return;
        };
        if !c.pulls_diagnostics() {
            return;
        }
        let now = Instant::now();
        c.pull_now.insert(changed.to_owned());
        c.pull_at = Some(now + Duration::from_millis(250));
        c.last_changed = Some(changed.to_owned());
        let others = c
            .last_pull_others
            .map_or(now, |t| t + Duration::from_secs(10))
            .max(now + Duration::from_secs(2));
        c.pull_others_at = Some(others);
    }

    fn pull(&mut self, key: &str, path: &Path) {
        if !self.docs.contains_key(path) {
            return;
        }
        let Some(proc) = self.clients.get(key).and_then(|c| c.proc.as_ref()) else {
            return;
        };
        self.pull_seq += 1;
        let seq = self.pull_seq;
        self.pulls.insert(path.to_owned(), seq);
        let params = json!({ "textDocument": { "uri": path_to_uri(path) } });
        proc.conn.request(
            "textDocument/diagnostic",
            params,
            ReqKind::PullDiagnostics { seq },
            RequestId(0),
            path,
            REQUEST_TIMEOUT,
        );
    }

    fn set_diagnostics(&mut self, path: &Path, diags: Vec<Diagnostic>) {
        // Only kept for open files; the tree and editor show those.
        if !self.docs.contains_key(path) {
            return;
        }
        // Hints (e.g. "declared but never used") are not problems; leave them out.
        let next: Vec<Diagnostic> = diags
            .into_iter()
            .filter(|d| d.severity < Severity::Hint)
            .collect();
        // Servers often send the same list again; nothing to redraw then.
        if self
            .diags
            .get(path)
            .map_or(next.is_empty(), |old| *old == next)
        {
            return;
        }
        self.diags.insert(path.to_owned(), next.clone());
        self.events.push(LspEvent::Diagnostics {
            path: path.to_owned(),
            diagnostics: next,
        });
    }

    // -----------------------------------------------------------------------------------------
    // Poll

    /// Everything that happened since the last call. Also runs due timers (debounced changes,
    /// pulls, idle stops, restarts) and times out requests. Cheap when there is nothing to do.
    pub fn poll(&mut self) -> Vec<LspEvent> {
        while let Ok(msg) = self.rx.try_recv() {
            self.handle(msg);
        }
        self.run_timers();
        self.rearm();
        std::mem::take(&mut self.events)
    }

    fn client_by_id(&self, id: u64) -> Option<String> {
        self.clients
            .iter()
            .find(|(_, c)| c.id == id)
            .map(|(k, _)| k.clone())
    }

    fn handle(&mut self, msg: Internal) {
        match msg {
            Internal::Ready { client, caps } => {
                let Some(key) = self.client_by_id(client) else {
                    return;
                };
                let paths: Vec<PathBuf> = self
                    .docs
                    .iter()
                    .filter(|(_, d)| d.client_key == key)
                    .map(|(p, _)| p.clone())
                    .collect();
                let Some(c) = self.clients.get_mut(&key) else {
                    return;
                };
                c.state = ServerState::Ready;
                c.caps = caps;
                self.events.push(LspEvent::ServerReady {
                    server: c.spec.label(&self.root),
                });
                for p in paths {
                    self.schedule_pull(&key, &p);
                }
            }
            Internal::InitFailed { client, message } => {
                let Some(key) = self.client_by_id(client) else {
                    return;
                };
                self.fail(&key, message);
            }
            Internal::Response {
                handle,
                path,
                result,
            } => {
                self.events.push(LspEvent::Response {
                    id: handle,
                    path,
                    result,
                });
            }
            Internal::Pulled {
                client,
                path,
                seq,
                diagnostics,
            } => {
                if self.pulls.get(&path) != Some(&seq) {
                    return;
                }
                self.pulls.remove(&path);
                let same_client = self
                    .docs
                    .get(&path)
                    .and_then(|d| self.clients.get(&d.client_key))
                    .is_some_and(|c| c.id == client);
                if let (true, Some(d)) = (same_client, diagnostics) {
                    self.set_diagnostics(&path, d);
                }
            }
            Internal::Diagnostics {
                path,
                version,
                diagnostics,
            } => {
                // Diagnostics for a version the editor has since changed are stale: newer ones follow.
                let Some(doc) = self.docs.get(&path) else {
                    return;
                };
                if version.is_none_or(|v| v >= doc.version) {
                    self.set_diagnostics(&path, diagnostics);
                }
            }
            Internal::ApplyEdit { label, edits } => {
                self.events.push(LspEvent::ApplyEdit { label, edits })
            }
            Internal::Exited { client } => {
                let Some(key) = self.client_by_id(client) else {
                    return;
                };
                if self
                    .clients
                    .get(&key)
                    .is_some_and(|c| c.state != ServerState::Failed)
                {
                    self.died(&key);
                }
            }
        }
    }

    /// `initialize` failed: the server is stopped and not tried again; its files have no server.
    fn fail(&mut self, key: &str, message: String) {
        let Some(c) = self.clients.get_mut(key) else {
            return;
        };
        c.state = ServerState::Failed;
        let label = c.spec.label(&self.root);
        let tail = c
            .proc
            .as_ref()
            .map(|p| p.conn.stderr_tail())
            .unwrap_or_default();
        if let Some(p) = c.proc.take() {
            client::kill(p);
        }
        self.drop_docs_of(key);
        let message = if tail.is_empty() {
            format!("{label}: {message}")
        } else {
            format!("{label}: {message}\n{tail}")
        };
        self.events.push(LspEvent::ServerFailed {
            server: label,
            message,
        });
    }

    /// Forget a server's documents and their (now stale) diagnostics; returns them.
    fn drop_docs_of(&mut self, key: &str) -> Vec<(PathBuf, String, String)> {
        let paths: Vec<PathBuf> = self
            .docs
            .iter()
            .filter(|(_, d)| d.client_key == key)
            .map(|(p, _)| p.clone())
            .collect();
        let mut out = Vec::new();
        for p in paths {
            if let Some(doc) = self.docs.remove(&p) {
                out.push((p.clone(), doc.filetype, doc.text));
            }
            self.pulls.remove(&p);
            if self.diags.remove(&p).is_some() {
                self.events.push(LspEvent::Diagnostics {
                    path: p,
                    diagnostics: Vec::new(),
                });
            }
        }
        out
    }

    /// A server went away on its own: forget its documents and start it again for them, unless
    /// it died 3 times in 5 minutes.
    fn died(&mut self, key: &str) {
        let Some(mut c) = self.clients.remove(key) else {
            return;
        };
        let label = c.spec.label(&self.root);
        let mut message = format!("{label} stopped");
        if let Some(p) = c.proc.take() {
            let tail = p.conn.stderr_tail();
            if !tail.is_empty() {
                message = format!("{message}\n{tail}");
            }
            client::kill(p);
        }
        let docs = self.drop_docs_of(key);
        self.crashes
            .entry(key.to_owned())
            .or_default()
            .push(Instant::now());
        let restarting = !self.gave_up(key);
        if restarting {
            self.reopen.extend(docs);
            // A moment's pause, so a server that dies at start can't spin.
            self.restart_at = Some(Instant::now() + Duration::from_millis(500));
        }
        self.events.push(LspEvent::ServerExited {
            server: label,
            message,
            restarting,
        });
    }

    /// Crashed 3 times in the last 5 minutes: not started again for now.
    fn gave_up(&mut self, key: &str) -> bool {
        let now = Instant::now();
        let Some(times) = self.crashes.get_mut(key) else {
            return false;
        };
        times.retain(|t| now.duration_since(*t) < Duration::from_secs(300));
        times.len() >= 3
    }

    fn run_timers(&mut self) {
        let now = Instant::now();
        let due_changes: Vec<PathBuf> = self
            .docs
            .iter()
            .filter(|(_, d)| d.change_at.is_some_and(|t| t <= now))
            .map(|(p, _)| p.clone())
            .collect();
        for p in due_changes {
            self.flush(&p);
        }

        let keys: Vec<String> = self.clients.keys().cloned().collect();
        for key in keys {
            let Some(c) = self.clients.get_mut(&key) else {
                continue;
            };
            if c.pull_at.is_some_and(|t| t <= now) {
                c.pull_at = None;
                let paths: Vec<PathBuf> = c.pull_now.drain().collect();
                for p in paths {
                    self.pull(&key, &p);
                }
            }
            let Some(c) = self.clients.get_mut(&key) else {
                continue;
            };
            if c.pull_others_at.is_some_and(|t| t <= now) {
                c.pull_others_at = None;
                c.last_pull_others = Some(now);
                let changed = c.last_changed.clone();
                let others: Vec<PathBuf> = self
                    .docs
                    .iter()
                    .filter(|(p, d)| d.client_key == key && Some(*p) != changed.as_ref())
                    .map(|(p, _)| p.clone())
                    .collect();
                for p in others {
                    self.pull(&key, &p);
                }
            }
            let Some(c) = self.clients.get(&key) else {
                continue;
            };
            if c.idle_at.is_some_and(|t| t <= now)
                && !self.docs.values().any(|d| d.client_key == key)
            {
                if let Some(mut c) = self.clients.remove(&key) {
                    if let Some(p) = c.proc.take() {
                        client::stop_in_background(p);
                    }
                    self.events.push(LspEvent::ServerStopped {
                        server: c.spec.label(&self.root),
                    });
                }
            } else if let Some(c) = self.clients.get_mut(&key) {
                c.idle_at = c.idle_at.filter(|t| *t > now);
            }
        }

        // Requests past their time.
        let mut expired = Vec::new();
        for (key, c) in &self.clients {
            if let Some(p) = &c.proc {
                expired.extend(
                    p.conn
                        .take_expired(now)
                        .into_iter()
                        .map(|e| (key.clone(), e)),
                );
            }
        }
        for (key, p) in expired {
            match p.kind {
                ReqKind::Initialize => self.fail(&key, "initialize timed out".into()),
                ReqKind::Shutdown | ReqKind::PullDiagnostics { .. } => {}
                _ => self.events.push(LspEvent::Response {
                    id: p.handle,
                    path: p.path,
                    result: Err(format!("{} timed out", p.method)),
                }),
            }
        }

        if self.restart_at.is_some_and(|t| t <= now) {
            self.restart_at = None;
            for (path, filetype, text) in std::mem::take(&mut self.reopen) {
                self.open(&path, Some(&filetype), &text);
            }
        }
    }

    /// Set the timer to the next deadline (or wake the UI now when events wait).
    fn rearm(&self) {
        if self.stopped {
            return self.timer.set(None);
        }
        let mut next: Option<Instant> = self.restart_at;
        let mut add = |t: Option<Instant>| {
            if let Some(t) = t {
                next = Some(next.map_or(t, |n| n.min(t)));
            }
        };
        for d in self.docs.values() {
            add(d.change_at);
        }
        for c in self.clients.values() {
            add(c.pull_at);
            add(c.pull_others_at);
            add(c.idle_at);
            add(c.proc.as_ref().and_then(|p| p.conn.earliest_deadline()));
        }
        self.timer.set(next);
    }

    // -----------------------------------------------------------------------------------------
    // Shutdown

    /// Stop every server: `shutdown` + `exit`, killing those that don't go within about a
    /// second. Blocks up to ~2 s (only while servers dawdle). Further calls do nothing.
    pub fn shutdown(&mut self) {
        if self.stopped {
            return;
        }
        self.stopped = true;
        self.timer.set(None);
        let procs: Vec<Process> = self
            .clients
            .drain()
            .filter_map(|(_, mut c)| c.proc.take())
            .collect();
        self.docs.clear();
        self.reopen.clear();
        client::stop_all(procs, Duration::from_secs(1));
    }
}

impl Drop for LspManager {
    fn drop(&mut self) {
        self.shutdown();
    }
}
