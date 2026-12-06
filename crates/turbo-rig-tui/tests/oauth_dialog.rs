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
