//! The whole connect flow (probe, copy the helper, start it, greet it) against a stand-in `ssh`
//! that runs the remote command on this machine with a temp folder as the server's home and a
//! `uname` that answers "Linux x86_64". Real ssh isn't involved: what's tested is Duet's side.

#![cfg(unix)]

use duet_core::pfs::ProjectFs;
use duet_core::remote::{ConnectError, Step, connect};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Mutex;

fn script(path: &Path, body: &str) {
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn connect_copies_the_helper_once_and_serves_files() {
    let tmp = tempfile::tempdir().unwrap();
    let bin = tmp.path().join("bin");
    let home = tmp.path().join("server-home");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(home.join("project/src")).unwrap();
    std::fs::write(home.join("project/src/main.rs"), "fn main() {}\n").unwrap();
    // ssh: every argument but the last is options and the host; the last is the command.
    script(
        &bin.join("ssh"),
        &format!("#!/bin/sh\nfor a; do last=\"$a\"; done\necho \"$last\" >> \"{log}\"\nHOME=\"{home}\" exec sh -c \"$last\"\n", log = tmp.path().join("ssh.log").display(), home = home.display()),
    );
    script(&bin.join("uname"), "#!/bin/sh\necho Linux x86_64\n");
    // SAFETY: this test binary has a single test, so nothing else reads the environment.
    unsafe {
        std::env::set_var("PATH", format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()));
        std::env::set_var("DUET_REMOTE_HELPER", env!("CARGO_BIN_EXE_duet-remote"));
        std::env::set_var("XDG_STATE_HOME", tmp.path().join("state"));
    }

    let steps = Mutex::new(vec![]);
    let fs = connect("box", &|s| steps.lock().unwrap().push(s), None).unwrap();
    assert_eq!(*steps.lock().unwrap(), vec![Step::Connecting, Step::Uploading, Step::Starting]);
    assert_eq!(fs.host(), Some("box"));
    assert_eq!(fs.home_dir().as_deref(), Some(home.as_path()));
    let copied: Vec<_> = std::fs::read_dir(home.join(".duet/bin")).unwrap().filter_map(Result::ok).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(copied.len(), 1, "one helper, no .part left: {copied:?}");
    assert!(copied[0].starts_with("duet-remote-"));

    // Files through the connection.
    let main = home.join("project/src/main.rs");
    assert_eq!(fs.read_to_string(&main).unwrap(), "fn main() {}\n");
    fs.write(&main, b"fn main() { println!(\"hi\"); }\n").unwrap();
    assert_eq!(std::fs::read_to_string(&main).unwrap(), "fn main() { println!(\"hi\"); }\n");
    assert_eq!(fs.walk_files(&home.join("project"), 10).files, vec!["src/main.rs"]);
    drop(fs);

    // Second time: already there, not copied again.
    steps.lock().unwrap().clear();
    let _fs = connect("box", &|s| steps.lock().unwrap().push(s), None).unwrap();
    assert_eq!(*steps.lock().unwrap(), vec![Step::Connecting, Step::Starting]);

    // Another kind of server is refused before anything is copied.
    script(&bin.join("uname"), "#!/bin/sh\necho Darwin arm64\n");
    assert_eq!(connect("box", &|_| {}, None).err(), Some(ConnectError::Unsupported("Darwin arm64".into())));

    // ssh's own failure comes back as its last line.
    script(&bin.join("ssh"), "#!/bin/sh\necho 'banner' >&2\necho 'me@box: Permission denied (publickey).' >&2\nexit 255\n");
    let e = connect("box", &|_| {}, None).err().unwrap();
    assert_eq!(e, ConnectError::Ssh("me@box: Permission denied (publickey).".into()));
    assert!(e.to_string().contains("IdentityFile"));
}
