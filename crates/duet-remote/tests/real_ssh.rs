//! Against a real sshd, with the real `ssh` (opt-in: needs a server). Set
//!   DUET_E2E_HOST       the host to connect to (an alias in the config below)
//!   DUET_SSH_CONFIG     an ssh config with that host: a passphrase-protected key, its own
//!                       known_hosts (so the host key question comes up the first time)
//!   DUET_E2E_PASSPHRASE the key's passphrase
//!   DUET_E2E_ASKPASS    the askpass program: a built `duet` (target/debug/duet)
//!   DUET_REMOTE_HELPER  a Linux build of duet-remote
//! then `cargo test -p duet-remote --test real_ssh -- --ignored --nocapture`.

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
    let fs = connect(&host, &|_| {}, Some(&prompter)).unwrap();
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
}
