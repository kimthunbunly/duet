//! One running language server: its process, the writer (shared with the reader thread), the
//! requests in flight, and the reader thread that parses answers into [`Internal`] messages.

use crate::edits::workspace_edit_files;
use crate::rpc::{FrameParser, encode};
use crate::servers::ServerSpec;
use crate::types::*;
use crate::uri::{path_to_uri, uri_to_path};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

pub(crate) type Wake = Arc<dyn Fn() + Send + Sync>;

/// What a request is for: how its answer is parsed.
#[derive(Debug, Clone)]
pub(crate) enum ReqKind {
    Initialize,
    Shutdown,
    Completion,
    Hover,
    SignatureHelp,
    Definition,
    References,
    Rename,
    CodeActions,
    ResolveCodeAction(Box<CodeAction>),
    ExecuteCommand,
    Formatting,
    DocumentSymbols,
    WorkspaceSymbols,
    PullDiagnostics { seq: u64 },
}

#[derive(Debug)]
pub(crate) struct Pending {
    pub kind: ReqKind,
    pub handle: RequestId,
    pub path: PathBuf,
    pub method: String,
    pub deadline: Instant,
}

/// From the reader threads to the manager (drained in `poll`).
pub(crate) enum Internal {
    Ready {
        client: u64,
        caps: Value,
    },
    InitFailed {
        client: u64,
        message: String,
    },
    Response {
        handle: RequestId,
        path: PathBuf,
        result: Result<LspResponse, String>,
    },
    Pulled {
        client: u64,
        path: PathBuf,
        seq: u64,
        diagnostics: Option<Vec<Diagnostic>>,
    },
    Diagnostics {
        path: PathBuf,
        version: Option<i64>,
        diagnostics: Vec<Diagnostic>,
    },
    ApplyEdit {
        label: Option<String>,
        edits: crate::edits::FileEdits,
    },
    Exited {
        client: u64,
    },
}

struct Out {
    stdin: Option<ChildStdin>,
    /// `initialize` answered: other messages may go out (before that they wait in `queue`).
    ready: bool,
    queue: Vec<Vec<u8>>,
}

