//! The manager against a tiny fake language server (Python 3): initialize → didOpen →
//! publishDiagnostics → hover, server requests, applyEdit, a crash and restart, shutdown.

use duet_core::config::LspEntry;
use duet_lsp::*;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const SERVER: &str = r#"
import sys, json, os
inp, out = sys.stdin.buffer, sys.stdout.buffer
def send(msg):
    body = json.dumps(msg).encode()
    out.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
    out.flush()
def read():
    headers = {}
    while True:
        line = inp.readline()
        if not line:
            return None
        line = line.strip()
        if not line:
            break
        k, _, v = line.decode().partition(":")
        headers[k.strip().lower()] = v.strip()
    return json.loads(inp.read(int(headers.get("content-length", 0))))
def rng(a, b, c, d):
    return {"start": {"line": a, "character": b}, "end": {"line": c, "character": d}}
def publish(uri, version, message):
    send({"jsonrpc": "2.0", "method": "textDocument/publishDiagnostics", "params": {"uri": uri, "version": version,
          "diagnostics": [{"range": rng(0, 0, 0, 3), "severity": 1, "message": message, "source": "fake", "code": 42},
                          {"range": rng(0, 0, 0, 1), "severity": 4, "message": "a hint"}]}})
state = {"initialized": False}
while True:
    msg = read()
    if msg is None:
        break
    m = msg.get("method")
    if m == "initialize":
        assert msg["params"]["rootUri"].startswith("file:///")
        send({"jsonrpc": "2.0", "id": msg["id"], "result": {"capabilities": {"hoverProvider": True, "textDocumentSync": 1}}})
    elif m == "initialized":
        state["initialized"] = True
    elif m == "textDocument/didOpen":
        assert state["initialized"], "didOpen before initialized"
        state["uri"] = msg["params"]["textDocument"]["uri"]
        state["text"] = msg["params"]["textDocument"]["text"]
        # A server-to-client request: diagnostics follow its answer.
        send({"jsonrpc": "2.0", "id": "p1", "method": "window/workDoneProgress/create", "params": {"token": "t"}})
    elif m is None and msg.get("id") == "p1":
        assert msg["result"] is None
        send({"jsonrpc": "2.0", "id": "c1", "method": "workspace/configuration", "params": {"items": [{"section": "typescript"}, {"section": "x"}]}})
    elif m is None and msg.get("id") == "c1":
        assert msg["result"][0]["preferences"]["useAliasesForRenames"] is False and msg["result"][1] is None
        publish(state["uri"], 1, "bad: " + state["text"].split("\n")[0])
    elif m == "textDocument/didChange":
        p = msg["params"]
        publish(p["textDocument"]["uri"], p["textDocument"]["version"], "changed: " + p["contentChanges"][0]["text"])
    elif m == "textDocument/hover":
        p = msg["params"]["position"]
        send({"jsonrpc": "2.0", "id": msg["id"], "result": {"contents": {"kind": "markdown", "value": "hover at %d:%d" % (p["line"], p["character"])}}})
    elif m == "workspace/executeCommand":
        cmd = msg["params"]["command"]
        if cmd == "crash":
            os._exit(3)
        if cmd == "fail":
            send({"jsonrpc": "2.0", "id": msg["id"], "error": {"code": -32603, "message": "no can do"}})
            continue
        send({"jsonrpc": "2.0", "id": "e1", "method": "workspace/applyEdit", "params": {"label": "fake edit",
              "edit": {"changes": {state["uri"]: [{"range": rng(0, 0, 0, 3), "newText": "good"}]}}}})
        send({"jsonrpc": "2.0", "id": msg["id"], "result": None})
    elif m == "textDocument/definition":
        pass  # never answered: times out
    elif m == "shutdown":
        send({"jsonrpc": "2.0", "id": msg["id"], "result": None})
    elif m == "exit":
        sys.exit(0)
    elif "id" in msg and m is not None:
        send({"jsonrpc": "2.0", "id": msg["id"], "result": None})
"#;

struct TempDir(PathBuf);
impl TempDir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("duet-lsp-it-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(std::fs::canonicalize(&p).unwrap())
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn python() -> Option<&'static str> {
    std::process::Command::new("python3")
        .arg("-c")
        .arg("pass")
        .status()
        .ok()?
        .success()
        .then_some("python3")
}

