//! OAuth sign-in dialog: shows the consent URL and takes the redirect URL the browser was sent
//! to, pasted back. The paste buffer is separate from the prompt editor, is never drawn, and is
//! cleared on submit and on cancel, so the callback cannot enter prompt history.

use std::cell::Cell;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{Frame, layout::Rect};
use ratatui_turbovision::{Surface, Theme, Window, centered, ega, text};
use secrecy::{ExposeSecret, SecretString};
use turbo_rig_core::{
    FlowId, ServerId,
    auth::{PendingSignIn, SensitiveUrl},
};

use crate::text::{sanitize, wrap};

/// A longer paste is not a redirect URL; refusing it bounds memory.
const MAX_PASTE: usize = 8 * 1024;

/// What the dialog asks the application to do.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    None,
    /// Send the pasted URL to the runtime.
    Submit(SensitiveUrl),
    /// Close and drop the pending sign-in.
    Cancel,
    /// Copy this consent address (and only it) to the clipboard.
    Copy(String),
}

/// What the last copy attempt can honestly claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CopyStatus {
    /// The native clipboard accepted the address.
    Copied,
    /// Only the terminal was asked (OSC 52); whether it copied is not observable.
    Sent,
    /// Nothing could be sent.
    Failed,
}

/// Dialog state for one pending sign-in.
pub struct OAuthDialog {
    pub server: ServerId,
    pub flow: FlowId,
    url: SensitiveUrl,
    origin: String,
    pasted: SecretString,
    pub submitting: bool,
    pub error: Option<String>,
    copy: Option<CopyStatus>,
    /// The address alone, unwrapped and borderless, for a terminal selection.
    plain: bool,
    /// First address row shown in the plain view; render clamps it and records the limits.
    plain_top: usize,
    plain_max: Cell<usize>,
    plain_page: Cell<usize>,
}

impl OAuthDialog {
    #[must_use]
    pub fn new(server: ServerId, pending: PendingSignIn) -> Self {
        Self {
            server,
            flow: pending.id,
            url: pending.authorization_url,
            origin: sanitize(&pending.redirect_origin_summary),
            pasted: SecretString::from(String::new()),
            submitting: false,
            error: None,
            copy: None,
            plain: false,
            plain_top: 0,
            plain_max: Cell::new(0),
            plain_page: Cell::new(1),
        }
    }

    /// Record a copy attempt: `native` is true only when the system clipboard took the text,
    /// `sent` when the OSC 52 sequence was handed to the terminal.
    pub fn copied(&mut self, native: bool, sent: bool) {
        self.copy = Some(if native {
            CopyStatus::Copied
        } else if sent {
            CopyStatus::Sent
        } else {
            CopyStatus::Failed
        });
    }

    /// Number of characters currently in the paste buffer (the text itself is never shown).
    #[must_use]
    pub fn pasted_len(&self) -> usize {
        self.pasted.expose_secret().chars().count()
    }

    fn set(&mut self, text: String) {
        self.pasted = SecretString::from(text);
    }

    /// Add pasted text. Line breaks and spaces from terminal wrapping are dropped.
    pub fn paste(&mut self, text: &str) {
        if self.submitting {
            return;
        }
        let mut buffer = self.pasted.expose_secret().to_owned();
        buffer.extend(
            text.chars()
                .filter(|c| !c.is_whitespace() && !c.is_control()),
        );
        if buffer.len() <= MAX_PASTE {
            self.set(buffer);
            self.error = None;
        } else {
            self.error = Some("That is too long to be a redirect URL.".into());
        }
    }

