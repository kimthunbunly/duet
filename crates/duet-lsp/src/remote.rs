//! Language servers for a project on a server. The server's helper (`duet-remote`) finds them
//! there, with the same rules as here ([`ServerResolver`]) but the server's files and the login
//! shell's PATH; Duet runs each over ssh on plain pipes. Paths are the server's on both ends,
//! so file URIs need no translation.

use crate::servers::{Launch, ServerResolver, ServerSpec, which_in};
use duet_core::config::LspEntry;
use duet_core::remote::pty::{RemoteRun, ssh_run};
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// The helper's request: `{root, overrides, filetype, file}` answers `Option<ServerSpec>`.
pub const RESOLVE: &str = "lsp.resolve";

#[derive(Deserialize)]
struct Resolve {
    root: PathBuf,
    #[serde(default)]
    overrides: BTreeMap<String, LspEntry>,
    filetype: String,
    file: Option<PathBuf>,
}

/// How Duet starts `spec`'s server on `host`: over ssh, in its folder there.
pub fn launch(host: &str, spec: &ServerSpec) -> Launch {
    let (program, args) = spec.command.split_first().map(|(p, a)| (p.clone(), a.to_vec())).unwrap_or_default();
    let (program, args) = ssh_run(host, &spec.root, &RemoteRun::Exec { command: program, args }, false);
    // ssh itself runs here, in a folder of this machine.
    Launch { program, args, cwd: dirs_home().unwrap_or_else(|| PathBuf::from("/")) }
}

fn dirs_home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// The helper's answer to [`RESOLVE`]: one resolver per (project, overrides), kept for the
/// connection, with PATH as the login shell sets it.
pub fn helper_ext() -> duet_core::remote::server::Ext {
    type Key = (PathBuf, String);
    let resolvers: Mutex<HashMap<Key, ServerResolver>> = Mutex::default();
    Arc::new(move |name: &str, args: Value| {
        if name != RESOLVE {
            return None;
        }
        Some((|| {
            let req: Resolve = serde_json::from_value(args).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
            let key = (req.root.clone(), serde_json::to_string(&req.overrides).unwrap_or_default());
            let mut all = resolvers.lock().unwrap();
            let r = all.entry(key).or_insert_with(|| {
                let path = duet_core::remote::server::login_path().cloned().or_else(|| std::env::var("PATH").ok()).unwrap_or_default();
                ServerResolver::with_which(req.root.clone(), req.overrides.clone(), move |cmd| which_in(path.as_ref(), cmd))
            });
            let spec = r.server_for(&req.filetype, req.file.as_deref());
            serde_json::to_value(spec).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
        })())
    })
}
