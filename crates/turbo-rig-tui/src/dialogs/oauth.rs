//! OAuth sign-in dialog: shows the consent URL and takes the redirect URL the browser was sent
//! to, pasted back. The paste buffer is separate from the prompt editor, is never drawn, and is
//! cleared on submit and on cancel, so the callback cannot enter prompt history.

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
        }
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
        match key.code {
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
    let width = 86.min(screen.width);
    let w = usize::from(width.saturating_sub(6));
    let url = dialog.url.expose();
    let mut rows: Vec<(String, bool)> = vec![(
        format!(
            "Sign in to {}. Open this address in a browser:",
            sanitize(&dialog.server.0)
        ),
        false,
    )];
    rows.extend(wrap(&sanitize(url), w).into_iter().map(|r| (r, false)));
    rows.push((String::new(), false));
    rows.push((
        format!(
            "After you approve, the browser is sent to {} and will probably show a connection error. Copy that page's full address and paste it here.",
            dialog.origin
        ),
        false,
    ));
    rows.push((String::new(), false));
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
    let lines: Vec<(String, bool)> = rows
        .into_iter()
        .flat_map(|(r, bad)| {
            if r.is_empty() {
                vec![(r, bad)]
            } else {
                wrap(&r, w).into_iter().map(|l| (l, bad)).collect()
            }
        })
        .collect();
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
