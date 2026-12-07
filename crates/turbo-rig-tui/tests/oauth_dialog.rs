//! The sign-in dialog: opened by an auth event, takes a paste in its own buffer, and sends the
//! callback only as a command.

mod support;
use crossterm::event::{Event, KeyCode};
use support::*;
use turbo_rig_core::{
    FlowId, RuntimeCommand, RuntimeEvent, ServerId,
    auth::{AuthEvent, OAuthError, OAuthErrorKind, PendingSignIn, SensitiveUrl},
};

fn ready(app: &mut turbo_rig_tui::TuiApp) {
    app.auth_event(AuthEvent::SignInReady {
        server: ServerId("alpha".into()),
        pending: PendingSignIn {
            id: FlowId("f1".into()),
            authorization_url: SensitiveUrl::new("https://issuer.example.com/authorize?state=s1"),
            expires_at: std::time::SystemTime::now(),
            redirect_origin_summary: "http://127.0.0.1:47683".into(),
        },
    });
}

const CALLBACK: &str = "http://127.0.0.1:47683/callback?code=secret-code&state=s1";

#[test]
fn paste_goes_to_the_dialog_not_the_prompt_and_submits_as_a_command() {
    let (mut app, _root) = app();
    screen(&mut app, 100, 30);
    ready(&mut app);
    let shown = screen(&mut app, 100, 30);
    assert!(shown.contains("issuer.example.com/authorize"), "{shown}");

    assert!(app.handle(Event::Paste(CALLBACK.into())).is_empty());
    let shown = screen(&mut app, 100, 30);
    assert!(
        !shown.contains("secret-code"),
        "the paste must stay hidden: {shown}"
    );

    let commands = app.handle(key(KeyCode::Enter));
    assert_eq!(
        commands,
        vec![RuntimeCommand::CompleteSignIn {
            server: ServerId("alpha".into()),
            flow: FlowId("f1".into()),
            callback: SensitiveUrl::new(CALLBACK),
        }]
    );
    // Sign-in success closes the dialog; the prompt never received the text.
    app.auth_event(AuthEvent::SignedIn(ServerId("alpha".into())));
    let shown = screen(&mut app, 100, 30);
    assert!(
        !shown.contains("secret-code") && !shown.contains("Sign in to"),
        "{shown}"
    );
}

#[test]
fn escape_cancels_the_flow_and_drops_the_text() {
    let (mut app, _root) = app();
    screen(&mut app, 100, 30);
    ready(&mut app);
    app.handle(Event::Paste(CALLBACK.into()));
    assert_eq!(
        app.handle(key(KeyCode::Esc)),
        vec![RuntimeCommand::CancelSignIn(FlowId("f1".into()))]
    );
    // Typing afterwards reaches the prompt, which holds none of the pasted text.
    let shown = screen(&mut app, 100, 30);
    assert!(!shown.contains("secret-code"));
}

#[test]
fn a_failure_is_shown_and_the_paste_can_be_retried() {
    let (mut app, _root) = app();
    screen(&mut app, 100, 30);
    ready(&mut app);
    app.handle(Event::Paste(CALLBACK.into()));
    app.handle(key(KeyCode::Enter));
    app.auth_event(AuthEvent::Failed {
        server: ServerId("alpha".into()),
        error: OAuthError::new(
            OAuthErrorKind::StateMismatch,
            "the redirect URL belongs to a different sign-in",
        ),
    });
    let shown = screen(&mut app, 100, 30);
    assert!(shown.contains("different sign-in"), "{shown}");
    app.handle(Event::Paste(CALLBACK.into()));
    assert_eq!(app.handle(key(KeyCode::Enter)).len(), 1);
}

#[test]
fn the_mcp_menu_offers_sign_in_for_a_server_that_needs_it() {
    use turbo_rig_core::mcp::{McpState, ServerStatus};
    let (mut app, _root) = app();
    screen(&mut app, 120, 30);
    let alpha = ServerId("alpha".into());
    app.update(RuntimeEvent::McpStatus {
        server: alpha.clone(),
        status: ServerStatus {
            state: McpState::AuthenticationRequired,
            generation: 1,
            error: None,
            tools: 0,
            rejected_tools: 0,
        },
    })
    .unwrap();
    app.handle(alt('c'));
    let shown = screen(&mut app, 120, 30);
    assert!(
        shown.contains("Sign in: alpha") && !shown.contains("Sign out: alpha"),
        "{shown}"
    );
    assert_eq!(
        app.handle(key(KeyCode::Enter)),
        vec![RuntimeCommand::BeginSignIn(alpha)]
    );
}

