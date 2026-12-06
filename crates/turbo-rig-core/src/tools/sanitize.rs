//! Incremental terminal-output sanitization.

#[derive(Default)]
enum State {
    #[default]
    Text,
    Escape,
    Csi,
    String,
    StringEscape,
    Charset,
}

/// Strips terminal controls while preserving UTF-8, newlines and tabs across chunks.
#[derive(Default)]
pub struct OutputSanitizer {
    state: State,
    utf8: Vec<u8>,
}

impl OutputSanitizer {
    /// Sanitize the next chunk. Incomplete UTF-8 and escape sequences are retained.
    pub fn push(&mut self, bytes: &[u8]) -> String {
        let mut out = String::new();
        for &byte in bytes {
            match self.state {
                State::Text => {
                    match byte {
                        0x1b => {
                            self.flush_invalid(&mut out);
                            self.state = State::Escape;
                        }
                        0x00..=0x08 | 0x0b..=0x1f | 0x7f => self.flush_invalid(&mut out),
                        _ => {
                            self.utf8.push(byte);
                            loop {
                                match std::str::from_utf8(&self.utf8) {
                                    Ok(s) => {
                                        out.extend(s.chars().filter(|c| {
                                            !c.is_control() || *c == '\n' || *c == '\t'
                                        }));
                                        self.utf8.clear();
                                        break;
                                    }
                                    Err(e) if e.error_len().is_none() => break,
                                    Err(e) => {
                                        let n = e.valid_up_to();
                                        if n > 0 {
                                            out.push_str(
                                                std::str::from_utf8(&self.utf8[..n])
                                                    .expect("validated prefix"),
                                            );
                                        }
                                        out.push('\u{fffd}');
                                        let consumed = n + e.error_len().unwrap_or(1);
                                        self.utf8.drain(..consumed);
                                    }
                                }
                            }
                        }
                    }
                }
                State::Escape => {
                    self.state = match byte {
                        b'[' => State::Csi,
                        b']' | b'P' | b'X' | b'^' | b'_' => State::String,
                        b'(' | b')' | b'*' | b'+' | b'-' | b'.' | b'/' | b'#' | b'%' => {
                            State::Charset
                        }
                        0x1b => State::Escape,
                        _ => State::Text,
                    }
                }
                State::Charset => self.state = State::Text,
                State::Csi => {
                    if (0x40..=0x7e).contains(&byte) {
                        self.state = State::Text;
                    }
                }
                State::String => match byte {
                    0x07 => self.state = State::Text,
                    0x1b => self.state = State::StringEscape,
                    _ => {}
                },
                State::StringEscape => {
                    self.state = match byte {
                        b'\\' => State::Text,
                        0x1b => State::StringEscape,
                        _ => State::String,
                    }
                }
            }
        }
        out
    }

    /// Finish a stream, replacing an incomplete UTF-8 sequence and dropping incomplete controls.
    pub fn finish(&mut self) -> String {
        let mut out = String::new();
        self.flush_invalid(&mut out);
        self.state = State::Text;
        out
    }

    fn flush_invalid(&mut self, out: &mut String) {
        if !self.utf8.is_empty() {
            out.push('\u{fffd}');
            self.utf8.clear();
        }
    }
}
