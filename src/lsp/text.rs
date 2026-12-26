//! Positions and URIs: byte offsets (spans) <-> LSP positions (0-based line,
//! UTF-16 code unit column), and `file://` URIs <-> paths.

use std::path::{Path, PathBuf};

/// Line starts of one text, for position conversion.
pub struct LineIndex {
    starts: Vec<usize>,
}

impl LineIndex {
    pub fn new(text: &str) -> LineIndex {
        let mut starts = vec![0];
        for (i, b) in text.bytes().enumerate() {
            if b == b'\n' {
                starts.push(i + 1);
            }
        }
        LineIndex { starts }
    }

    /// The (line, UTF-16 column) of byte offset `off` (clamped to the text,
    /// and moved back to a character boundary).
    pub fn position(&self, text: &str, off: usize) -> (u32, u32) {
        let mut off = off.min(text.len());
        while !text.is_char_boundary(off) {
            off -= 1;
        }
        let line = match self.starts.binary_search(&off) {
            Ok(i) => i,
            Err(i) => i - 1,
        };
        let start = self.starts[line];
        let col: usize = text[start..off].chars().map(char::len_utf16).sum();
        (line as u32, col as u32)
    }

    /// The byte offset of (line, UTF-16 column). A column past the end of
    /// the line means its end; a line past the end means the end of the text.
    pub fn offset(&self, text: &str, line: u32, col: u32) -> usize {
        let Some(&start) = self.starts.get(line as usize) else {
            return text.len();
        };
        let end = self
            .starts
            .get(line as usize + 1)
            .map(|&e| e - 1)
            .unwrap_or(text.len());
        let mut units = 0usize;
        for (i, c) in text[start..end].char_indices() {
            if units >= col as usize || c == '\r' && start + i + 1 == end {
                return start + i;
            }
            units += c.len_utf16();
        }
        end
    }
}

/// The path of a `file://` URI.
pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    // an authority (`file://host/path`) other than empty or localhost is not ours
    let path = if rest.starts_with('/') {
        rest
    } else {
        let slash = rest.find('/')?;
        if &rest[..slash] != "localhost" {
            return None;
        }
        &rest[slash..]
    };
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
            if let Ok(v) = u8::from_str_radix(hex, 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    let s = String::from_utf8(out).ok()?;
    // `file:///c:/x` on Windows
    let b = s.as_bytes();
    if b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' {
        return Some(PathBuf::from(&s[1..]));
    }
    Some(PathBuf::from(s))
}

/// The `file://` URI of a path.
pub fn path_to_uri(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    let mut out = String::from("file://");
    if !s.starts_with('/') {
        out.push('/');
    }
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) || (b == b':' && out.len() > 8) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_positions() {
        let t = "fn main() {\n    let x = 1\n}\n";
        let li = LineIndex::new(t);
        assert_eq!(li.position(t, 0), (0, 0));
        assert_eq!(li.position(t, 16), (1, 4));
        assert_eq!(li.offset(t, 1, 4), 16);
        assert_eq!(li.position(t, t.len()), (3, 0));
        // past the end of a line: its end; past the last line: the end
        assert_eq!(li.offset(t, 0, 99), 11);
        assert_eq!(li.offset(t, 9, 0), t.len());
    }

    #[test]
    fn multibyte_positions() {
        // é is 2 bytes / 1 UTF-16 unit; 😀 is 4 bytes / 2 units; 中 is 3 bytes / 1 unit
        let t = "let s = \"é😀\" // 中\nx";
        let li = LineIndex::new(t);
        let quote2 = t.rfind('"').unwrap();
        assert_eq!(quote2, 15);
        assert_eq!(li.position(t, quote2), (0, 12));
        assert_eq!(li.offset(t, 0, 12), quote2);
        let han = t.find('中').unwrap();
        assert_eq!(li.position(t, han), (0, 17));
        assert_eq!(li.offset(t, 0, 17), han);
        assert_eq!(li.position(t, han + 3), (0, 18));
        // the middle of a surrogate pair maps to the character's start
        let emoji = t.find('😀').unwrap();
        assert_eq!(li.offset(t, 0, 11), emoji + 4);
        assert_eq!(li.offset(t, 0, 10), emoji);
        // an offset inside a character moves back to its start
        assert_eq!(li.position(t, emoji + 1), (0, 10));
        assert_eq!(li.position(t, t.len()), (1, 1));
    }

    #[test]
    fn crlf_lines() {
        let t = "ab\r\ncd";
        let li = LineIndex::new(t);
        assert_eq!(li.offset(t, 0, 5), 2);
        assert_eq!(li.position(t, 4), (1, 0));
    }

    #[test]
    fn uris() {
        let p = uri_to_path("file:///home/u/my%20proj/main.xr").unwrap();
        assert_eq!(p, PathBuf::from("/home/u/my proj/main.xr"));
        assert_eq!(path_to_uri(&p), "file:///home/u/my%20proj/main.xr");
        assert_eq!(
            uri_to_path("file:///c%3A/x/a.xr").unwrap(),
            PathBuf::from("c:/x/a.xr")
        );
        assert!(uri_to_path("untitled:Untitled-1").is_none());
    }
}