fn menu_text(app: &mut turbo_rig_tui::TuiApp) -> String {
    app.handle(alt('c'));
    let shown = screen(app, 120, 30);
    app.handle(key(KeyCode::Esc));
    shown
}

fn connected(app: &mut turbo_rig_tui::TuiApp, state: turbo_rig_core::mcp::McpState) {
    app.update(RuntimeEvent::McpStatus {
        server: ServerId("alpha".into()),
        status: turbo_rig_core::mcp::ServerStatus {
            state,
            generation: 1,
            error: None,
            tools: 0,
            rejected_tools: 0,
        },
    })
    .unwrap();
}

/// Red when capability comes only from a failure event: a restart with saved credentials
/// connects without one and must still offer Sign out.
#[test]
fn startup_with_saved_credentials_offers_sign_out() {
    use turbo_rig_core::mcp::McpState;
    let (mut app, _root) = app();
    screen(&mut app, 120, 30);
    app.auth_event(AuthEvent::Capability {
        server: ServerId("alpha".into()),
        signed_in: true,
    });
    connected(&mut app, McpState::Connected);
    let shown = menu_text(&mut app);
    assert!(
        shown.contains("Sign out: alpha") && !shown.contains("Sign in: alpha"),
        "{shown}"
    );
}

/// Red when a disconnected server loses Sign in: sign in, sign out, sign in again, no restart.
#[test]
fn sign_in_then_out_then_in_again_without_restarting() {
    use turbo_rig_core::mcp::McpState;
    let (mut app, _root) = app();
    screen(&mut app, 120, 30);
    let alpha = ServerId("alpha".into());
    app.auth_event(AuthEvent::Capability {
        server: alpha.clone(),
        signed_in: false,
    });
    connected(&mut app, McpState::Disconnected);
    assert!(menu_text(&mut app).contains("Sign in: alpha"));

    app.auth_event(AuthEvent::SignedIn(alpha.clone()));
    connected(&mut app, McpState::Connected);
    let shown = menu_text(&mut app);
    assert!(
        shown.contains("Sign out: alpha") && !shown.contains("Sign in: alpha"),
        "{shown}"
    );

    app.auth_event(AuthEvent::SignedOut(alpha));
    connected(&mut app, McpState::Disconnected);
    let shown = menu_text(&mut app);
    assert!(
        shown.contains("Sign in: alpha") && !shown.contains("Sign out: alpha"),
        "{shown}"
    );
}

const CONSENT: &str = "https://issuer.example.com/authorize?state=s1";
const CONSENT_OSC: &[u8] =
    b"\x1b]52;c;aHR0cHM6Ly9pc3N1ZXIuZXhhbXBsZS5jb20vYXV0aG9yaXplP3N0YXRlPXMx\x07";

/// A clipboard that records what it was given, or refuses.
#[derive(Clone, Default)]
struct FakeClipboard {
    copies: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    refuse: bool,
}

impl turbo_rig_tui::Clipboard for FakeClipboard {
    fn set_text(&mut self, text: &str) -> Result<(), turbo_rig_tui::ClipboardUnavailable> {
        if self.refuse {
            return Err(turbo_rig_tui::ClipboardUnavailable);
        }
        self.copies.lock().unwrap().push(text.to_owned());
        Ok(())
    }
}

fn with_clipboard(clipboard: &FakeClipboard) -> turbo_rig_tui::TuiApp {
    let (app, _root) = app();
    let mut app = app.with_clipboard(Box::new(clipboard.clone()));
    screen(&mut app, 100, 30);
    ready(&mut app);
    app
}

#[test]
fn the_copy_key_is_hinted_and_copies_only_the_consent_address() {
    let clipboard = FakeClipboard::default();
    let mut app = with_clipboard(&clipboard);
    let shown = screen(&mut app, 100, 30);
    assert!(shown.contains("c Copy address"), "{shown}");
    assert!(!shown.contains("Copied"), "no claim before a copy: {shown}");

    assert!(app.handle(key(KeyCode::Char('c'))).is_empty());
    let shown = screen(&mut app, 100, 30);
    assert!(shown.contains("Copied to clipboard."), "{shown}");
    assert!(!shown.contains("OSC 52"), "{shown}");
    assert_eq!(*clipboard.copies.lock().unwrap(), vec![CONSENT.to_owned()]);
    assert_eq!(app.take_terminal_output(), CONSENT_OSC);
    assert!(app.take_terminal_output().is_empty(), "taken once");
}

