//! The MCP manager: add, edit, enable or disable, delete, connect and sign in or out, with
//! saves that are reported only after the runtime answers.
mod support;

use crossterm::event::{Event, KeyCode};
use support::*;
use turbo_rig_core::{
    RuntimeCommand, RuntimeEvent, Scope, ServerId, SettingsAction, SettingsError,
    auth::AuthEvent,
    config::{McpServer, SettingsPatch},
    mcp::{McpState, ServerStatus},
};
use turbo_rig_tui::TuiApp;

const FILES: &str = r#"{"mcpServers":{
  "files":{"transport":"stdio","command":"mcp-files","args":["--root","/tmp/x"],"enabled":true},
  "docs":{"transport":"http","url":"https://example.com/mcp","auth":"oauth","client_id":"abc","scopes":["read"]}
}}"#;

fn app_with_servers() -> TuiApp {
    TuiApp::new(snapshot_full(CONFIG, &[("mcp.json", FILES)], &[]))
}

fn open(app: &mut TuiApp) -> String {
    screen(app, 120, 30);
    app.handle(key(KeyCode::F(3)));
    screen(app, 120, 30)
}

fn sid(s: &str) -> ServerId {
    ServerId(s.into())
}

fn patch_of(cmds: &[RuntimeCommand]) -> (Scope, SettingsPatch, u64) {
    match cmds {
        [
            RuntimeCommand::SaveSettings {
                scope,
                patch,
                expected_generation,
            },
        ] => (*scope, patch.clone(), *expected_generation),
        other => panic!("expected one SaveSettings, got {other:?}"),
    }
}

fn status(state: McpState) -> ServerStatus {
    ServerStatus {
        state,
        generation: 1,
        error: None,
        tools: 0,
        rejected_tools: 0,
    }
}

#[test]
fn f3_and_the_menu_open_the_manager_and_list_servers_with_state() {
    let mut app = app_with_servers();
    app.update(RuntimeEvent::McpStatus {
        server: sid("files"),
        status: status(McpState::Connected),
    })
    .unwrap();
    app.update(RuntimeEvent::McpStatus {
        server: sid("docs"),
        status: status(McpState::Failed),
    })
    .unwrap();
    let s = open(&mut app);
    assert!(s.contains("MCP servers"), "{s}");
    assert!(s.contains("files") && s.contains("[connected]"), "{s}");
    assert!(s.contains("docs") && s.contains("FAILED"), "{s}");
    app.handle(key(KeyCode::Esc));
    assert!(!screen(&mut app, 120, 30).contains("MCP servers"));
    // The MCP menu entry opens the same dialog.
    app.handle(alt('c'));
    let s = screen(&mut app, 120, 30);
    assert!(s.contains("Manage servers"), "{s}");
    app.handle(ch('m'));
    assert!(screen(&mut app, 120, 30).contains("MCP servers"));
}

#[test]
fn adding_a_server_validates_then_saves_and_shows_success_only_after_the_runtime_says_so() {
    let mut app = app_with_servers();
    open(&mut app);
    app.handle(ch('a'));
    // Name, then Tab past the (stdio) transport to the command.
    type_str(&mut app, "git");
    app.handle(key(KeyCode::Tab));
    app.handle(key(KeyCode::Tab));
    type_str(&mut app, "mcp-git");
    let cmds = app.handle(key(KeyCode::Enter));
    let (scope, patch, generation) = patch_of(&cmds);
    assert_eq!((scope, generation), (Scope::Global, 0));
    assert_eq!(
        patch.servers.get(&sid("git")),
        Some(&McpServer::Stdio {
            command: "mcp-git".into(),
            args: vec![],
            enabled: true,
            auth: None,
            credential: None,
        })
    );
    // Not shown as saved yet: the list has no such server and says "Saving".
    let s = screen(&mut app, 120, 30);
    assert!(s.contains("Saving..."), "{s}");
    assert!(!s.contains("Saved to"), "{s}");
    // The runtime refuses: the edits stay, the reason is shown, nothing claims success.
    app.update(RuntimeEvent::SettingsResult {
        action: SettingsAction::Save(Scope::Global),
        outcome: Err(SettingsError::Conflict),
    })
    .unwrap();
    let s = screen(&mut app, 120, 30);
    assert!(
        s.contains("Not saved:") && s.contains("changed on disk"),
        "{s}"
    );
    assert!(!s.contains("Saved to"), "{s}");
    assert!(s.contains("mcp-git"), "edits kept:\n{s}");
    // A retry that succeeds returns to the list and reports it.
    let cmds = app.handle(key(KeyCode::Enter));
    assert_eq!(cmds.len(), 1);
    app.update(RuntimeEvent::SettingsResult {
        action: SettingsAction::Save(Scope::Global),
        outcome: Ok(0),
    })
    .unwrap();
    let s = screen(&mut app, 120, 30);
    assert!(s.contains("Saved to Global."), "{s}");
}

