//! What Duet and `duet-remote` say to each other: one JSON object per line, both ways.
//!
//! Duet sends `{"id": 7, "op": "read", "path": "/srv/app/main.rs"}`; the helper answers
//! `{"id": 7, "ok": ...}` or `{"id": 7, "err": {"kind": "not_found", "msg": "..."}}`. Requests are
//! answered as they finish, not in order, so a slow walk doesn't hold up a file read. File
//! contents travel as base64.

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use serde::{Deserialize, Serialize};
use std::io;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Bumped when a request or answer changes shape; Duet refuses a helper that answers another.
pub const PROTOCOL: u32 = 5;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Req {
    Hello,
    Read { path: PathBuf },
    Write { path: PathBuf, data: String },
    Stat { path: PathBuf },
    Lstat { path: PathBuf },
    ReadDir { path: PathBuf },
    CreateDirAll { path: PathBuf },
    CreateNew { path: PathBuf },
    Rename { from: PathBuf, to: PathBuf },
    RemoveFile { path: PathBuf },
    RemoveDirAll { path: PathBuf },
    Walk { root: PathBuf, limit: usize },
    /// Start watching a folder: answers the watch's id; changes arrive as [`Event`] lines.
    Watch { root: PathBuf },
    Unwatch { watch: u64 },
    /// Run a program there and answer its output.
    Run { spec: crate::pfs::RunSpec },
    ScanRepos { root: PathBuf, depth: u8, submodules: bool },
    Search { root: PathBuf, opts: crate::project_search::SearchOptions },
    /// read + stat.
    ReadMeta { path: PathBuf },
    /// create_dir_all(parent) + write + stat.
    Save { path: PathBuf, data: String },
    /// A request a crate above duet-core answers (the language server lookup: duet-lsp).
    Ext { name: String, args: serde_json::Value },
    ChooseFormatters { path: PathBuf, root: PathBuf, setting: crate::config::Formatter, lsp: bool },
}

/// A line the helper sends on its own (no request): paths that changed under a watch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub event: String,
    pub watch: u64,
    pub paths: Vec<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    #[serde(flatten)]
    pub req: Req,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WireError {
    pub kind: String,
    pub msg: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Response {
    pub id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ok: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub err: Option<WireError>,
}

/// The helper's answer to `hello`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Hello {
    pub protocol: u32,
    pub version: String,
    pub os: String,
    pub arch: String,
    pub home: Option<PathBuf>,
}

/// `Meta` on the wire: the modified time as seconds and nanoseconds since 1970, so it compares
/// exactly with itself.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WireMeta {
    pub is_dir: bool,
    pub is_file: bool,
    pub is_symlink: bool,
    pub len: u64,
    pub mtime: Option<(u64, u32)>,
}

impl From<crate::pfs::Meta> for WireMeta {
    fn from(m: crate::pfs::Meta) -> Self {
        let mtime = m.mtime.and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| (d.as_secs(), d.subsec_nanos()));
        WireMeta { is_dir: m.is_dir, is_file: m.is_file, is_symlink: m.is_symlink, len: m.len, mtime }
    }
}

impl From<WireMeta> for crate::pfs::Meta {
    fn from(m: WireMeta) -> Self {
        let mtime = m.mtime.map(|(s, n)| SystemTime::UNIX_EPOCH + Duration::new(s, n));
        crate::pfs::Meta { is_dir: m.is_dir, is_file: m.is_file, is_symlink: m.is_symlink, len: m.len, mtime }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WireEntry {
    pub name: String,
    pub is_dir: bool,
    pub is_file: bool,
    pub is_symlink: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WireWalk {
    pub files: Vec<String>,
    pub truncated: bool,
}

pub fn encode_bytes(data: &[u8]) -> String {
    B64.encode(data)
}

pub fn decode_bytes(data: &str) -> io::Result<Vec<u8>> {
    B64.decode(data).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// An I/O error as the other side should see it: the kinds Duet acts on keep their meaning.
pub fn error_to_wire(e: &io::Error) -> WireError {
    let kind = match e.kind() {
        io::ErrorKind::NotFound => "not_found",
        io::ErrorKind::AlreadyExists => "already_exists",
        io::ErrorKind::PermissionDenied => "permission_denied",
        io::ErrorKind::InvalidData => "invalid_data",
        io::ErrorKind::InvalidInput => "invalid_input",
        io::ErrorKind::DirectoryNotEmpty => "directory_not_empty",
        io::ErrorKind::IsADirectory => "is_a_directory",
        io::ErrorKind::NotADirectory => "not_a_directory",
        io::ErrorKind::Unsupported => "unsupported",
        io::ErrorKind::TimedOut => "timed_out",
        _ => "other",
    };
    WireError { kind: kind.into(), msg: e.to_string() }
}

pub fn error_from_wire(e: WireError) -> io::Error {
    let kind = match e.kind.as_str() {
        "not_found" => io::ErrorKind::NotFound,
        "already_exists" => io::ErrorKind::AlreadyExists,
        "permission_denied" => io::ErrorKind::PermissionDenied,
        "invalid_data" => io::ErrorKind::InvalidData,
        "invalid_input" => io::ErrorKind::InvalidInput,
        "directory_not_empty" => io::ErrorKind::DirectoryNotEmpty,
        "is_a_directory" => io::ErrorKind::IsADirectory,
        "not_a_directory" => io::ErrorKind::NotADirectory,
        "unsupported" => io::ErrorKind::Unsupported,
        "timed_out" => io::ErrorKind::TimedOut,
        _ => io::ErrorKind::Other,
    };
    io::Error::new(kind, e.msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_shape() {
        let r = Request { id: 7, req: Req::Read { path: "/a b/c.rs".into() } };
        let line = serde_json::to_string(&r).unwrap();
        assert_eq!(line, r#"{"id":7,"op":"read","path":"/a b/c.rs"}"#);
        let back: Request = serde_json::from_str(&line).unwrap();
        assert_eq!(back.req, r.req);
        let hello: Request = serde_json::from_str(r#"{"id":1,"op":"hello"}"#).unwrap();
        assert_eq!(hello.req, Req::Hello);
    }

    #[test]
    fn errors_keep_their_kind() {
        let e = io::Error::new(io::ErrorKind::NotFound, "gone");
        let back = error_from_wire(error_to_wire(&e));
        assert_eq!(back.kind(), io::ErrorKind::NotFound);
        assert_eq!(back.to_string(), "gone");
    }

    #[test]
    fn mtime_round_trips_exactly() {
        let t = SystemTime::UNIX_EPOCH + Duration::new(1_700_000_000, 123_456_789);
        let m = crate::pfs::Meta { is_dir: false, is_file: true, is_symlink: false, len: 3, mtime: Some(t) };
        let back: crate::pfs::Meta = WireMeta::from(m).into();
        assert_eq!(back, m);
    }

    #[test]
    fn bytes_round_trip() {
        let data = b"\xef\xbb\xbfhi\0\xff";
        assert_eq!(decode_bytes(&encode_bytes(data)).unwrap(), data);
    }
}
