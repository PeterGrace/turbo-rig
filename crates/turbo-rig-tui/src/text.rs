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

/// Shown for a space inside an [`exact_parts`] value, so a row break can never hide one.
pub const VISIBLE_SPACE: char = '\u{2423}';

/// Characters an approval preview must not draw as themselves: controls, the bidi and
/// invisible format characters [`sanitize`] replaces, joiners, soft hyphen, variation
/// selectors, tags, invisible fillers and every space other than U+0020.
#[must_use]
pub fn is_deceptive(c: char) -> bool {
    c.is_control()
        || is_format_control(c)
        || (c != ' ' && c.is_whitespace())
        || matches!(c,
            '\u{00AD}' | '\u{034F}' | '\u{0600}'..='\u{0605}' | '\u{06DD}' | '\u{070F}'
            | '\u{115F}' | '\u{1160}' | '\u{17B4}' | '\u{17B5}' | '\u{180B}'..='\u{180F}'
            | '\u{200C}' | '\u{200D}' | '\u{3164}' | '\u{FE00}'..='\u{FE0F}' | '\u{FFA0}'
            | '\u{FFF9}'..='\u{FFFB}' | '\u{E0000}'..='\u{E0FFF}')
}

/// Display units of a value as an approval preview shows it: a quoted string of printable
/// ASCII in which `"` and `\` are escaped, `\n`, `\t` and `\r` are written as such, a space
/// is [`VISIBLE_SPACE`] and every other character is `\u{hex}`. The text is unambiguous
/// (it decodes to exactly one value), cannot reorder or hide anything, and is one cell per
/// character. An escape is one unit, so a row break never splits it.
#[must_use]
pub fn exact_parts(value: &str) -> Vec<String> {
    let mut parts = Vec::with_capacity(value.len() + 2);
    parts.push("\"".to_owned());
    for c in value.chars() {
        parts.push(match c {
            '"' => "\\\"".to_owned(),
            '\\' => "\\\\".to_owned(),
            '\n' => "\\n".to_owned(),
            '\t' => "\\t".to_owned(),
            '\r' => "\\r".to_owned(),
            ' ' => VISIBLE_SPACE.to_string(),
            '!'..='~' => c.to_string(),
            c => format!("\\u{{{:x}}}", u32::from(c)),
        });
    }
    parts.push("\"".to_owned());
    parts
}

/// Make text an approval shows faithful without making ordinary text unreadable: `\` becomes
/// `\\` and each [`is_deceptive`] character `\u{hex}`, so nothing is hidden or reordered and
/// every escape is distinguishable from literal text. Newlines are kept and tabs expanded.
#[must_use]
pub fn reveal(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push('\n'),
            '\t' => out.push_str("    "),
            c if is_deceptive(c) => out.push_str(&format!("\\u{{{:x}}}", u32::from(c))),
            c => out.push(c),
        }
    }
    out
}

/// Escape [`is_deceptive`] characters in serialized JSON as JSON `\uXXXX` escapes (surrogate
/// pairs above U+FFFF). The result is still JSON for the same value: serde already escapes
/// `\`, `"` and controls inside strings, and pretty-printing puts only newlines and spaces
/// outside them, which are kept.
#[must_use]
pub fn reveal_json(json: &str) -> String {
    let mut out = String::with_capacity(json.len());
    for c in json.chars() {
        if c != '\n' && is_deceptive(c) {
            let mut units = [0u16; 2];
            for unit in c.encode_utf16(&mut units) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exact(value: &str) -> String {
        exact_parts(value).concat()
    }

    #[test]
    fn exact_escapes_everything_that_could_hide_or_reorder_text() {
        let shown = exact("a b\"\\\n\t\r\u{1b}[2J\u{202E}gnp.exe\u{200D}\u{00A0}\u{0430}~");
        assert_eq!(
            shown,
            "\"a\u{2423}b\\\"\\\\\\n\\t\\r\\u{1b}[2J\\u{202e}gnp.exe\\u{200d}\\u{a0}\\u{430}~\""
        );
        assert!(
            shown
                .chars()
                .all(|c| c.is_ascii_graphic() || c == VISIBLE_SPACE)
        );
        // One cell per char: widths are exact.
        assert_eq!(width(&shown), shown.chars().count());
    }

    #[test]
    fn exact_is_unambiguous_for_literal_escape_text() {
        assert_ne!(exact("\u{202e}"), exact("\\u{202e}"));
        assert_ne!(exact(" "), exact("\u{2423}"));
    }

    #[test]
    fn reveal_escapes_invisible_and_bidi_but_keeps_readable_text() {
        assert_eq!(
            reveal("caf\u{e9} \u{202E}x\u{200B}\\u{202e}\u{1b}"),
            "caf\u{e9} \\u{202e}x\\u{200b}\\\\u{202e}\\u{1b}"
        );
        assert_eq!(reveal("a\nb\tc\rd"), "a\nb    c\\u{d}d");
    }

    #[test]
    fn reveal_json_stays_json_for_the_same_value() {
        let value = serde_json::json!({"cmd": "echo \u{202E}hi\u{E0041}\u{200D}"});
        let shown = reveal_json(&serde_json::to_string_pretty(&value).unwrap());
        assert!(!shown.chars().any(is_deceptive_not_newline), "{shown}");
        let back: serde_json::Value = serde_json::from_str(&shown).unwrap();
        assert_eq!(back, value);
    }

    fn is_deceptive_not_newline(c: char) -> bool {
        c != '\n' && is_deceptive(c)
    }
}
