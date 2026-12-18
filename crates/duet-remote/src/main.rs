//! `duet-remote`: Duet's helper on a server. Duet copies it to `~/.duet/bin` and runs it over
//! ssh with `--stdio`; it answers requests for the project's files on stdin and stdout (see
//! `duet_core::remote::proto`). It holds no state and exits when Duet disconnects.

use std::io::{BufReader, Write};

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() {
    let arg = std::env::args().nth(1);
    match arg.as_deref() {
        Some("--stdio") => {
            let stdin = BufReader::new(std::io::stdin());
            duet_core::remote::server::serve_with(stdin, std::io::stdout(), VERSION, Some(duet_lsp::remote::helper_ext()));
        }
        Some("--version") | Some("-V") => println!("duet-remote {VERSION} (protocol {})", duet_core::remote::proto::PROTOCOL),
        _ => {
            let _ = writeln!(
                std::io::stderr(),
                "duet-remote {VERSION}: Duet's helper on a server. Duet starts it over ssh; it isn't meant to be run by hand.\n\nUsage: duet-remote --stdio | --version"
            );
            std::process::exit(2);
        }
    }
}