#[test]
fn without_a_native_clipboard_it_says_only_that_the_terminal_was_asked() {
    let clipboard = FakeClipboard {
        refuse: true,
        ..Default::default()
    };
    let mut app = with_clipboard(&clipboard);
    app.handle(key(KeyCode::Char('c')));
    let shown = screen(&mut app, 100, 30);
    assert!(
        shown.contains("Sent to the terminal clipboard (OSC 52)")
            && shown.contains("may not support it"),
        "{shown}"
    );
    assert!(!shown.contains("Copied to clipboard"), "{shown}");
    assert!(clipboard.copies.lock().unwrap().is_empty());
    assert_eq!(app.take_terminal_output(), CONSENT_OSC);
}

#[test]
fn the_default_app_has_no_clipboard_and_never_claims_one() {
    let (mut app, _root) = app();
    screen(&mut app, 100, 30);
    ready(&mut app);
    app.handle(key(KeyCode::Char('c')));
    assert!(!screen(&mut app, 100, 30).contains("Copied to clipboard"));
}

#[test]
fn the_copy_key_is_typed_text_once_something_is_pasted_and_never_copies_the_paste() {
    let clipboard = FakeClipboard::default();
    let mut app = with_clipboard(&clipboard);
    app.handle(Event::Paste(CALLBACK.into()));
    app.handle(key(KeyCode::Char('c')));
    assert!(clipboard.copies.lock().unwrap().is_empty());
    assert!(app.take_terminal_output().is_empty());
    assert_eq!(
        app.handle(key(KeyCode::Enter)),
        vec![RuntimeCommand::CompleteSignIn {
            server: ServerId("alpha".into()),
            flow: FlowId("f1".into()),
            callback: SensitiveUrl::new(format!("{CALLBACK}c")),
        }]
    );
}

#[test]
fn the_plain_view_shows_the_address_alone_and_esc_returns() {
    let clipboard = FakeClipboard::default();
    let mut app = with_clipboard(&clipboard);
    app.handle(key(KeyCode::Char('v')));
    let shown = screen(&mut app, 100, 30);
    let row = shown
        .lines()
        .find(|l| l.contains("issuer.example.com"))
        .unwrap();
    assert_eq!(row.trim_end(), CONSENT, "no border or indent: {shown}");
    assert!(!shown.contains("Sign in"), "{shown}");

    // Esc only leaves the view; the sign-in is still pending.
    assert!(app.handle(key(KeyCode::Esc)).is_empty());
    let shown = screen(&mut app, 100, 30);
    assert!(
        shown.contains("Sign in") && shown.contains("c Copy address"),
        "{shown}"
    );
    assert_eq!(
        app.handle(key(KeyCode::Esc)),
        vec![RuntimeCommand::CancelSignIn(FlowId("f1".into()))]
    );
}

#[test]
fn a_long_address_in_the_plain_view_wraps_only_at_the_screen_edge() {
    let long = format!(
        "https://issuer.example.com/authorize?state={}",
        "a".repeat(120)
    );
    let clipboard = FakeClipboard::default();
    let (app, _root) = app();
    let mut app = app.with_clipboard(Box::new(clipboard));
    screen(&mut app, 60, 30);
    app.auth_event(AuthEvent::SignInReady {
        server: ServerId("alpha".into()),
        pending: PendingSignIn {
            id: FlowId("f1".into()),
            authorization_url: SensitiveUrl::new(&long),
            expires_at: std::time::SystemTime::now(),
            redirect_origin_summary: "http://127.0.0.1:47683".into(),
        },
    });
    app.handle(key(KeyCode::Char('v')));
    let shown = screen(&mut app, 60, 30);
    let joined: String = shown
        .lines()
        .skip_while(|l| !l.starts_with("Address:"))
        .skip(1)
        .take(4)
        .map(str::trim_end)
        .collect();
    assert_eq!(joined, long, "{shown}");
}