/// The connection, shared by the manager (writes) and the reader thread (answers, ready).
pub(crate) struct Conn {
    pub id: u64,
    out: Mutex<Out>,
    pending: Mutex<HashMap<i64, Pending>>,
    next_id: AtomicI64,
    stderr_tail: Mutex<VecDeque<String>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Conn {
    fn write_locked(out: &mut Out, bytes: &[u8]) {
        let Some(stdin) = out.stdin.as_mut() else {
            return;
        };
        if stdin.write_all(bytes).and_then(|_| stdin.flush()).is_err() {
            // The server is gone; the reader sees the end of its output and reports it.
            out.stdin = None;
        }
    }

    /// Send now (`force`: also before `initialize` was answered), else once it was.
    fn send(&self, msg: &Value, force: bool) {
        let bytes = encode(msg);
        let mut out = lock(&self.out);
        if out.ready || force {
            Self::write_locked(&mut out, &bytes);
        } else {
            out.queue.push(bytes);
        }
    }

    pub fn notify(&self, method: &str, params: Value) {
        self.send(
            &json!({ "jsonrpc": "2.0", "method": method, "params": params }),
            false,
        );
    }

    pub fn request(
        &self,
        method: &str,
        params: Value,
        kind: ReqKind,
        handle: RequestId,
        path: &Path,
        timeout: Duration,
    ) -> i64 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let force = matches!(kind, ReqKind::Initialize);
        lock(&self.pending).insert(
            id,
            Pending {
                kind,
                handle,
                path: path.to_owned(),
                method: method.to_owned(),
                deadline: Instant::now() + timeout,
            },
        );
        self.send(
            &json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }),
            force,
        );
        id
    }

    fn respond(&self, id: &Value, result: Value) {
        self.send(
            &json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            true,
        );
    }

    /// `initialize` answered: say `initialized`, then send what waited.
    fn mark_ready(&self) {
        let mut out = lock(&self.out);
        let init = encode(&json!({ "jsonrpc": "2.0", "method": "initialized", "params": {} }));
        Self::write_locked(&mut out, &init);
        for bytes in std::mem::take(&mut out.queue) {
            Self::write_locked(&mut out, &bytes);
        }
        out.ready = true;
    }

    pub fn is_ready(&self) -> bool {
        lock(&self.out).ready
    }

    pub fn close_stdin(&self) {
        let mut out = lock(&self.out);
        out.stdin = None;
        out.queue.clear();
    }

    pub fn is_pending(&self, id: i64) -> bool {
        lock(&self.pending).contains_key(&id)
    }

    /// Requests past their deadline (removed).
    pub fn take_expired(&self, now: Instant) -> Vec<Pending> {
        let mut pending = lock(&self.pending);
        let ids: Vec<i64> = pending
            .iter()
            .filter(|(_, p)| p.deadline <= now)
            .map(|(id, _)| *id)
            .collect();
        ids.into_iter()
            .filter_map(|id| pending.remove(&id))
            .collect()
    }

    pub fn earliest_deadline(&self) -> Option<Instant> {
        lock(&self.pending).values().map(|p| p.deadline).min()
    }

    /// The server's last lines of stderr, for error messages.
    pub fn stderr_tail(&self) -> String {
        lock(&self.stderr_tail)
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// A running server process.
pub(crate) struct Process {
    pub conn: Arc<Conn>,
    pub child: Child,
}

/// The client capabilities copane announces (snippets off, UTF-16 positions).
fn client_capabilities() -> Value {
    json!({
        "general": { "positionEncodings": ["utf-16"] },
        "workspace": {
            "workspaceFolders": true,
            "configuration": true,
            "symbol": {},
            "applyEdit": true,
            "workspaceEdit": { "documentChanges": true },
        },
        "textDocument": {
            "synchronization": { "didSave": true, "dynamicRegistration": false },
            "publishDiagnostics": { "relatedInformation": false, "versionSupport": true },
            "diagnostic": { "dynamicRegistration": false },
            "completion": { "completionItem": { "snippetSupport": false, "labelDetailsSupport": true } },
            "hover": { "contentFormat": ["markdown", "plaintext"] },
            "definition": { "linkSupport": true },
            "references": {},
            "documentSymbol": { "hierarchicalDocumentSymbolSupport": true },
            "signatureHelp": { "signatureInformation": {
                "parameterInformation": { "labelOffsetSupport": true },
                "activeParameterSupport": true,
            } },
            "rename": { "prepareSupport": false },
            "formatting": {},
            "codeAction": {
                "codeActionLiteralSupport": { "codeActionKind": { "valueSet": [
                    "quickfix", "refactor", "refactor.extract", "refactor.inline", "refactor.rewrite",
                    "source", "source.organizeImports", "source.fixAll",
                ] } },
                "isPreferredSupport": true,
                "disabledSupport": true,
                "dataSupport": true,
                "resolveSupport": { "properties": ["edit"] },
            },
        },
    })
}

/// Start a server in `root` and send `initialize`; answers arrive on `tx`.
pub(crate) fn spawn(
    id: u64,
    spec: &ServerSpec,
    tx: Sender<Internal>,
    wake: Wake,
) -> std::io::Result<Process> {
    let (program, args) = spec
        .command
        .split_first()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "empty command"))?;
    // A server's project: ssh runs it there (see `remote`).
    let mut cmd = match &spec.launch {
        Some(l) => {
            let mut cmd = Command::new(&l.program);
            cmd.args(&l.args).current_dir(&l.cwd);
            cmd
        }
        None => {
            let mut cmd = Command::new(program);
            cmd.args(args).current_dir(&spec.root);
            cmd
        }
    };
    cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn()?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let conn = Arc::new(Conn {
        id,
        out: Mutex::new(Out {
            stdin: child.stdin.take(),
            ready: false,
            queue: Vec::new(),
        }),
        pending: Mutex::new(HashMap::new()),
        next_id: AtomicI64::new(1),
        stderr_tail: Mutex::new(VecDeque::new()),
    });
    if let Some(stderr) = stderr {
        let conn = conn.clone();
        let _ = thread::Builder::new()
            .name(format!("lsp-stderr-{}", spec.key))
            .spawn(move || {
                for line in BufReader::new(stderr).lines() {
                    let Ok(line) = line else { break };
                    let mut tail = lock(&conn.stderr_tail);
                    tail.push_back(line);
                    if tail.len() > 20 {
                        tail.pop_front();
                    }
                }
            });
    }
    if let Some(stdout) = stdout {
        let conn = conn.clone();
        thread::Builder::new()
            .name(format!("lsp-{}", spec.key))
            .spawn(move || read_loop(stdout, conn, tx, wake))?;
    }
    let root_uri = path_to_uri(&spec.root);
    let name = spec
        .root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "workspace".into());
    let mut params = json!({
        // Our pid means nothing on a server: a server that watches its parent would exit.
        "processId": if spec.launch.is_some() { Value::Null } else { json!(std::process::id()) },
        "clientInfo": { "name": "duet" },
        "rootUri": root_uri,
        "rootPath": spec.root,
        "workspaceFolders": [{ "uri": root_uri, "name": name }],
        "capabilities": client_capabilities(),
    });
    if let Some(opts) = &spec.initialization_options {
        params["initializationOptions"] = opts.clone();
    }
    conn.request(
        "initialize",
        params,
        ReqKind::Initialize,
        RequestId(0),
        &spec.root,
        Duration::from_secs(30),
    );
    Ok(Process { conn, child })
}

