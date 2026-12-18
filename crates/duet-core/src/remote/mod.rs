//! Projects on a server over SSH. Duet's window stays here; the files live on the server and are
//! read and written by `duet-remote`, a small helper Duet copies there and talks to over ssh.

pub mod askpass;
pub mod client;
pub mod ports;
pub mod proto;
pub mod pty;
pub mod server;
pub mod ssh;
pub mod ssh_config;

pub use client::{Conn, RemoteFs};
pub use ssh::{ConnectError, Prompter, Step, connect};
pub use ssh_config::{SshHost, user_hosts};