    pub fn key(&mut self, key: KeyEvent) -> Outcome {
        if key.kind == KeyEventKind::Release {
            return Outcome::None;
        }
        if self.plain {
            // Esc or q leaves the plain view (Esc does not cancel sign-in); arrows scroll it.
            let (max, page) = (self.plain_max.get(), self.plain_page.get().max(1));
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => self.plain = false,
                KeyCode::Up => self.plain_top = self.plain_top.saturating_sub(1),
                KeyCode::Down => self.plain_top = (self.plain_top + 1).min(max),
                KeyCode::PageUp => self.plain_top = self.plain_top.saturating_sub(page),
                KeyCode::PageDown => self.plain_top = (self.plain_top + page).min(max),
                KeyCode::Home => self.plain_top = 0,
                KeyCode::End => self.plain_top = max,
                _ => {}
            }
            return Outcome::None;
        }
        let idle = !self.submitting && self.pasted_len() == 0;
        match key.code {
            KeyCode::Char('c') if idle && key.modifiers.is_empty() => {
                Outcome::Copy(self.url.expose().to_owned())
            }
            KeyCode::Char('v') if idle && key.modifiers.is_empty() => {
                self.plain = true;
                self.plain_top = 0;
                Outcome::None
            }
            KeyCode::Esc => {
                self.set(String::new());
                Outcome::Cancel
            }
            KeyCode::Enter if !self.submitting && self.pasted_len() > 0 => {
                let url = SensitiveUrl::new(self.pasted.expose_secret());
                self.set(String::new());
                self.submitting = true;
                self.error = None;
                Outcome::Submit(url)
            }
            KeyCode::Backspace if !self.submitting => {
                let mut buffer = self.pasted.expose_secret().to_owned();
                buffer.pop();
                self.set(buffer);
                Outcome::None
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.set(String::new());
                Outcome::None
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.paste(&c.to_string());
                Outcome::None
            }
            _ => Outcome::None,
        }
    }

    /// A rejected paste: show the fixed reason and accept a new one.
    pub fn failed(&mut self, message: &str) {
        self.submitting = false;
        self.error = Some(sanitize(message));
    }
}

pub fn render(
    frame: &mut Frame,
    theme: Theme,
    hits: &mut ratatui_turbovision::HitMap<crate::app::Target>,
    dialog: &OAuthDialog,
) {
    let screen = frame.area();
    hits.block(screen);
    if dialog.plain {
        render_plain(frame, theme, dialog);
        return;
    }
    let width = 86.min(screen.width);
    let w = usize::from(width.saturating_sub(6));
    let url = dialog.url.expose();
    // The controls, status, paste count, progress and error are laid out first and always
    // shown; the address gets the rows that remain and is elided visibly when it does not fit.
    let budget = usize::from(screen.height.saturating_sub(4));
    let head = wrap(
        &format!(
            "Sign in to {}. Open this address in a browser:",
            sanitize(&dialog.server.0)
        ),
        w,
    );
    let address = wrap(&sanitize(url), w);
    let tail = |spacious: bool| -> Vec<(String, bool)> {
        let gap = |rows: &mut Vec<(String, bool)>| {
            if spacious {
                rows.push((String::new(), false));
            }
        };
        let mut rows = vec![(String::new(), false)];
        rows.push(("c Copy address   v Select by hand".to_owned(), false));
        match dialog.copy {
            Some(CopyStatus::Copied) => rows.push(("Copied to clipboard.".to_owned(), false)),
            Some(CopyStatus::Sent) => rows.push((
                "Sent to the terminal clipboard (OSC 52); if nothing was copied, your terminal may not support it. Press v to select it by hand.".to_owned(),
                false,
            )),
            Some(CopyStatus::Failed) => rows.push((
                "Could not copy the address. Press v to select it by hand.".to_owned(),
                true,
            )),
            None => {}
        }
        gap(&mut rows);
        rows.push((
            format!(
                "After you approve, the browser is sent to {} and will probably show a connection error. Copy that page's full address and paste it here.",
                dialog.origin
            ),
            false,
        ));
        gap(&mut rows);
        rows.push((
            if dialog.submitting {
                "Signing in...".to_owned()
            } else {
                format!(
                    "Pasted: {} characters (hidden). Enter submits, Ctrl-U clears, Esc cancels.",
                    dialog.pasted_len()
                )
            },
            false,
        ));
        if let Some(error) = &dialog.error {
            rows.push((format!("Problem: {error}"), true));
        }
        rows.into_iter()
            .flat_map(|(r, bad)| {
                if r.is_empty() {
                    vec![(r, bad)]
                } else {
                    wrap(&r, w).into_iter().map(|l| (l, bad)).collect()
                }
            })
            .collect()
    };
    let mut tail_rows = tail(true);
    if head.len() + tail_rows.len() + 3 > budget {
        tail_rows = tail(false);
    }
    let room = budget.saturating_sub(head.len() + tail_rows.len());
    let mut lines: Vec<(String, bool)> = head.into_iter().map(|l| (l, false)).collect();
    if address.len() <= room {
        lines.extend(address.into_iter().map(|l| (l, false)));
    } else if room > 0 {
        lines.extend(address.into_iter().take(room - 1).map(|l| (l, false)));
        lines.push(("... (v shows all, c copies it)".to_owned(), false));
    }
    lines.extend(tail_rows);
    let height = u16::try_from(lines.len() + 4)
        .unwrap_or(screen.height)
        .min(screen.height);
    let area = centered(screen, width, height);
    let win = Window::new("Sign in", Surface::Dialog, theme);
    frame.render_widget(win, area);
    hits.block(area);
    let inner = win.inner(area);
    for (y, (line, bad)) in (inner.y..).zip(lines.iter()) {
        if y >= inner.bottom() {
            break;
        }
        let style = if *bad {
            theme.dialog.fg(ega::RED)
        } else {
            theme.dialog
        };
        text(
            Rect::new(inner.x + 1, y, inner.width.saturating_sub(2), 1),
            frame.buffer_mut(),
            line,
            style,
        );
    }
}