#[test]
fn an_address_taller_than_the_screen_is_fully_reachable_by_scrolling() {
    // 60x20 holds well under 1,000 address characters at once; this needs many screens.
    let long: String = (0..2000)
        .map(|i| char::from(b'a' + u8::try_from(i % 26).unwrap()))
        .collect();
    let long = format!("https://issuer.example.com/authorize?state={long}ENDMARK7Q");
    let (app, _root) = app();
    let mut app = app;
    screen(&mut app, 60, 20);
    app.auth_event(AuthEvent::SignInReady {
        server: ServerId("alpha".into()),
        pending: PendingSignIn {
            id: FlowId("f1".into()),
            authorization_url: SensitiveUrl::new(&long),
            expires_at: std::time::SystemTime::now(),
            redirect_origin_summary: "http://127.0.0.1:47683".into(),
        },
    });
    app.handle(key(KeyCode::Char('v')));
    let first = screen(&mut app, 60, 20);
    assert!(
        first.contains("lines 1-") && first.contains("scroll for the rest"),
        "{first}"
    );
    assert!(
        !first.contains(&long[long.len() - 20..]),
        "the tail is off screen at first"
    );

    // Collect the address rows page by page; the union is the whole address, in order.
    let rows = |shown: &str| -> Vec<String> {
        shown
            .lines()
            .skip_while(|l| !l.starts_with("Address:"))
            .skip(1)
            .map(|l| l.trim_end().to_owned())
            .filter(|l| !l.is_empty())
            .collect()
    };
    let mut got = String::new();
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..40 {
        let shown = screen(&mut app, 60, 20);
        let status = shown
            .lines()
            .find(|l| l.starts_with("Address:"))
            .unwrap()
            .to_owned();
        if seen.insert(status) {
            // Each new page: take only rows not shown by the previous page via full-address check below.
            got = format!("{got}\n{}", rows(&shown).join(""));
        }
        app.handle(key(KeyCode::PageDown));
    }
    let end = screen(&mut app, 60, 20);
    assert!(
        rows(&end).join("").ends_with("ENDMARK7Q") && end.contains("that is the end"),
        "the end is reachable: {end}"
    );
    // Every 60-character slice of the address appears on some page.
    for chunk in long.as_bytes().chunks(60) {
        let chunk = std::str::from_utf8(chunk).unwrap();
        assert!(got.contains(chunk), "missing {chunk}");
    }
    // Other keys do not leave the view; Esc does, without cancelling.
    app.handle(key(KeyCode::Char('x')));
    assert!(screen(&mut app, 60, 20).contains("Address:"));
    assert!(app.handle(key(KeyCode::Esc)).is_empty());
    assert!(screen(&mut app, 60, 20).contains("Sign in"));
}

fn long_dialog(len: usize, refuse: bool) -> (turbo_rig_tui::TuiApp, String) {
    let tail = "x".repeat(len);
    let url = format!("https://issuer.example.com/authorize?state={tail}ENDMARK7Q");
    let (app, _root) = app();
    let clipboard = FakeClipboard {
        refuse,
        ..Default::default()
    };
    let mut app = app.with_clipboard(Box::new(clipboard));
    screen(&mut app, 60, 20);
    app.auth_event(AuthEvent::SignInReady {
        server: ServerId("alpha".into()),
        pending: PendingSignIn {
            id: FlowId("f1".into()),
            authorization_url: SensitiveUrl::new(&url),
            expires_at: std::time::SystemTime::now(),
            redirect_origin_summary: "http://127.0.0.1:47683".into(),
        },
    });
    (app, url)
}

/// Every control, status and error row stays visible however long the address is; the address
/// is elided visibly, never silently.
#[test]
fn a_long_address_never_pushes_the_controls_off_a_60x20_dialog() {
    for len in [260, 2000] {
        // Idle.
        let (mut app, url) = long_dialog(len, true);
        let shown = screen(&mut app, 60, 20);
        for want in [
            "Sign in to alpha",
            "c Copy address",
            "Pasted: 0",
            "Esc cancels",
        ] {
            assert!(shown.contains(want), "{len} idle: {want} missing:\n{shown}");
        }
        let complete = shown.replace(['\n', ' ', '║'], "").contains("ENDMARK7Q");
        assert!(
            complete || shown.contains("(v shows all, c copies it)"),
            "{len}: cut without a marker:\n{shown}"
        );
        if len == 2000 {
            assert!(!complete, "{shown}");
        }

        // After a copy that only reached the terminal.
        app.handle(key(KeyCode::Char('c')));
        let shown = screen(&mut app, 60, 20);
        for want in ["Sent to the terminal", "OSC 52", "Pasted: 0", "Esc cancels"] {
            assert!(shown.contains(want), "{len} sent: {want} missing:\n{shown}");
        }

        // A pending submit, then a rejection.
        app.handle(Event::Paste(CALLBACK.into()));
        assert_eq!(app.handle(key(KeyCode::Enter)).len(), 1);
        let shown = screen(&mut app, 60, 20);
        assert!(shown.contains("Signing in..."), "{len} submit:\n{shown}");
        app.auth_event(AuthEvent::Failed {
            server: ServerId("alpha".into()),
            error: OAuthError::new(
                OAuthErrorKind::StateMismatch,
                "the redirect URL belongs to a different sign-in",
            ),
        });
        let shown = screen(&mut app, 60, 20);
        for want in ["Problem:", "different", "Pasted: 0", "Esc cancels"] {
            assert!(
                shown.contains(want),
                "{len} error: {want} missing:\n{shown}"
            );
        }
        // The full address is still one key away.
        app.handle(key(KeyCode::Char('v')));
        let shown = screen(&mut app, 60, 20);
        assert!(shown.contains("Address:"), "{shown}");
        assert!(url.len() > 200);
    }
}
