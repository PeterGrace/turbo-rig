//! A small field form shared by the management dialogs: single-line text fields and
//! choices. It never holds secrets: credential fields take the *name* of an environment
//! variable, and validation refuses anything else.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use super::{DRow, plain};
use crate::render::LineKind;

/// Longest text a field accepts.
pub const MAX_FIELD: usize = 1024;

/// How a field is edited.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Free single-line text.
    Text,
    /// One of a fixed set, chosen with Left and Right.
    Choice(Vec<&'static str>),
}

/// One labelled field.
#[derive(Clone, Debug)]
pub struct Field {
    /// Label shown before the value.
    pub label: &'static str,
    /// Current text (or the chosen option for a choice).
    pub value: String,
    /// Editing behaviour.
    pub kind: Kind,
    /// A read-only field shows its value and is skipped by editing.
    pub fixed: bool,
    /// Line breaks are allowed (Ctrl+J inserts one, and a paste keeps them).
    pub multiline: bool,
}

impl Field {
    /// A text field.
    #[must_use]
    pub fn text(label: &'static str, value: &str) -> Self {
        Self {
            label,
            value: value.to_owned(),
            kind: Kind::Text,
            fixed: false,
            multiline: false,
        }
    }
    /// A text field that may hold several lines.
    #[must_use]
    pub fn multiline(label: &'static str, value: &str) -> Self {
        Self {
            multiline: true,
            ..Self::text(label, value)
        }
    }
    /// A choice field starting at `current` (the first option when it is not one).
    #[must_use]
    pub fn choice(label: &'static str, options: &[&'static str], current: &str) -> Self {
        let value = options
            .iter()
            .find(|o| **o == current)
            .or_else(|| options.first())
            .map_or(String::new(), |o| (*o).to_owned());
        Self {
            label,
            value,
            kind: Kind::Choice(options.to_vec()),
            fixed: false,
            multiline: false,
        }
    }
    /// A field that cannot be edited.
    #[must_use]
    pub fn fixed(label: &'static str, value: &str) -> Self {
        Self {
            label,
            value: value.to_owned(),
            kind: Kind::Text,
            fixed: true,
            multiline: false,
        }
    }
}

/// What a key asked of the owner of the form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormOut {
    /// Nothing for the owner to do.
    None,
    /// The user asked to submit.
    Submit,
    /// The user abandoned the form.
    Cancel,
}

/// A titled list of fields with one focused.
#[derive(Clone, Debug)]
pub struct Form {
    /// Dialog title.
    pub title: String,
    /// Fields in order.
    pub fields: Vec<Field>,
    /// Focused field.
    pub focus: usize,
    /// Why the last submit was refused (already safe text).
    pub error: Option<String>,
    /// Set after submit until the runtime answers.
    pub submitting: bool,
}

impl Form {
    /// A form focused on its first editable field.
    #[must_use]
    pub fn new(title: &str, fields: Vec<Field>) -> Self {
        let focus = fields.iter().position(|f| !f.fixed).unwrap_or(0);
        Self {
            title: title.to_owned(),
            fields,
            focus,
            error: None,
            submitting: false,
        }
    }

    /// The text of the field labelled `label`.
    #[must_use]
    pub fn get(&self, label: &str) -> &str {
        self.fields
            .iter()
            .find(|f| f.label == label)
            .map_or("", |f| f.value.as_str())
    }

    fn step(&mut self, forward: bool) {
        let n = self.fields.len();
        for _ in 0..n {
            self.focus = if forward {
                (self.focus + 1) % n
            } else {
                (self.focus + n - 1) % n
            };
            if !self.fields[self.focus].fixed {
                return;
            }
        }
    }

    /// Insert pasted text into the focused text field (line breaks are dropped).
    pub fn paste(&mut self, pasted: &str) {
        if self.submitting {
            return;
        }
        let Some(field) = self.fields.get_mut(self.focus) else {
            return;
        };
        if field.fixed || field.kind != Kind::Text {
            return;
        }
        let multiline = field.multiline;
        let clean: String = crate::text::sanitize(pasted)
            .chars()
            .map(|c| if c == '\n' && !multiline { ' ' } else { c })
            .filter(|c| !c.is_control() || (multiline && *c == '\n'))
            .take(MAX_FIELD)
            .collect();
        if field.value.len() + clean.len() <= MAX_FIELD {
            field.value.push_str(&clean);
            self.error = None;
        }
    }