/// The address alone on a cleared screen: no border, no indent, wrapped only at the screen
/// edge, so a Shift+drag selection takes it without frame characters. An address taller than
/// the screen scrolls; the header always says which rows are shown, so it is never cut silently.
fn render_plain(frame: &mut Frame, theme: Theme, dialog: &OAuthDialog) {
    let screen = frame.area();
    frame.render_widget(ratatui::widgets::Clear, screen);
    frame.buffer_mut().set_style(screen, theme.dialog);
    let width = usize::from(screen.width);
    let rows = wrap(&sanitize(dialog.url.expose()), width);
    let help = "Shift+drag selects. Up/Down/PgUp/PgDn scroll. Esc or q returns.";
    let n = rows.len();
    let worst = format!("Address: lines {n}-{n} of {n}; scroll for the rest.");
    let header_rows = wrap(help, width).len() + wrap(&worst, width).len();
    let capacity = usize::from(screen.height)
        .saturating_sub(header_rows)
        .max(1);
    let max = rows.len().saturating_sub(capacity);
    dialog.plain_max.set(max);
    dialog.plain_page.set(capacity);
    let top = dialog.plain_top.min(max);
    let shown = &rows[top..(top + capacity).min(rows.len())];
    let status = if rows.len() <= capacity {
        format!("Address: all {} lines shown.", rows.len())
    } else {
        format!(
            "Address: lines {}-{} of {}; {}.",
            top + 1,
            top + shown.len(),
            rows.len(),
            if top + shown.len() == rows.len() {
                "that is the end"
            } else {
                "scroll for the rest"
            }
        )
    };
    let mut lines = wrap(help, width);
    lines.extend(wrap(&status, width));
    lines.truncate(header_rows);
    lines.resize(header_rows, String::new());
    lines.extend(shown.iter().cloned());
    for (y, line) in (screen.y..).zip(lines.iter().take(usize::from(screen.height))) {
        text(
            Rect::new(screen.x, y, screen.width, 1),
            frame.buffer_mut(),
            line,
            theme.dialog,
        );
    }
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use super::*;

    fn dialog() -> OAuthDialog {
        OAuthDialog::new(
            ServerId("alpha".into()),
            PendingSignIn {
                id: FlowId("f1".into()),
                authorization_url: SensitiveUrl::new("https://issuer.example.com/authorize?x=1"),
                expires_at: SystemTime::now(),
                redirect_origin_summary: "http://127.0.0.1:47683".into(),
            },
        )
    }

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn paste_is_joined_submitted_once_and_cleared() {
        let mut d = dialog();
        d.paste("http://127.0.0.1:47683/callback?code=abc\n&state=xyz");
        assert_eq!(
            d.pasted_len(),
            "http://127.0.0.1:47683/callback?code=abc&state=xyz".len()
        );
        let Outcome::Submit(url) = d.key(press(KeyCode::Enter)) else {
            panic!("expected submit")
        };
        assert_eq!(
            url.expose(),
            "http://127.0.0.1:47683/callback?code=abc&state=xyz"
        );
        assert_eq!(d.pasted_len(), 0, "the buffer is cleared on submit");
        assert_eq!(
            d.key(press(KeyCode::Enter)),
            Outcome::None,
            "nothing left to submit twice"
        );
    }

    #[test]
    fn cancel_clears_the_buffer() {
        let mut d = dialog();
        d.paste("http://127.0.0.1:47683/callback?code=abc");
        assert_eq!(d.key(press(KeyCode::Esc)), Outcome::Cancel);
        assert_eq!(d.pasted_len(), 0);
    }

    #[test]
    fn a_failure_reopens_input() {
        let mut d = dialog();
        d.paste("x");
        let _ = d.key(press(KeyCode::Enter));
        assert!(d.submitting);
        d.failed("the redirect URL belongs to a different sign-in");
        assert!(!d.submitting && d.error.is_some());
    }
}