/// Poll until `pick` finds what it wants among the events (keeping the others for later).
fn wait_for<T>(
    lsp: &mut LspManager,
    seen: &mut Vec<LspEvent>,
    mut pick: impl FnMut(&LspEvent) -> Option<T>,
) -> T {
    let until = Instant::now() + Duration::from_secs(15);
    loop {
        seen.extend(lsp.poll());
        if let Some(i) = seen.iter().position(|e| pick(e).is_some()) {
            let e = seen.remove(i);
            return pick(&e).unwrap();
        }
        assert!(
            Instant::now() < until,
            "timed out; events so far: {seen:#?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn response(
    lsp: &mut LspManager,
    seen: &mut Vec<LspEvent>,
    want: RequestId,
) -> Result<LspResponse, String> {
    wait_for(lsp, seen, |e| match e {
        LspEvent::Response { id, result, .. } if *id == want => Some(result.clone()),
        _ => None,
    })
}

#[test]
fn round_trip_through_a_fake_server() {
    let Some(py) = python() else {
        eprintln!("python3 not found: skipped");
        return;
    };
    let t = TempDir::new("roundtrip");
    let script = t.0.join("fake_server.py");
    std::fs::write(&script, SERVER).unwrap();
    let mut overrides = BTreeMap::new();
    overrides.insert(
        "python".to_string(),
        LspEntry::Server {
            command: vec![
                py.into(),
                "-I".into(),
                script.to_string_lossy().into_owned(),
            ],
        },
    );
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = wakes.clone();
    let mut lsp = LspManager::new(&t.0, overrides, move || {
        w.fetch_add(1, Ordering::Relaxed);
    });
    lsp.change_delay = Duration::from_millis(10);
    let mut seen = Vec::new();

    // A path with a space and a non-ASCII char goes through file:// URIs and back.
    let file = t.0.join("my dir/é.py");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    lsp.open(&file, None, "abc = 1\n");
    assert!(lsp.has_server(&file));
    // A request before the server is ready waits for it.
    let hover = lsp.hover(&file, Position::new(0, 2)).unwrap();

    wait_for(&mut lsp, &mut seen, |e| {
        matches!(e, LspEvent::ServerReady { server } if server == "custom:python").then_some(())
    });
    assert_eq!(lsp.status(), "custom:python");
    assert_eq!(
        response(&mut lsp, &mut seen, hover),
        Ok(LspResponse::Hover(Some("hover at 0:2".into())))
    );

    // initialize → didOpen → (server requests answered) → publishDiagnostics; the hint is dropped.
    let diags = wait_for(&mut lsp, &mut seen, |e| match e {
        LspEvent::Diagnostics { path, diagnostics } if *path == file => Some(diagnostics.clone()),
        _ => None,
    });
    assert_eq!(diags.len(), 1);
    assert_eq!(diags[0].describe(), "error: bad: abc = 1 (fake 42)");
    assert_eq!(lsp.diagnostics(&file), diags.as_slice());
    assert_eq!(lsp.counts(), (1, 0));

    // A change is sent after the delay, as full text with the next version.
    lsp.change(&file, "xyz = 2\n");
    let diags = wait_for(&mut lsp, &mut seen, |e| match e {
        LspEvent::Diagnostics { diagnostics, .. } => Some(diagnostics.clone()),
        _ => None,
    });
    assert_eq!(diags[0].message, "changed: xyz = 2\n");

    // A command whose edits come back through workspace/applyEdit.
    let cmd = LspCommand {
        title: "Edit".into(),
        command: "edit".into(),
        arguments: None,
    };
    let run = lsp.execute_command(&file, &cmd).unwrap();
    let (label, edits) = wait_for(&mut lsp, &mut seen, |e| match e {
        LspEvent::ApplyEdit { label, edits } => Some((label.clone(), edits.clone())),
        _ => None,
    });
    assert_eq!(label.as_deref(), Some("fake edit"));
    assert_eq!(apply_text_edits("xyz = 2\n", &edits[&file]), "good = 2\n");
    assert_eq!(
        response(&mut lsp, &mut seen, run),
        Ok(LspResponse::ExecuteCommand)
    );

    // Server errors come back as Err.
    let fail = LspCommand {
        title: String::new(),
        command: "fail".into(),
        arguments: None,
    };
    let run = lsp.execute_command(&file, &fail).unwrap();
    assert_eq!(response(&mut lsp, &mut seen, run), Err("no can do".into()));

    // Unknown answers parse to empty results.
    let refs = lsp.references(&file, Position::new(0, 0)).unwrap();
    assert_eq!(
        response(&mut lsp, &mut seen, refs),
        Ok(LspResponse::References(Vec::new()))
    );
    let ren = lsp.rename(&file, Position::new(0, 0), "q").unwrap();
    assert_eq!(
        response(&mut lsp, &mut seen, ren),
        Ok(LspResponse::Rename(Err("Nothing to rename here".into())))
    );
    // No codeActionProvider: answered at once.
    let acts = lsp.code_actions(&file, Range::default(), None).unwrap();
    assert_eq!(
        response(&mut lsp, &mut seen, acts),
        Ok(LspResponse::CodeActions(Vec::new()))
    );

    // A crash: diagnostics cleared, the server restarted, the file opened again.
    let crash = LspCommand {
        title: String::new(),
        command: "crash".into(),
        arguments: None,
    };
    lsp.execute_command(&file, &crash).unwrap();
    let restarting = wait_for(&mut lsp, &mut seen, |e| match e {
        LspEvent::ServerExited { restarting, .. } => Some(*restarting),
        _ => None,
    });
    assert!(restarting);
    assert!(!lsp.has_server(&file));
    wait_for(&mut lsp, &mut seen, |e| {
        matches!(e, LspEvent::ServerReady { .. }).then_some(())
    });
    let diags = wait_for(&mut lsp, &mut seen, |e| match e {
        LspEvent::Diagnostics { diagnostics, .. } if !diagnostics.is_empty() => {
            Some(diagnostics.clone())
        }
        _ => None,
    });
    assert_eq!(
        diags[0].message, "bad: xyz = 2",
        "reopened with the latest text"
    );
    assert!(lsp.has_server(&file));

    // Closing clears the file's diagnostics.
    lsp.close(&file);
    let cleared = wait_for(&mut lsp, &mut seen, |e| match e {
        LspEvent::Diagnostics { diagnostics, .. } => Some(diagnostics.is_empty()),
        _ => None,
    });
    assert!(cleared);
    assert!(!lsp.has_server(&file));
    assert!(lsp.hover(&file, Position::default()).is_none());

    assert!(wakes.load(Ordering::Relaxed) > 0, "on_event was called");
    let start = Instant::now();
    lsp.shutdown();
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "the server exits when asked"
    );
    assert_eq!(lsp.status(), "");
}

#[test]
fn requests_time_out() {
    let Some(py) = python() else { return };
    let t = TempDir::new("timeout");
    let script = t.0.join("fake_server.py");
    std::fs::write(&script, SERVER).unwrap();
    let mut overrides = BTreeMap::new();
    overrides.insert(
        "python".to_string(),
        LspEntry::Server {
            command: vec![
                py.into(),
                "-I".into(),
                script.to_string_lossy().into_owned(),
            ],
        },
    );
    let mut lsp = LspManager::new(&t.0, overrides, || {});
    let file = t.0.join("a.py");
    lsp.open(&file, Some("python"), "x\n");
    let mut seen = Vec::new();
    wait_for(&mut lsp, &mut seen, |e| {
        matches!(e, LspEvent::ServerReady { .. }).then_some(())
    });
    // The fake server never answers definition requests; the manager gives up after 10 s.
    let id = lsp.definition(&file, Position::default()).unwrap();
    let start = Instant::now();
    let r = response(&mut lsp, &mut seen, id);
    assert_eq!(r, Err("textDocument/definition timed out".into()));
    assert!(start.elapsed() >= Duration::from_secs(9));
}

#[test]
fn missing_binary_is_reported() {
    let t = TempDir::new("missing");
    let mut overrides = BTreeMap::new();
    overrides.insert(
        "go".to_string(),
        LspEntry::Server {
            command: vec!["duet-no-such-server-xyz".into()],
        },
    );
    overrides.insert("rust".to_string(), LspEntry::Off(false));
    let mut lsp = LspManager::new(&t.0, overrides, || {});
    let go = t.0.join("main.go");
    lsp.open(&go, None, "package main\n");
    let events = lsp.poll();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, LspEvent::ServerFailed { server, message }
            if server == "custom:go" && message.contains("`duet-no-such-server-xyz` not found"))),
        "{events:?}"
    );
    assert!(!lsp.has_server(&go));
    assert_eq!(lsp.status(), "custom:go ✗");
    assert!(lsp.hover(&go, Position::default()).is_none());

    // Turned off in the config: nothing, not even an install hint.
    lsp.open(Path::new(&t.0.join("lib.rs")), None, "");
    assert!(lsp.poll().is_empty());
    // A language without a server at all: nothing either.
    lsp.open(&t.0.join("README.md"), None, "");
    assert!(lsp.poll().is_empty());
}