fn read_loop(mut stdout: impl Read, conn: Arc<Conn>, tx: Sender<Internal>, wake: Wake) {
    let mut parser = FrameParser::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = match stdout.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        parser.push(&buf[..n]);
        let mut sent = false;
        while let Some(msg) = parser.next_message() {
            if let Some(internal) = dispatch(&conn, msg) {
                sent |= tx.send(internal).is_ok();
            }
        }
        if sent {
            wake();
        }
    }
    let _ = tx.send(Internal::Exited { client: conn.id });
    wake();
}

/// Handle one message from the server; what the manager must know is returned.
fn dispatch(conn: &Conn, msg: Value) -> Option<Internal> {
    let method = msg.get("method").and_then(Value::as_str).map(str::to_owned);
    let id = msg.get("id").filter(|v| !v.is_null()).cloned();
    let params = msg.get("params").cloned().unwrap_or(Value::Null);
    match (method, id) {
        // A request from the server: answer at once.
        (Some(method), Some(id)) => {
            let (result, internal) = server_request(&method, &params);
            conn.respond(&id, result);
            internal
        }
        (Some(method), None) => {
            if method == "textDocument/publishDiagnostics" {
                let uri = params.get("uri")?.as_str()?;
                return Some(Internal::Diagnostics {
                    path: uri_to_path(uri),
                    version: params.get("version").and_then(Value::as_i64),
                    diagnostics: parse_diagnostics(
                        params.get("diagnostics").unwrap_or(&Value::Null),
                    ),
                });
            }
            None
        }
        (None, Some(id)) => {
            let pending = lock(&conn.pending).remove(&id.as_i64()?)?;
            let result = match msg.get("error") {
                Some(e) if !e.is_null() => Err(e
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("request failed")
                    .to_owned()),
                _ => Ok(msg.get("result").cloned().unwrap_or(Value::Null)),
            };
            response(conn, pending, result)
        }
        (None, None) => None,
    }
}

/// The answer to a server-to-client request, and what to tell the manager.
fn server_request(method: &str, params: &Value) -> (Value, Option<Internal>) {
    match method {
        // Defaults everywhere, except: renaming a symbol renames it (not just a local import alias).
        "workspace/configuration" => {
            let items = params
                .get("items")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let result = items
                .iter()
                .map(|item| match item.get("section").and_then(Value::as_str) {
                    Some("typescript" | "javascript" | "js/ts") => {
                        json!({ "preferences": { "useAliasesForRenames": false } })
                    }
                    _ => Value::Null,
                })
                .collect();
            (Value::Array(result), None)
        }
        // A command (from a code action) asks us to change files: the app applies them.
        "workspace/applyEdit" => {
            let Some(edit) = params.get("edit") else {
                return (json!({ "applied": false }), None);
            };
            let label = params
                .get("label")
                .and_then(Value::as_str)
                .map(str::to_owned);
            (
                json!({ "applied": true }),
                Some(Internal::ApplyEdit {
                    label,
                    edits: workspace_edit_files(edit),
                }),
            )
        }
        // window/workDoneProgress/create, client/(un)registerCapability, window/showMessageRequest…
        _ => (Value::Null, None),
    }
}

