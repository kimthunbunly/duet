//! Against a real sshd, with the real `ssh` (opt-in: needs a server). Set
//!   DUET_E2E_HOST       the host to connect to (an alias in the config below)
//!   DUET_SSH_CONFIG     an ssh config with that host: a passphrase-protected key, its own
//!                       known_hosts (so the host key question comes up the first time)
//!   DUET_E2E_PASSPHRASE the key's passphrase
//!   DUET_E2E_ASKPASS    the askpass program: a built `duet` (target/debug/duet)
//!   DUET_REMOTE_HELPER  a Linux build of duet-remote
//!   DUET_E2E_LSP        set when the server has `pylsp` and `python3`: checks a language server
//!                       and a forwarded dev server too
//! then `cargo test -p duet-remote --test real_ssh -- --ignored --nocapture`.
//!
//! A server in Docker (the image needs `git`, and `py3-lsp-server` for DUET_E2E_LSP):
//!
//! ```text
//! ssh-keygen -t ed25519 -N 'test pass' -f key
//! # Dockerfile
//! FROM alpine:3.20
//! RUN apk add --no-cache openssh git py3-lsp-server && ssh-keygen -A \
//!  && sed -i 's/^AllowTcpForwarding no/AllowTcpForwarding yes/' /etc/ssh/sshd_config \
//!  && adduser -D -s /bin/sh dev && passwd -u dev && mkdir -p /home/dev/.ssh /home/dev/project/src \
//!  && echo 'fn main() {}' > /home/dev/project/src/main.rs
//! COPY key.pub /home/dev/.ssh/authorized_keys
//! RUN chown -R dev:dev /home/dev && chmod 700 /home/dev/.ssh && chmod 600 /home/dev/.ssh/authorized_keys
//! CMD ["/usr/sbin/sshd", "-D", "-e"]
//!
//! docker build --platform linux/amd64 -t duet-e2e-sshd . \
//!  && docker run -d --rm --platform linux/amd64 --name duet-e2e -p 127.0.0.1:22022:22 duet-e2e-sshd
//! # config (DUET_SSH_CONFIG), with DUET_E2E_HOST=duet-test:
//! Host duet-test
//!   HostName 127.0.0.1
//!   Port 22022
//!   User dev
//!   IdentityFile /abs/path/key
//!   IdentitiesOnly yes
//!   UserKnownHostsFile /abs/path/known_hosts
//!   StrictHostKeyChecking ask
//! ```
//!
//! Run it without an ssh agent (`env -u SSH_AUTH_SOCK`) so the passphrase is asked.

use duet_core::pfs::ProjectFs;
use duet_core::remote::{Prompter, Step, connect};
use std::sync::Mutex;

