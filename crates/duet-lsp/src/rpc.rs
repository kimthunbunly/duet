//! JSON-RPC 2.0 over a language server's stdio (LSP base protocol: `Content-Length` framing).

use serde_json::Value;

/// Frame a message: `Content-Length: N\r\n\r\n` + the JSON body (N in bytes).
pub fn encode(msg: &Value) -> Vec<u8> {
    let body = serde_json::to_vec(msg).unwrap_or_default();
    let mut out = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
    out.extend_from_slice(&body);
    out
}

/// Collects bytes as they arrive and hands out whole message bodies.
#[derive(Debug, Default)]
pub struct FrameParser {
    buf: Vec<u8>,
    /// Bytes before this were already handed out.
    head: usize,
}

impl FrameParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add bytes read from the server.
    pub fn push(&mut self, bytes: &[u8]) {
        // Drop what was parsed before growing, so the buffer doesn't keep every message.
        if self.head > 0 && (self.head == self.buf.len() || self.head > 64 * 1024) {
            self.buf.drain(..self.head);
            self.head = 0;
            // One huge answer (references, workspace symbols) grew it: don't keep that for good.
            if self.buf.is_empty() && self.buf.capacity() > 1024 * 1024 {
                self.buf = Vec::with_capacity(64 * 1024);
            }
        }
        self.buf.extend_from_slice(bytes);
    }

    /// The next complete message body, if one has fully arrived.
    pub fn next_body(&mut self) -> Option<Vec<u8>> {
        loop {
            let pending = &self.buf[self.head..];
            let header_end = pending.windows(4).position(|w| w == b"\r\n\r\n")?;
            let header = String::from_utf8_lossy(&pending[..header_end]);
            let start = header_end + 4;
            let Some(len) = content_length(&header) else {
                // A header without a length: skip it.
                self.head += start;
                continue;
            };
            if pending.len() < start + len {
                return None;
            }
            let body = pending[start..start + len].to_vec();
            self.head += start + len;
            return Some(body);
        }
    }

    /// The next complete message that parses as JSON (malformed ones are skipped).
    pub fn next_message(&mut self) -> Option<Value> {
        while let Some(body) = self.next_body() {
            if let Ok(v) = serde_json::from_slice(&body) {
                return Some(v);
            }
        }
        None
    }
}

fn content_length(header: &str) -> Option<usize> {
    header.split("\r\n").find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.trim()
            .eq_ignore_ascii_case("content-length")
            .then(|| value.trim().parse().ok())?
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn encodes_length_in_bytes() {
        let out = encode(&json!({"a": "é"}));
        let text = String::from_utf8(out).unwrap();
        assert_eq!(text, "Content-Length: 10\r\n\r\n{\"a\":\"é\"}");
    }

    #[test]
    fn parses_partial_and_multiple_messages() {
        let mut all = encode(&json!({"id": 1, "result": "é".repeat(1000)}));
        all.extend(encode(&json!({"method": "note", "params": {"n": 2}})));
        all.extend(encode(&json!({"id": 3, "result": null})));
        let mut p = FrameParser::new();
        let mut got = Vec::new();
        // Uneven chunks, splitting headers, bodies and multi-byte characters.
        for (i, chunk) in all.chunks(7).enumerate() {
            p.push(chunk);
            if i % 3 == 0 {
                while let Some(m) = p.next_message() {
                    got.push(m);
                }
            }
        }
        while let Some(m) = p.next_message() {
            got.push(m);
        }
        assert_eq!(got.len(), 3);
        assert_eq!(got[0]["result"].as_str().unwrap().chars().count(), 1000);
        assert_eq!(got[1]["params"]["n"], 2);
        assert_eq!(got[2]["id"], 3);
        assert!(p.next_message().is_none());
    }

    #[test]
    fn several_messages_in_one_chunk_and_extra_headers() {
        let mut p = FrameParser::new();
        let body = br#"{"id":1}"#;
        let mut bytes = format!(
            "content-length: {}\r\nContent-Type: application/vscode-jsonrpc; charset=utf-8\r\n\r\n",
            body.len()
        )
        .into_bytes();
        bytes.extend_from_slice(body);
        bytes.extend(encode(&json!({"id": 2})));
        p.push(&bytes);
        assert_eq!(p.next_message().unwrap()["id"], 1);
        assert_eq!(p.next_message().unwrap()["id"], 2);
        assert!(p.next_message().is_none());
    }

    #[test]
    fn skips_headers_without_length_and_malformed_bodies() {
        let mut p = FrameParser::new();
        p.push(b"X-Junk: 1\r\n\r\n");
        p.push(b"Content-Length: 3\r\n\r\n{x}");
        p.push(&encode(&json!({"ok": true})));
        assert_eq!(p.next_message().unwrap()["ok"], true);
    }

    #[test]
    fn waits_for_the_whole_body() {
        let mut p = FrameParser::new();
        p.push(b"Content-Length: 8\r\n\r\n{\"id\"");
        assert!(p.next_body().is_none());
        p.push(b":1}");
        assert_eq!(p.next_body().unwrap(), br#"{"id":1}"#);
    }
}
