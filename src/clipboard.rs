//! Clipboard writes to the real terminal through OSC 52 (clanker-wrangler §3.3, SPEC §4.4
//! "Mouse"): text `wi` selected itself, and clipboard writes made by the programs in panes.
//! Windows Terminal honours OSC 52, and over RDP the Windows clipboard reaches the client.

/// The OSC 52 sequence that puts `text` on the system clipboard.
pub fn osc52(text: &str) -> Vec<u8> {
    sequence(b"c", base64(text.as_bytes()).as_bytes())
}

/// Re-emit a pane's clipboard write (`selector` and already base64-encoded `data`, as vt100's
/// `copy_to_clipboard` callback gives them). `None` if either holds anything but the characters
/// OSC 52 allows, so a pane can't smuggle other escape sequences out to the real terminal.
pub fn forward(selector: &[u8], data: &[u8]) -> Option<Vec<u8>> {
    let selector_ok = selector.iter().all(|c| b"cpqs01234567".contains(c));
    let data_ok = data
        .iter()
        .all(|&c| c.is_ascii_alphanumeric() || c == b'+' || c == b'/' || c == b'=');
    if !selector_ok || !data_ok || data.is_empty() {
        return None;
    }
    let selector: &[u8] = if selector.is_empty() { b"c" } else { selector };
    Some(sequence(selector, data))
}

fn sequence(selector: &[u8], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 10);
    out.extend_from_slice(b"\x1b]52;");
    out.extend_from_slice(selector);
    out.push(b';');
    out.extend_from_slice(data);
    out.push(0x07);
    out
}

/// Standard base64 with padding (RFC 4648 §4).
pub fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_rfc4648_vectors() {
        for (plain, encoded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(plain.as_bytes()), encoded, "{plain:?}");
        }
        assert_eq!(base64("é\n".as_bytes()), "w6kK");
        assert_eq!(base64(&[0xff, 0xfe, 0x00]), "//4A");
    }

    #[test]
    fn osc52_wraps_the_text() {
        assert_eq!(osc52("hi"), b"\x1b]52;c;aGk=\x07".to_vec());
    }

    #[test]
    fn pane_clipboard_writes_are_forwarded_only_when_clean() {
        assert_eq!(forward(b"c", b"aGk="), Some(b"\x1b]52;c;aGk=\x07".to_vec()));
        assert_eq!(forward(b"", b"aGk="), Some(b"\x1b]52;c;aGk=\x07".to_vec()));
        assert_eq!(
            forward(b"pc", b"aGk="),
            Some(b"\x1b]52;pc;aGk=\x07".to_vec())
        );
        assert_eq!(forward(b"c", b"aGk\x1b[2J"), None);
        assert_eq!(forward(b"c\x1b", b"aGk="), None);
        assert_eq!(forward(b"c", b""), None);
    }
}
