//! Multi-line prompt editor: grapheme-aware editing over a bounded buffer.

use unicode_segmentation::UnicodeSegmentation;

use crate::text::{sanitize, truncate_bytes, width, wrap_ranges};

/// One visual row: a byte range of the buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    /// Start byte.
    pub start: usize,
    /// End byte (exclusive, before any newline).
    pub end: usize,
    last_of_line: bool,
}

/// The prompt buffer and cursor. Offsets are always grapheme-cluster boundaries.
#[derive(Clone, Debug)]
pub struct Editor {
    text: String,
    cursor: usize,
    max_bytes: usize,
    width: usize,
}

impl Editor {
    /// An empty editor holding at most `max_bytes` of text.
    #[must_use]
    pub fn new(max_bytes: usize) -> Self {
        Self {
            text: String::new(),
            cursor: 0,
            max_bytes,
            width: 80,
        }
    }

    /// Buffer contents.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// True when the buffer holds nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Cursor byte offset.
    #[must_use]
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// Record the wrap width used by vertical movement; the renderer sets it to the width it
    /// draws at.
    pub fn set_width(&mut self, width: usize) {
        self.width = width.max(1);
    }

    /// Take the buffer, leaving the editor empty.
    pub fn take(&mut self) -> String {
        self.cursor = 0;
        std::mem::take(&mut self.text)
    }

    /// Insert sanitized text at the cursor, dropping whatever exceeds the bound.
    pub fn insert_str(&mut self, input: &str) {
        let clean = sanitize(input);
        let room = self.max_bytes.saturating_sub(self.text.len());
        let part = truncate_bytes(&clean, room);
        self.text.insert_str(self.cursor, part);
        self.cursor += part.len();
    }

    /// Insert a line break.
    pub fn newline(&mut self) {
        self.insert_str("\n");
    }

    fn prev_boundary(&self, at: usize) -> usize {
        self.text[..at]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(i, _)| i)
    }

    fn next_boundary(&self, at: usize) -> usize {
        self.text[at..]
            .grapheme_indices(true)
            .nth(1)
            .map_or(self.text.len(), |(i, _)| at + i)
    }

    /// Delete the grapheme before the cursor.
    pub fn backspace(&mut self) {
        if self.cursor > 0 {
            let start = self.prev_boundary(self.cursor);
            self.text.replace_range(start..self.cursor, "");
            self.cursor = start;
        }
    }

    /// Delete the grapheme under the cursor.
    pub fn delete(&mut self) {
        if self.cursor < self.text.len() {
            let end = self.next_boundary(self.cursor);
            self.text.replace_range(self.cursor..end, "");
        }
    }

    /// Move one grapheme left.
    pub fn left(&mut self) {
        self.cursor = self.prev_boundary(self.cursor);
    }

    /// Move one grapheme right.
    pub fn right(&mut self) {
        if self.cursor < self.text.len() {
            self.cursor = self.next_boundary(self.cursor);
        }
    }

    /// Move to the start of the logical line.
    pub fn home(&mut self) {
        self.cursor = self.text[..self.cursor].rfind('\n').map_or(0, |i| i + 1);
    }

    /// Move to the end of the logical line.
    pub fn end(&mut self) {
        self.cursor = self.text[self.cursor..]
            .find('\n')
            .map_or(self.text.len(), |i| self.cursor + i);
    }

    /// Visual rows when wrapped at `max` cells; always at least one.
    #[must_use]
    pub fn rows(&self, max: usize) -> Vec<Row> {
        let mut rows = Vec::new();
        let mut offset = 0;
        for line in self.text.split('\n') {
            let ranges = wrap_ranges(line, max);
            let count = ranges.len();
            for (i, (a, b)) in ranges.into_iter().enumerate() {
                rows.push(Row {
                    start: offset + a,
                    end: offset + b,
                    last_of_line: i + 1 == count,
                });
            }
            offset += line.len() + 1;
        }
        rows
    }

    /// Cursor row and column (in cells) for the given wrap width.
    #[must_use]
    pub fn cursor_cell(&self, max: usize) -> (usize, usize) {
        let rows = self.rows(max);
        for (i, row) in rows.iter().enumerate() {
            if self.cursor >= row.start
                && (self.cursor < row.end || (self.cursor == row.end && row.last_of_line))
            {
                return (i, width(&self.text[row.start..self.cursor]));
            }
        }
        (rows.len().saturating_sub(1), 0)
    }

    fn move_rows(&mut self, delta: isize) {
        let rows = self.rows(self.width);
        let (row, col) = self.cursor_cell(self.width);
        let Some(target) = row
            .checked_add_signed(delta)
            .and_then(|r| rows.get(r).copied())
        else {
            return;
        };
        let mut used = 0;
        let mut at = target.start;
        for (i, g) in self.text[target.start..target.end].grapheme_indices(true) {
            let w = width(g);
            if used + w > col {
                break;
            }
            used += w;
            at = target.start + i + g.len();
        }
        self.cursor = at;
    }

    /// Move up one visual row, keeping the column where possible.
    pub fn up(&mut self) {
        self.move_rows(-1);
    }

    /// Move down one visual row.
    pub fn down(&mut self) {
        self.move_rows(1);
    }
}