    /// Handle one key.
    pub fn key(&mut self, key: KeyEvent) -> FormOut {
        if key.kind == KeyEventKind::Release {
            return FormOut::None;
        }
        if key.code == KeyCode::Esc {
            return FormOut::Cancel;
        }
        if self.submitting {
            return FormOut::None;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Enter => return FormOut::Submit,
            KeyCode::Char('s') if ctrl => return FormOut::Submit,
            KeyCode::Tab | KeyCode::Down => self.step(true),
            KeyCode::BackTab | KeyCode::Up => self.step(false),
            KeyCode::Left | KeyCode::Right => {
                let forward = key.code == KeyCode::Right;
                if let Some(field) = self.fields.get_mut(self.focus)
                    && !field.fixed
                    && let Kind::Choice(options) = &field.kind
                    && !options.is_empty()
                {
                    let at = options.iter().position(|o| *o == field.value).unwrap_or(0);
                    let n = options.len();
                    field.value = options[if forward {
                        (at + 1) % n
                    } else {
                        (at + n - 1) % n
                    }]
                    .to_owned();
                    self.error = None;
                }
            }
            KeyCode::Backspace => {
                if let Some(field) = self.fields.get_mut(self.focus)
                    && !field.fixed
                    && field.kind == Kind::Text
                {
                    field.value.pop();
                    self.error = None;
                }
            }
            KeyCode::Char('j') if ctrl => {
                if let Some(field) = self.fields.get_mut(self.focus)
                    && !field.fixed
                    && field.multiline
                    && field.value.len() < MAX_FIELD
                {
                    field.value.push('\n');
                }
            }
            KeyCode::Char('u') if ctrl => {
                if let Some(field) = self.fields.get_mut(self.focus)
                    && !field.fixed
                    && field.kind == Kind::Text
                {
                    field.value.clear();
                }
            }
            KeyCode::Char(c) if !ctrl && !key.modifiers.contains(KeyModifiers::ALT) => {
                if let Some(field) = self.fields.get_mut(self.focus)
                    && !field.fixed
                {
                    match &field.kind {
                        Kind::Text => {
                            if field.value.len() + c.len_utf8() <= MAX_FIELD && !c.is_control() {
                                field.value.push(c);
                                self.error = None;
                            }
                        }
                        // A letter picks the first option starting with it.
                        Kind::Choice(options) => {
                            if let Some(o) = options.iter().find(|o| o.starts_with(c)) {
                                field.value = (*o).to_owned();
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        FormOut::None
    }

    /// The form as sheet rows: one selectable row per field.
    #[must_use]
    pub fn rows(&self) -> Vec<DRow> {
        let mut rows = Vec::new();
        for (i, field) in self.fields.iter().enumerate() {
            let value = plain(&field.value).replace('\n', "\u{21B5}");
            let shown = match (&field.kind, field.fixed) {
                (_, true) => format!("{value}  (fixed)"),
                (Kind::Choice(_), false) => format!("< {value} >"),
                (Kind::Text, false) if i == self.focus => format!("{value}_"),
                (Kind::Text, false) => value,
            };
            rows.push(DRow::item(format!("{:<18} {shown}", field.label), i));
        }
        rows.push(DRow::plain(String::new(), LineKind::Normal));
        rows.push(DRow::plain(
            "Tab moves, Left/Right changes a choice, Enter saves, Esc cancels.",
            LineKind::Dim,
        ));
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn typing_choices_and_submit() {
        let mut f = Form::new(
            "t",
            vec![
                Field::fixed("Name", "alpha"),
                Field::text("Command", ""),
                Field::choice("Auth", &["none", "bearer", "oauth"], "none"),
            ],
        );
        assert_eq!(f.focus, 1, "focus skips a fixed field");
        for c in "ls".chars() {
            f.key(press(KeyCode::Char(c)));
        }
        assert_eq!(f.get("Command"), "ls");
        f.key(press(KeyCode::Tab));
        f.key(press(KeyCode::Right));
        assert_eq!(f.get("Auth"), "bearer");
        f.key(press(KeyCode::Char('o')));
        assert_eq!(f.get("Auth"), "oauth");
        assert_eq!(f.key(press(KeyCode::Enter)), FormOut::Submit);
        assert_eq!(f.key(press(KeyCode::Esc)), FormOut::Cancel);
    }

    #[test]
    fn a_fixed_field_and_a_submitting_form_ignore_typing() {
        let mut f = Form::new("t", vec![Field::fixed("Name", "alpha")]);
        f.key(press(KeyCode::Char('x')));
        assert_eq!(f.get("Name"), "alpha");
        let mut f = Form::new("t", vec![Field::text("A", "")]);
        f.submitting = true;
        f.key(press(KeyCode::Char('x')));
        f.paste("y");
        assert_eq!(f.get("A"), "");
    }

    #[test]
    fn paste_drops_line_breaks_and_controls() {
        let mut f = Form::new("t", vec![Field::text("A", "")]);
        f.paste("a\nb\u{1b}c");
        assert_eq!(f.get("A").replace('\u{FFFD}', ""), "a b".to_owned() + "c");
    }
}