#[test]
#[ignore]
fn passphrase_and_host_key_through_askpass() {
    let host = std::env::var("DUET_E2E_HOST").expect("DUET_E2E_HOST");
    let pass = std::env::var("DUET_E2E_PASSPHRASE").expect("DUET_E2E_PASSPHRASE");
    let exe = std::env::var("DUET_E2E_ASKPASS").expect("DUET_E2E_ASKPASS").into();
    let asked = Mutex::new(vec![]);
    let ask = |q: duet_core::remote::askpass::Question| {
        asked.lock().unwrap().push((q.text.clone(), q.secret));
        Some(if q.secret { pass.clone() } else { "yes".into() })
    };
    let prompter = Prompter { exe, ask: &ask };
    let steps = Mutex::new(vec![]);
    let t = std::time::Instant::now();
    let fs = connect(&host, &|s| steps.lock().unwrap().push(s), Some(&prompter)).unwrap_or_else(|e| panic!("{e}"));
    println!("connected in {:?}; steps {:?}", t.elapsed(), steps.lock().unwrap());
    for (q, secret) in asked.lock().unwrap().iter() {
        println!("asked ({}): {q}", if *secret { "secret" } else { "shown" });
    }
    assert!(asked.lock().unwrap().iter().any(|(q, s)| *s && q.contains("passphrase")), "the passphrase was asked");
    let home = fs.home_dir().unwrap();
    let main = home.join("project/src/main.rs");
    assert_eq!(fs.read_to_string(&main).unwrap(), "fn main() {}\n");
    assert!(steps.lock().unwrap().contains(&Step::Starting));
    drop(fs);

    // The shared connection stays: connecting again asks nothing.
    asked.lock().unwrap().clear();
    let t = std::time::Instant::now();
    let fs: duet_core::pfs::Fs = std::sync::Arc::new(connect(&host, &|_| {}, Some(&prompter)).unwrap());
    println!("reconnected in {:?}", t.elapsed());
    assert!(asked.lock().unwrap().is_empty(), "nothing asked the second time: {:?}", asked.lock().unwrap());
    assert!(fs.is_dir(&home.join("project")));

    // Watching on the server (inotify): a file written there shows up here.
    let w = fs.watch(&home.join("project"), std::sync::Arc::new(|| {})).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(300));
    fs.write(&home.join("project/src/new.rs"), b"// new\n").unwrap();
    let mut seen = vec![];
    for _ in 0..30 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        seen.extend(w.drain());
        if seen.contains(&home.join("project/src/new.rs")) {
            break;
        }
    }
    println!("watch saw {seen:?}");
    assert!(seen.contains(&home.join("project/src/new.rs")));

    // Git, search and tools run on the server.
    {
        use duet_core::git::{GitRepo, run_git_on};
        let fs: duet_core::pfs::Fs = fs.clone();
        let project = home.join("project");
        for args in [&["init", "-q", "-b", "main"][..], &["config", "user.name", "dev"], &["config", "user.email", "dev@example.com"], &["add", "-A"], &["commit", "-qm", "first"]] {
            let r = run_git_on(fs.as_ref(), &project, args, None);
            assert!(r.ok, "git {args:?}: {}", r.err);
        }
        fs.write(&project.join("src/main.rs"), b"fn main() { println!(\"hi\"); }\n").unwrap();
        let repo = GitRepo::discover(&fs, &project.join("src")).expect("the server's repository");
        assert_eq!(repo.top, project);
        let (branch, entries) = repo.status().unwrap();
        println!("git on the server: {:?}, {entries:?}", branch.map(|b| b.name));
        assert!(entries.iter().any(|e| e.rel == "src/main.rs"));
        assert!(repo.diff(&project.join("src/main.rs"), false, false).contains("+fn main() { println!"));
        let never = std::sync::atomic::AtomicBool::new(false);
        let found = fs.search(&project, &duet_core::project_search::SearchOptions { query: "println".into(), ..Default::default() }, &never).unwrap();
        assert_eq!(found.total_matches, 1);
        let mut spec = duet_core::pfs::RunSpec::new("sh", &["-c", "echo $PATH"], &project);
        spec.login_path = true;
        let out = fs.run(&spec).unwrap();
        println!("login PATH on the server: {}", out.stdout.trim());
        assert!(out.ok() && !out.stdout.trim().is_empty());
    }

    // A language server on the server (when the image has pylsp: DUET_E2E_LSP=1).
    if std::env::var_os("DUET_E2E_LSP").is_some() {
        use duet_lsp::{LspEvent, LspManager, LspResponse};
        let py = home.join("project/app.py");
        let text = "def greet(name):\n    return name\n\nclass Box:\n    pass\n";
        fs.write(&py, text.as_bytes()).unwrap();
        let mut mgr = LspManager::new_remote(fs.clone(), home.join("project"), Default::default(), || {});
        mgr.open(&py, None, text);
        let t = std::time::Instant::now();
        let mut asked = None;
        let mut names = vec![];
        while t.elapsed() < std::time::Duration::from_secs(40) && names.is_empty() {
            std::thread::sleep(std::time::Duration::from_millis(100));
            for ev in mgr.poll() {
                match ev {
                    LspEvent::ServerReady { server } => {
                        println!("{server} ready on the server in {:?}", t.elapsed());
                        asked = mgr.document_symbols(&py);
                    }
                    LspEvent::ServerFailed { server, message } => panic!("{server}: {message}"),
                    LspEvent::Response { id, result: Ok(LspResponse::DocumentSymbols(syms)), .. } if Some(id) == asked => {
                        names = syms.iter().map(|s| s.name.clone()).collect();
                    }
                    _ => {}
                }
            }
        }
        println!("symbols from the server's pylsp: {names:?}");
        assert!(names.contains(&"greet".to_string()) && names.contains(&"Box".to_string()), "{names:?}");
        mgr.shutdown();

        // A dev server on the server's localhost, opened here through a forwarded port.
        let mut serve = duet_core::pfs::RunSpec::new("sh", &["-c", "nohup python3 -m http.server 8765 --bind 127.0.0.1 >/dev/null 2>&1 & sleep 1"], &home.join("project"));
        serve.timeout_ms = Some(5000);
        fs.run(&serve).unwrap();
        let forwards = duet_core::remote::ports::Forwards::new(&host);
        let here = forwards.open_here("http://127.0.0.1:8765/src/").unwrap_or_else(|e| panic!("forward: {e}"));
        println!("server's http://127.0.0.1:8765/src/ opens here as {here}");
        let port: u16 = here.trim_start_matches("http://localhost:").split('/').next().unwrap().parse().unwrap();
        use std::io::{Read, Write};
        let mut tcp = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        tcp.write_all(b"GET /src/ HTTP/1.0\r\nHost: localhost\r\n\r\n").unwrap();
        let mut page = String::new();
        tcp.read_to_string(&mut page).unwrap();
        assert!(page.starts_with("HTTP/1.0 200") && page.contains("main.rs"), "{page}");
        drop(forwards);
        assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_err(), "the forward is undone");
    }

    // Terminals on the server, as the AI pane opens them (ssh -tt on the shared connection).
    use duet_core::remote::pty::{RemoteRun, ssh_command};
    let project = home.join("project");
    let run_it = |run: &RemoteRun, input: &str| {
        use std::io::Write;
        let (prog, args) = ssh_command(&host, &project, run);
        let mut child = std::process::Command::new(prog)
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        let out = child.wait_with_output().unwrap();
        (out.status.code(), String::from_utf8_lossy(&out.stdout).replace('\r', ""))
    };
    let (code, out) = run_it(&RemoteRun::Exec { command: "sh".into(), args: vec!["-c".into(), "pwd; echo \"term=$TERM color=$COLORTERM\"; tty".into()] }, "");
    println!("exec: {out}");
    assert_eq!(code, Some(0), "{out}");
    assert!(out.contains("/home/dev/project") && out.contains("color=truecolor") && out.contains("/dev/pts/"), "{out}");
    let (code, out) = run_it(&RemoteRun::Exec { command: "claude".into(), args: vec![] }, "");
    println!("missing: {out}");
    assert_eq!(code, Some(127));
    assert!(out.contains("claude is not installed on this server"), "{out}");
    let (_, out) = run_it(&RemoteRun::Shell, "echo here=$(pwd)\nexit\n");
    println!("shell: {out}");
    assert!(out.contains("here=/home/dev/project"), "{out}");

    // The helper dies on the server: Duet notices, and reconnects without asking anything
    // (ssh's shared connection is still up), as the app does in the background.
    let remote = std::sync::Arc::new(connect(&host, &|_| {}, None).unwrap());
    let project_fs: duet_core::pfs::Fs = remote.clone();
    let _ = project_fs.run(&duet_core::pfs::RunSpec::new("sh", &["-c", "kill -9 $PPID"], &home));
    let t = std::time::Instant::now();
    while project_fs.connected() && t.elapsed() < std::time::Duration::from_secs(5) {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(!project_fs.connected(), "the lost helper is noticed");
    assert!(project_fs.read(&home.join("project/src/main.rs")).is_err());
    let t = std::time::Instant::now();
    let fresh = connect(&host, &|_| {}, None).unwrap_or_else(|e| panic!("reconnect: {e}"));
    remote.adopt(&fresh);
    println!("reconnected after the helper died in {:?}", t.elapsed());
    assert!(project_fs.connected());
    assert!(project_fs.read(&home.join("project/src/main.rs")).is_ok());
}