#[test]
fn invalid_entries_are_refused_before_anything_is_sent() {
    let mut app = app_with_servers();
    open(&mut app);
    // Bad name.
    app.handle(ch('a'));
    type_str(&mut app, "a__b");
    app.handle(key(KeyCode::Tab));
    app.handle(key(KeyCode::Tab));
    type_str(&mut app, "cmd");
    assert!(app.handle(key(KeyCode::Enter)).is_empty());
    assert!(screen(&mut app, 120, 30).contains("Name:"));
    // A pasted secret in the credential field is refused and wiped from the screen.
    app.handle(key(KeyCode::Esc));
    let mut app = app_with_servers();
    open(&mut app);
    app.handle(ch('a'));
    type_str(&mut app, "ok");
    app.handle(key(KeyCode::Tab));
    app.handle(key(KeyCode::Tab));
    type_str(&mut app, "cmd");
    for _ in 0..3 {
        app.handle(key(KeyCode::Tab));
    }
    app.handle(Event::Paste("sk-live-abc123".into()));
    assert!(app.handle(key(KeyCode::Enter)).is_empty());
    let s = screen(&mut app, 120, 30);
    assert!(s.contains("NAME of an environment variable"), "{s}");
    assert!(
        !s.contains("sk-live"),
        "the secret-shaped text must leave the screen:\n{s}"
    );
    // A valid variable name is accepted (bearer needs one).
    type_str(&mut app, "GIT_TOKEN");
    let cmds = app.handle(key(KeyCode::Enter));
    let (_, patch, _) = patch_of(&cmds);
    assert!(matches!(
        patch.servers.get(&sid("ok")),
        Some(McpServer::Stdio { credential: Some(c), .. }) if c == "GIT_TOKEN"
    ));
}

#[test]
fn edit_keeps_unedited_oauth_settings_and_toggle_flips_enabled() {
    let mut app = app_with_servers();
    open(&mut app);
    // `docs` sorts first.
    app.handle(ch('e'));
    let s = screen(&mut app, 120, 30);
    assert!(s.contains("Edit server") || s.contains("MCP server"), "{s}");
    assert!(
        s.contains("(fixed)"),
        "name and transport cannot change:\n{s}"
    );
    type_str(&mut app, "x");
    // Focus starts on the first editable field: the URL.
    let cmds = app.handle(key(KeyCode::Enter));
    let (scope, patch, _) = patch_of(&cmds);
    assert_eq!(scope, Scope::Global);
    match patch.servers.get(&sid("docs")) {
        Some(McpServer::Http {
            url,
            client_id,
            scopes,
            auth,
            ..
        }) => {
            assert_eq!(url, "https://example.com/mcpx");
            assert_eq!(client_id.as_deref(), Some("abc"));
            assert_eq!(scopes, &vec!["read".to_string()]);
            assert_eq!(auth.as_deref(), Some("oauth"));
        }
        other => panic!("{other:?}"),
    }
    app.update(RuntimeEvent::SettingsResult {
        action: SettingsAction::Save(Scope::Global),
        outcome: Ok(0),
    })
    .unwrap();
    // Toggle `docs` (still first).
    let cmds = app.handle(ch('t'));
    let (_, patch, _) = patch_of(&cmds);
    assert!(matches!(
        patch.servers.get(&sid("docs")),
        Some(McpServer::Http { enabled: false, .. })
    ));
}

