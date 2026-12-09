//! `file://` URIs ↔ paths (what Node's `pathToFileURL` / `fileURLToPath` do).

use std::path::{Path, PathBuf};

/// Bytes a URL path must escape (WHATWG path set, plus `%`).
fn escape(b: u8) -> bool {
    b <= 0x20
        || b >= 0x7f
        || matches!(
            b,
            b'"' | b'#' | b'%' | b'<' | b'>' | b'?' | b'`' | b'{' | b'}'
        )
}

/// `/a b/é.rs` → `file:///a%20b/%C3%A9.rs`.
pub fn path_to_uri(path: &Path) -> String {
    let mut s = path.to_string_lossy().into_owned();
    if cfg!(windows) {
        s = s.replace('\\', "/");
    }
    let mut out = String::from("file://");
    if !s.starts_with('/') {
        // C:/x → file:///C:/x
        out.push('/');
    }
    for b in s.bytes() {
        if escape(b) {
            out.push_str(&format!("%{b:02X}"));
        } else {
            out.push(b as char);
        }
    }
    out
}

/// `file:///a%20b/x.rs` → `/a b/x.rs`. Other schemes come back as they are (copane does the same).
pub fn uri_to_path(uri: &str) -> PathBuf {
    let Some(rest) = uri.strip_prefix("file://") else {
        return PathBuf::from(uri);
    };
    // file://localhost/x and file:///x; file://host/share is a UNC path.
    let (host, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let decoded = String::from_utf8_lossy(&percent_decode(path)).into_owned();
    if cfg!(windows) {
        let p = decoded
            .strip_prefix('/')
            .filter(|p| p.as_bytes().get(1) == Some(&b':'))
            .unwrap_or(&decoded);
        let p = p.replace('/', "\\");
        if !host.is_empty() && host != "localhost" {
            return PathBuf::from(format!("\\\\{host}{p}"));
        }
        return PathBuf::from(p);
    }
    if !host.is_empty() && host != "localhost" {
        return PathBuf::from(format!("//{host}{decoded}"));
    }
    PathBuf::from(decoded)
}

fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2]))
        {
            out.push(h * 16 + l);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

fn hex(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        for p in ["/a/b.rs", "/a b/é ü.ts", "/x/#weird?%.txt", "/"] {
            let uri = path_to_uri(Path::new(p));
            assert!(uri.starts_with("file:///"), "{uri}");
            assert_eq!(uri_to_path(&uri), PathBuf::from(p), "{uri}");
        }
        assert_eq!(path_to_uri(Path::new("/a b/é")), "file:///a%20b/%C3%A9");
    }

    #[test]
    fn decodes_what_servers_send() {
        assert_eq!(
            uri_to_path("file:///a/%3Cb%3e.rs"),
            PathBuf::from("/a/<b>.rs")
        );
        assert_eq!(uri_to_path("file://localhost/a/b"), PathBuf::from("/a/b"));
        assert_eq!(uri_to_path("file:///a/100%"), PathBuf::from("/a/100%"));
        assert_eq!(
            uri_to_path("untitled:Untitled-1"),
            PathBuf::from("untitled:Untitled-1")
        );
    }
}
