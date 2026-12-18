//! The helper's side: answers requests from a reader with this machine's files. `duet-remote`
//! runs [`serve`] over its stdin and stdout; tests run it over a pipe.

use super::proto::{self, Hello, Req, Request, Response, WireEntry, WireMeta, WireWalk};
use crate::pfs::{LocalFs, ProjectFs};
use serde_json::{Value, json};
use std::io::{self, BufRead, Write};
use std::sync::{Arc, Mutex};

/// Answer one request.
pub fn handle(req: Req, version: &str) -> io::Result<Value> {
    let fs = LocalFs;
    let to_json = |v: serde_json::Result<Value>| v.map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e));
    Ok(match req {
        Req::Hello => to_json(serde_json::to_value(Hello {
            protocol: proto::PROTOCOL,
            version: version.to_string(),
            os: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
            home: fs.home_dir(),
        }))?,
        Req::Read { path } => json!(proto::encode_bytes(&fs.read(&path)?)),
        Req::Write { path, data } => {
            fs.write(&path, &proto::decode_bytes(&data)?)?;
            Value::Null
        }
        Req::Stat { path } => to_json(serde_json::to_value(WireMeta::from(fs.stat(&path)?)))?,
        Req::Lstat { path } => to_json(serde_json::to_value(WireMeta::from(fs.lstat(&path)?)))?,
        Req::ReadDir { path } => {
            let entries: Vec<WireEntry> = fs
                .read_dir(&path)?
                .into_iter()
                .map(|e| WireEntry { name: e.name, is_dir: e.is_dir, is_file: e.is_file, is_symlink: e.is_symlink })
                .collect();
            to_json(serde_json::to_value(entries))?
        }
        Req::CreateDirAll { path } => {
            fs.create_dir_all(&path)?;
            Value::Null
        }
        Req::CreateNew { path } => {
            fs.create_new(&path)?;
            Value::Null
        }
        Req::Rename { from, to } => {
            fs.rename(&from, &to)?;
            Value::Null
        }
        Req::RemoveFile { path } => {
            fs.remove_file(&path)?;
            Value::Null
        }
        Req::RemoveDirAll { path } => {
            fs.remove_dir_all(&path)?;
            Value::Null
        }
        Req::Walk { root, limit } => {
            let w = fs.walk_files(&root, limit);
            to_json(serde_json::to_value(WireWalk { files: w.files, truncated: w.truncated }))?
        }
    })
}

/// Read requests until the input ends, answering each on its own thread (a walk doesn't hold up
/// a read). Returns when the input closes.
pub fn serve(input: impl BufRead, output: impl Write + Send + 'static, version: &str) {
    let out = Arc::new(Mutex::new(output));
    let version: Arc<str> = version.into();
    let mut workers = vec![];
    for line in input.lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let out = Arc::clone(&out);
        let version = Arc::clone(&version);
        workers.push(std::thread::spawn(move || {
            let resp = match serde_json::from_str::<Request>(&line) {
                Ok(r) => match handle(r.req, &version) {
                    Ok(v) => Response { id: r.id, ok: Some(v), err: None },
                    Err(e) => Response { id: r.id, ok: None, err: Some(proto::error_to_wire(&e)) },
                },
                Err(e) => {
                    // An id we can still read gets the error; otherwise the line is dropped.
                    let id = serde_json::from_str::<Value>(&line).ok().and_then(|v| v.get("id")?.as_u64()).unwrap_or(0);
                    Response { id, ok: None, err: Some(proto::WireError { kind: "invalid_input".into(), msg: format!("bad request: {e}") }) }
                }
            };
            if let Ok(text) = serde_json::to_string(&resp) {
                let mut o = out.lock().unwrap();
                let _ = writeln!(o, "{text}");
                let _ = o.flush();
            }
        }));
        workers.retain(|w| !w.is_finished());
    }
    for w in workers {
        let _ = w.join();
    }
}