#[test]
fn delete_asks_first_then_disconnects_and_removes() {
    let mut app = app_with_servers();
    open(&mut app);
    app.handle(key(KeyCode::Down)); // files
    assert!(app.handle(ch('x')).is_empty());
    let s = screen(&mut app, 120, 30);
    assert!(
        s.contains("Delete files") || s.contains("Delete MCP server"),
        "{s}"
    );
    // Any other key keeps it.
    assert!(app.handle(ch('n')).is_empty());
    assert!(screen(&mut app, 120, 30).contains("MCP servers"));
    app.handle(ch('x'));
    let cmds = app.handle(ch('y'));
    assert_eq!(cmds.len(), 2, "{cmds:?}");
    assert_eq!(cmds[0], RuntimeCommand::DisconnectMcp(sid("files")));
    match &cmds[1] {
        RuntimeCommand::SaveSettings { patch, .. } => {
            assert!(patch.removed_servers.contains(&sid("files")));
            assert!(patch.servers.is_empty());
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn connect_disconnect_and_reconnect_are_commands_for_the_selected_server() {
    let mut app = app_with_servers();
    open(&mut app);
    app.handle(key(KeyCode::Down));
    assert_eq!(
        app.handle(ch('c')),
        vec![RuntimeCommand::ConnectMcp(sid("files"))]
    );
    assert_eq!(
        app.handle(ch('d')),
        vec![RuntimeCommand::DisconnectMcp(sid("files"))]
    );
    assert_eq!(
        app.handle(ch('r')),
        vec![
            RuntimeCommand::DisconnectMcp(sid("files")),
            RuntimeCommand::ConnectMcp(sid("files")),
        ]
    );
}

#[test]
fn sign_in_and_out_reuse_the_existing_commands_and_only_when_applicable() {
    let mut app = app_with_servers();
    // `files` is not an OAuth server.
    app.auth_event(AuthEvent::Capability {
        server: sid("docs"),
        signed_in: false,
    });
    open(&mut app);
    app.handle(key(KeyCode::Down));
    assert!(app.handle(ch('i')).is_empty(), "files has no sign-in");
    app.handle(key(KeyCode::Up));
    assert!(
        app.handle(ch('o')).is_empty(),
        "not signed in: nothing to sign out of"
    );
    assert_eq!(
        app.handle(ch('i')),
        vec![RuntimeCommand::BeginSignIn(sid("docs"))]
    );
    app.auth_event(AuthEvent::Capability {
        server: sid("docs"),
        signed_in: true,
    });
    assert_eq!(
        app.handle(ch('o')),
        vec![RuntimeCommand::SignOut(sid("docs"))]
    );
}

#[test]
fn a_second_change_waits_for_the_first_to_be_answered() {
    let mut app = app_with_servers();
    open(&mut app);
    assert_eq!(patch_of(&app.handle(ch('t'))).0, Scope::Global);
    // Still waiting: further saves are not sent, and the dialog says so.
    assert!(app.handle(ch('t')).is_empty());
    assert!(screen(&mut app, 120, 30).contains("Saving..."));
    app.update(RuntimeEvent::SettingsResult {
        action: SettingsAction::Save(Scope::Global),
        outcome: Err(SettingsError::Busy),
    })
    .unwrap();
    let s = screen(&mut app, 120, 30);
    assert!(s.contains("Not saved:") && s.contains("turn"), "{s}");
    assert_eq!(app.handle(ch('t')).len(), 1);
}

#[test]
fn the_manager_ignores_input_while_hidden_below_the_minimum_size() {
    let mut app = app_with_servers();
    open(&mut app);
    app.handle(Event::Resize(50, 15));
    assert!(app.handle(ch('t')).is_empty());
    assert!(app.handle(ch('c')).is_empty());
    app.handle(Event::Resize(120, 30));
    assert!(screen(&mut app, 120, 30).contains("MCP servers"));
}

#[test]
fn an_authentication_failure_after_sign_in_is_shown_as_needing_sign_in() {
    let mut app = app_with_servers();
    app.auth_event(AuthEvent::Capability {
        server: sid("docs"),
        signed_in: true,
    });
    app.update(RuntimeEvent::McpStatus {
        server: sid("docs"),
        status: status(McpState::AuthenticationRequired),
    })
    .unwrap();
    let s = open(&mut app);
    assert!(s.contains("needs sign-in"), "{s}");
    // Rejected credentials offer sign-in again.
    assert_eq!(
        app.handle(ch('i')),
        vec![RuntimeCommand::BeginSignIn(sid("docs"))]
    );
}

#[test]
fn an_untouched_edit_preserves_stdio_arguments_exactly() {
    let files = r#"{"mcpServers":{"spaced":{"transport":"stdio","command":"mcp-files","args":["--root","/tmp/my project",""],"enabled":true}}}"#;
    let mut app = TuiApp::new(snapshot_full(CONFIG, &[("mcp.json", files)], &[]));
    open(&mut app);
    app.handle(ch('e'));
    // Nothing is edited: whitespace-bearing and empty arguments come back unchanged.
    let cmds = app.handle(key(KeyCode::Enter));
    let (_, patch, _) = patch_of(&cmds);
    match patch.servers.get(&sid("spaced")) {
        Some(McpServer::Stdio { args, .. }) => assert_eq!(
            args,
            &vec![
                "--root".to_string(),
                "/tmp/my project".to_string(),
                String::new()
            ]
        ),
        other => panic!("{other:?}"),
    }
    app.update(RuntimeEvent::SettingsResult {
        action: SettingsAction::Save(Scope::Global),
        outcome: Ok(1),
    })
    .unwrap();
    // A list that is not valid JSON strings is refused and nothing is sent.
    app.handle(ch('e'));
    app.handle(key(KeyCode::Tab));
    app.handle(ctrl('u'));
    type_str(&mut app, "--root /tmp/x");
    assert!(app.handle(key(KeyCode::Enter)).is_empty());
    assert!(screen(&mut app, 120, 30).contains("JSON list of strings"));
}