fn response(conn: &Conn, p: Pending, result: Result<Value, String>) -> Option<Internal> {
    let (handle, path) = (p.handle, p.path);
    let value = match (&p.kind, result) {
        (ReqKind::Initialize, Ok(v)) => {
            conn.mark_ready();
            let caps = v.get("capabilities").cloned().unwrap_or_else(|| json!({}));
            return Some(Internal::Ready {
                client: conn.id,
                caps,
            });
        }
        (ReqKind::Initialize, Err(e)) => {
            return Some(Internal::InitFailed {
                client: conn.id,
                message: e,
            });
        }
        (ReqKind::Shutdown, _) => return None,
        (ReqKind::PullDiagnostics { seq }, r) => {
            let diagnostics = r
                .ok()
                .filter(|v| v.get("kind").and_then(Value::as_str) == Some("full"))
                .map(|v| parse_diagnostics(v.get("items").unwrap_or(&Value::Null)));
            return Some(Internal::Pulled {
                client: conn.id,
                path,
                seq: *seq,
                diagnostics,
            });
        }
        // A failed resolve leaves the action as it was (copane).
        (ReqKind::ResolveCodeAction(orig), r) => {
            let resolved = r
                .ok()
                .as_ref()
                .and_then(parse_code_action)
                .unwrap_or_else(|| (**orig).clone());
            return Some(Internal::Response {
                handle,
                path,
                result: Ok(LspResponse::ResolvedCodeAction(resolved)),
            });
        }
        (ReqKind::Rename, Err(e)) => {
            return Some(Internal::Response {
                handle,
                path,
                result: Ok(LspResponse::Rename(Err(e))),
            });
        }
        (_, Err(e)) => {
            return Some(Internal::Response {
                handle,
                path,
                result: Err(e),
            });
        }
        (_, Ok(v)) => v,
    };
    let r = match p.kind {
        ReqKind::Completion => LspResponse::Completion(parse_completion(&value)),
        ReqKind::Hover => LspResponse::Hover(value.get("contents").and_then(hover_markdown)),
        ReqKind::SignatureHelp => LspResponse::SignatureHelp(parse_signature_help(&value)),
        ReqKind::Definition => LspResponse::Definition(parse_definition(&value)),
        ReqKind::References => LspResponse::References(parse_locations(&value)),
        ReqKind::Rename => LspResponse::Rename(if value.is_null() {
            Err("Nothing to rename here".to_owned())
        } else {
            Ok(workspace_edit_files(&value))
        }),
        ReqKind::CodeActions => LspResponse::CodeActions(parse_code_actions(&value)),
        ReqKind::ExecuteCommand => LspResponse::ExecuteCommand,
        ReqKind::Formatting => LspResponse::Formatting(parse_text_edits(&value)),
        ReqKind::DocumentSymbols => {
            LspResponse::DocumentSymbols(parse_document_symbols(&value, &path))
        }
        ReqKind::WorkspaceSymbols => LspResponse::WorkspaceSymbols(
            value
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|s| parse_symbol_information(s, None))
                        .take(300)
                        .collect()
                })
                .unwrap_or_default(),
        ),
        ReqKind::Initialize
        | ReqKind::Shutdown
        | ReqKind::PullDiagnostics { .. }
        | ReqKind::ResolveCodeAction(_) => {
            return None;
        }
    };
    Some(Internal::Response {
        handle,
        path,
        result: Ok(r),
    })
}

/// Stop servers politely: `shutdown`, then `exit`, then kill whatever still runs. Waits at most
/// about `wait` twice (for the shutdown answers, then for the processes to end).
pub(crate) fn stop_all(mut procs: Vec<Process>, wait: Duration) {
    let shutdowns: Vec<Option<i64>> = procs
        .iter()
        .map(|p| {
            p.conn.is_ready().then(|| {
                p.conn.request(
                    "shutdown",
                    Value::Null,
                    ReqKind::Shutdown,
                    RequestId(0),
                    Path::new(""),
                    wait,
                )
            })
        })
        .collect();
    let until = Instant::now() + wait;
    while Instant::now() < until
        && procs
            .iter()
            .zip(&shutdowns)
            .any(|(p, id)| id.is_some_and(|id| p.conn.is_pending(id)))
    {
        thread::sleep(Duration::from_millis(5));
    }
    for p in &procs {
        if p.conn.is_ready() {
            p.conn.notify("exit", Value::Null);
        }
        p.conn.close_stdin();
    }
    let until = Instant::now() + wait;
    loop {
        let running = procs
            .iter_mut()
            .any(|p| matches!(p.child.try_wait(), Ok(None)));
        if !running || Instant::now() >= until {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    // A server that ignores `exit` (busy, hung) would run on with no one to talk to.
    for p in &mut procs {
        if matches!(p.child.try_wait(), Ok(None)) {
            let _ = p.child.kill();
        }
        let _ = p.child.wait();
    }
}

/// [`stop_all`] for one server, off the UI thread.
pub(crate) fn stop_in_background(p: Process) {
    let _ = thread::Builder::new()
        .name("lsp-stop".into())
        .spawn(move || stop_all(vec![p], Duration::from_secs(1)));
}

/// Kill a server at once (it crashed or failed to start), reaping it off the UI thread.
pub(crate) fn kill(mut p: Process) {
    p.conn.close_stdin();
    let _ = p.child.kill();
    let _ = thread::Builder::new()
        .name("lsp-reap".into())
        .spawn(move || {
            let _ = p.child.wait();
        });
}
