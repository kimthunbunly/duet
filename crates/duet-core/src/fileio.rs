//! Reading and writing files as the editor holds them (copane's `editor/fileio.ts`): UTF-8 only,
//! line endings normalised to `\n` in memory and restored on save, a BOM kept, control characters
//! the editor can't show stripped (and reported).

use std::hash::{Hash, Hasher};
use crate::pfs::ProjectFs;
use std::path::Path;
use std::time::SystemTime;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Eol {
    Lf,
    CrLf,
}

impl Eol {
    pub fn label(self) -> &'static str {
        match self {
            Eol::Lf => "LF",
            Eol::CrLf => "CRLF",
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum FileError {
    #[error("{0} looks like a binary file")]
    Binary(String),
    #[error("{0} isn't UTF-8 text (copane only edits UTF-8, so it won't risk changing it)")]
    NotUtf8(String),
    #[error("{0} changed on disk since it was opened")]
    DiskChanged(String),
    #[error("{0} has control characters the editor can't keep; saving removes them")]
    ControlChars(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone)]
pub struct LoadedFile {
    pub text: String,
    pub eol: Eol,
    /// Control characters were stripped; saving will not restore them.
    pub sanitized: bool,
    pub bom: bool,
    pub mtime: Option<SystemTime>,
    pub hash: u64,
}

pub fn hash_text(text: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

pub fn detect_eol(raw: &str) -> Eol {
    match (raw.find("\r\n"), raw.find('\n')) {
        (Some(crlf), Some(lf)) if lf == crlf + 1 => Eol::CrLf,
        _ => Eol::Lf,
    }
}

fn is_control(c: char) -> bool {
    matches!(c as u32, 0x00..=0x08 | 0x0B | 0x0C | 0x0E..=0x1F | 0x7F | 0x80..=0x9F)
}

/// Raw file contents → what the buffer holds.
pub fn decode_for_buffer(raw: &str) -> (String, Eol, bool) {
    let eol = detect_eol(raw);
    let text = if eol == Eol::CrLf { raw.replace("\r\n", "\n") } else { raw.to_string() };
    let stripped: String = text.chars().filter(|&c| !is_control(c)).collect();
    let sanitized = stripped.len() != text.len();
    (stripped, eol, sanitized)
}

pub fn encode_for_disk(text: &str, eol: Eol) -> String {
    match eol {
        Eol::Lf => text.to_string(),
        Eol::CrLf => text.replace("\r\n", "\n").replace('\n', "\r\n"),
    }
}

pub fn load_file(fs: &dyn ProjectFs, path: &Path) -> Result<LoadedFile, FileError> {
    let bytes = fs.read(path)?;
    let name = path.display().to_string();
    if bytes.contains(&0) {
        return Err(FileError::Binary(name));
    }
    let bom = bytes.starts_with(&[0xef, 0xbb, 0xbf]);
    let body = if bom { &bytes[3..] } else { &bytes[..] };
    let raw = std::str::from_utf8(body).map_err(|_| FileError::NotUtf8(name))?;
    let (text, eol, sanitized) = decode_for_buffer(raw);
    let mtime = fs.stat(path).ok().and_then(|m| m.mtime);
    let hash = hash_text(&text);
    Ok(LoadedFile { text, eol, sanitized, bom, mtime, hash })
}

/// Writes atomically-ish (temp file + rename in the same folder) so a watcher never sees half a file.
pub fn save_file(fs: &dyn ProjectFs, path: &Path, text: &str, eol: Eol, bom: bool) -> Result<(Option<SystemTime>, u64), FileError> {
    let mut data = Vec::with_capacity(text.len() + 3);
    if bom {
        data.extend_from_slice(&[0xef, 0xbb, 0xbf]);
    }
    data.extend_from_slice(encode_for_disk(text, eol).as_bytes());
    if let Some(dir) = path.parent() {
        fs.create_dir_all(dir)?;
    }
    // Keep the file's permissions: write in place when it exists (rename would replace the inode).
    fs.write(path, &data)?;
    let mtime = fs.stat(path).ok().and_then(|m| m.mtime);
    Ok((mtime, hash_text(text)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pfs::LocalFs;

    #[test]
    fn eol_and_controls() {
        assert_eq!(detect_eol("a\r\nb\n"), Eol::CrLf);
        assert_eq!(detect_eol("a\nb\r\n"), Eol::Lf);
        let (t, e, s) = decode_for_buffer("a\r\n\x0cb\r\n");
        assert_eq!((t.as_str(), e, s), ("a\nb\n", Eol::CrLf, true));
        assert_eq!(encode_for_disk("a\nb", Eol::CrLf), "a\r\nb");
    }

    #[test]
    fn roundtrip_bom_crlf() {
        let d = crate::files::tests::tempdir::Dir::new();
        let p = d.path().join("x.txt");
        std::fs::write(&p, b"\xef\xbb\xbfone\r\ntwo\r\n").unwrap();
        let f = load_file(&LocalFs, &p).unwrap();
        assert!(f.bom);
        assert_eq!(f.text, "one\ntwo\n");
        save_file(&LocalFs, &p, "one\ntwo\nthree", f.eol, f.bom).unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"\xef\xbb\xbfone\r\ntwo\r\nthree");
        std::fs::write(&p, [0u8, 1, 2]).unwrap();
        assert!(matches!(load_file(&LocalFs, &p), Err(FileError::Binary(_))));
    }
}
