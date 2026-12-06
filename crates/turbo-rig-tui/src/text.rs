//! Display text helpers. All text from models, tools and files passes through [`sanitize`]
//! before it can reach the terminal, so it cannot inject escape sequences.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const REPLACEMENT: char = '\u{FFFD}';

/// Characters that reorder or hide text without being control codes. ZWJ and ZWNJ stay: emoji
/// sequences and several scripts need them.
fn is_format_control(c: char) -> bool {
    matches!(c,
        '\u{061C}' | '\u{200B}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}'
        | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{206F}' | '\u{FEFF}')
}

/// Make external text safe to draw: keep `\n`, expand tabs, normalize `\r`, and replace every
/// other control (C0, DEL, C1, including ESC) and bidirectional/invisible format character.
#[must_use]
pub fn sanitize(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\n' => out.push('\n'),
            '\r' => {
                if chars.peek() != Some(&'\n') {
                    out.push('\n');
                }
            }
            '\t' => out.push_str("    "),
            c if c.is_control() || is_format_control(c) => out.push(REPLACEMENT),
            c => out.push(c),
        }
    }
    out
}

/// Display width of a string in terminal cells.
#[must_use]
pub fn width(s: &str) -> usize {
    UnicodeWidthStr::width(s)
}

/// Wrap one logical line (no `\n`) into rows no wider than `max`, never splitting a grapheme
/// cluster and preferring to break after a space. A cluster wider than `max` gets its own
/// row. Returns contiguous byte ranges covering the whole line.
#[must_use]
pub fn wrap_ranges(line: &str, max: usize) -> Vec<(usize, usize)> {
    let max = max.max(1);
    let mut rows = Vec::new();
    let (mut start, mut used) = (0, 0);
    // Where a row could end after the most recent space, and the width used up to it.
    let mut soft: Option<(usize, usize)> = None;
    for (index, grapheme) in line.grapheme_indices(true) {
        let w = width(grapheme);
        if used > 0 && used + w > max {
            let (cut, kept) = match soft {
                Some((cut, kept)) if cut > start => (cut, kept),
                _ => (index, used),
            };
            rows.push((start, cut));
            start = cut;
            used = if cut == index { 0 } else { used - kept };
            soft = None;
        }
        used += w;
        if grapheme == " " {
            soft = Some((index + 1, used));
        }
    }
    rows.push((start, line.len()));
    rows
}

/// Wrap text, preserving explicit newlines, into owned rows.
#[must_use]
pub fn wrap(text: &str, max: usize) -> Vec<String> {
    let mut rows = Vec::new();
    for line in text.split('\n') {
        for (a, b) in wrap_ranges(line, max) {
            rows.push(line[a..b].to_string());
        }
    }
    rows
}

/// Keep at most `max` bytes of `text`, cutting on a character boundary.
#[must_use]
pub fn truncate_bytes(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Clip to `max` cells, ending with an ellipsis when cut.
#[must_use]
pub fn clip(text: &str, max: usize) -> String {
    if width(text) <= max {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for g in text.graphemes(true) {
        let w = width(g);
        if used + w + 1 > max {
            break;
        }
        out.push_str(g);
        used += w;
    }
    out.push('…');
    out
}
