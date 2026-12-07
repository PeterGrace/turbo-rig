//! Copying text out of the interface: a native clipboard seam, the OSC 52 escape sequence, and
//! the terminal output seam that carries it. The interface never touches a real clipboard or
//! the terminal itself; the binary supplies both.

use std::io::{self, Write};

use ratatui::backend::{CrosstermBackend, TestBackend};

/// The copy could not be made. The reason is not shown: it is never observable to the user in a
/// useful form, and the dialog says what to do instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClipboardUnavailable;

/// A system clipboard. `Ok` means the text was handed to the clipboard and the call observed
/// that, so only then may the interface say "Copied".
pub trait Clipboard: Send {
    /// Place `text` on the clipboard.
    ///
    /// # Errors
    /// Returns [`ClipboardUnavailable`] when there is no clipboard or it refused the text.
    fn set_text(&mut self, text: &str) -> Result<(), ClipboardUnavailable>;
}

/// No clipboard: every copy fails. The default until the binary supplies one.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoClipboard;

impl Clipboard for NoClipboard {
    fn set_text(&mut self, _: &str) -> Result<(), ClipboardUnavailable> {
        Err(ClipboardUnavailable)
    }
}

/// Writes raw bytes to the terminal a backend draws on, in order with its own output.
pub trait BackendOutput {
    /// Write `bytes` and flush.
    ///
    /// # Errors
    /// Returns the terminal's write error.
    fn write_raw(&mut self, bytes: &[u8]) -> io::Result<()>;
}

impl<W: Write> BackendOutput for CrosstermBackend<W> {
    fn write_raw(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.write_all(bytes)?;
        self.flush()
    }
}

/// A test backend has no terminal behind it; the bytes are dropped.
impl BackendOutput for TestBackend {
    fn write_raw(&mut self, _: &[u8]) -> io::Result<()> {
        Ok(())
    }
}

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |acc, (i, b)| acc | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(BASE64[((n >> (18 - 6 * i)) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The OSC 52 sequence that sets the terminal's clipboard: `ESC ] 52 ; c ; <base64> BEL`.
/// `None` when the text holds a control character, which is never written to a terminal.
#[must_use]
pub fn osc52(text: &str) -> Option<Vec<u8>> {
    if text.chars().any(char::is_control) {
        return None;
    }
    Some(format!("\x1b]52;c;{}\x07", base64(text.as_bytes())).into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_the_rfc_vectors() {
        for (plain, coded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(plain.as_bytes()), coded);
        }
    }

    #[test]
    fn osc52_has_the_exact_bytes() {
        assert_eq!(
            osc52("https://a.example/x?y=1").unwrap(),
            b"\x1b]52;c;aHR0cHM6Ly9hLmV4YW1wbGUveD95PTE=\x07".to_vec()
        );
    }

    #[test]
    fn osc52_refuses_control_characters() {
        assert_eq!(osc52("https://a.example/\x1b]52;c;x"), None);
        assert_eq!(osc52("a\nb"), None);
    }
}
