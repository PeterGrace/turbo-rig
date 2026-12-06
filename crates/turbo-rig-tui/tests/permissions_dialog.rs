//! Permissions: the mode, saved grants with breadth warnings and revocation, leaving
//! dangerous mode, the project trust preview, and Auto's reason in the approval prompt.
mod support;

use crossterm::event::{Event, KeyCode};
use support::*;
use turbo_rig_core::{
    CallId, ProviderName, RevokeTarget, RuntimeCommand, RuntimeEvent, Scope, SettingsAction,
    SettingsError,
    approval::{ApprovalMode, AutoProvenance, Decision, DecisionRecord},
    config::EnvOverrides,
};
use turbo_rig_tui::TuiApp;

const PERMS: &str = r#"
dangerous = false
[[grants]]
source_kind = "builtin"
source_id = "builtin"
tool = "shell"
source_fingerprint = "f1"
schema_fingerprint = "s1"
[[grants]]
source_kind = "mcp"
source_id = "files"
source_fingerprint = "f2"
[[grants]]
source_kind = "mcp"
source_id = "docs"
tool = "search"
source_fingerprint = "f3"
schema_fingerprint = "s3"
"#;

fn with_grants() -> TuiApp {
    TuiApp::new(snapshot_full(CONFIG, &[("permissions.toml", PERMS)], &[]))
}

fn open(app: &mut TuiApp) -> String {
    screen(app, 120, 30);
    app.handle(key(KeyCode::F(4)));
    screen(app, 120, 30)
}

fn result(app: &mut TuiApp, action: SettingsAction, outcome: Result<u64, SettingsError>) {
    app.update(RuntimeEvent::SettingsResult { action, outcome })
        .unwrap();
}

#[test]
fn f4_lists_grants_and_warns_about_broad_ones() {
    let mut app = with_grants();
    let s = open(&mut app);
    assert!(
        s.contains("Permissions") && s.contains("Saved grants (3)"),
        "{s}"
    );
    assert!(
        s.contains("builtin:builtin / shell") && s.contains("WIDE: runs any shell command"),
        "{s}"
    );
    assert!(
        s.contains("mcp:files / (whole source)") && s.contains("every tool of this source"),
        "{s}"
    );
    // A narrow tool grant carries no warning.
    let line = s.lines().find(|l| l.contains("docs / search")).unwrap();
    assert!(!line.contains("WIDE"), "{line}");
    // The Settings menu opens the same dialog.
    app.handle(key(KeyCode::Esc));
    app.handle(alt('t'));
    app.handle(ch('p'));
    assert!(screen(&mut app, 120, 30).contains("Saved grants"));
}

#[test]
fn revoking_asks_first_and_reports_only_the_runtime_outcome() {
    let mut app = with_grants();
    open(&mut app);
    app.handle(key(KeyCode::Down)); // first grant (row 0 is the mode)
    assert!(app.handle(ch('x')).is_empty());
    let s = screen(&mut app, 120, 30);
    assert!(s.contains("Revoke builtin:builtin / shell?"), "{s}");
    // Declining sends nothing.
    assert!(app.handle(ch('n')).is_empty());
    app.handle(ch('x'));
    let cmds = app.handle(ch('y'));
    match cmds.as_slice() {
        [
            RuntimeCommand::RevokeGrant {
                target: RevokeTarget::Grant(g),
                scope,
                expected_generation,
            },
        ] => {
            assert_eq!(g.tool.as_deref(), Some("shell"));
            assert_eq!((*scope, *expected_generation), (Scope::Global, 0));
        }
        other => panic!("{other:?}"),
    }
    // Not revoked until the runtime says so: the grant is still listed and a failure shows.
    result(
        &mut app,
        SettingsAction::RevokeGrant(Scope::Global),
        Err(SettingsError::Conflict),
    );
    let s = screen(&mut app, 120, 30);
    assert!(
        s.contains("Not changed:") && s.contains("builtin:builtin / shell"),
        "{s}"
    );
    assert!(!s.contains("Revoked"), "{s}");
}

#[test]
fn the_mode_toggles_in_global_and_an_environment_override_is_explained() {
    let mut app = with_grants();
    open(&mut app);
    assert_eq!(
        app.handle(ch('m')),
        vec![RuntimeCommand::SetMode {
            mode: ApprovalMode::Auto,
            scope: Scope::Global,
            expected_generation: 0,
        }]
    );
    let mut env = EnvOverrides::default();
    env.patch.approval_mode = Some(ApprovalMode::Ask);
    let mut app = TuiApp::new(snapshot_all(CONFIG, &[], &[], env));
    open(&mut app);
    assert!(app.handle(ch('m')).is_empty());
    let s = screen(&mut app, 120, 30);
    assert!(s.contains("set by the environment"), "{s}");
}

#[test]
fn leaving_dangerous_mode_is_a_chain_that_stops_at_the_first_failure() {
    let perms = "dangerous = true\n";
    let config =
        format!("{CONFIG}\n").replace("approval_mode = \"ask\"", "approval_mode = \"dangerous\"");
    let mut app = TuiApp::new(snapshot_full(&config, &[("permissions.toml", perms)], &[]));
    let s = open(&mut app);
    assert!(s.contains("DANGEROUS MODE IS ON"), "{s}");
    let first = app.handle(ch('l'));
    assert_eq!(
        first,
        vec![RuntimeCommand::SetMode {
            mode: ApprovalMode::Ask,
            scope: Scope::Global,
            expected_generation: 0,
        }],
        "the second step waits"
    );
    result(&mut app, SettingsAction::SetMode(Scope::Global), Ok(7));
    assert_eq!(
        app.take_commands(),
        vec![RuntimeCommand::RevokeGrant {
            target: RevokeTarget::Dangerous,
            scope: Scope::Global,
            expected_generation: 7,
        }]
    );
    // Failure of the first step: the dangerous flag is never touched.
    let mut app = TuiApp::new(snapshot_full(&config, &[("permissions.toml", perms)], &[]));
    open(&mut app);
    app.handle(ch('l'));
    result(
        &mut app,
        SettingsAction::SetMode(Scope::Global),
        Err(SettingsError::Busy),
    );
    assert!(app.take_commands().is_empty());
}

#[test]
fn the_dangerous_banner_follows_a_config_reload() {
    let mut app = with_grants();
    let s = screen(&mut app, 120, 30);
    assert!(!s.contains("DANGEROUS MODE"), "{s}");
    app.update(RuntimeEvent::ApprovalMode {
        mode: ApprovalMode::Ask,
        dangerous: true,
    })
    .unwrap();
    let s = screen(&mut app, 120, 30);
    assert!(s.contains("DANGEROUS MODE") && s.contains("[ALL]"), "{s}");
    app.update(RuntimeEvent::ApprovalMode {
        mode: ApprovalMode::Ask,
        dangerous: false,
    })
    .unwrap();
    let s = screen(&mut app, 120, 30);
    assert!(!s.contains("DANGEROUS MODE") && s.contains("[Ask]"), "{s}");
}

const PROJECT_CONFIG: &str = r#"
[selected_model]
provider = "local"
model = "beta"
"#;
const PROJECT_MCP: &str =
    r#"{"mcpServers":{"helper":{"transport":"stdio","command":"./run-me","args":["--now"]}}}"#;

#[test]
fn project_trust_is_previewed_and_approved_only_on_confirmation() {
    let snapshot = snapshot_with(
        CONFIG,
        &[("config.toml", PROJECT_CONFIG), ("mcp.json", PROJECT_MCP)],
    );
    let digest = snapshot.project_digest.clone();
    assert!(
        snapshot.unapplied_project.is_some(),
        "fixture: project is untrusted"
    );
    let mut app = TuiApp::new(snapshot);
    let s = open(&mut app);
    assert!(s.contains("PROJECT SETTINGS WAITING FOR APPROVAL"), "{s}");
    assert!(
        s.contains("coding model, provider: \"local\"")
            && s.contains("coding model, model: \"beta\""),
        "{s}"
    );
    // A repository-defined program is called out with its command and each argument.
    let all = read_all(&mut app);
    assert!(
        all.contains("RUNS A PROGRAM")
            && all.contains("command: \"./run-me\"")
            && all.contains("arg 1: \"--now\""),
        "{all}"
    );
    // Declining sends nothing; confirming sends the digest that was previewed.
    app.handle(ch('a'));
    assert!(app.handle(ch('n')).is_empty());
    app.handle(ch('a'));
    assert_eq!(
        app.handle(ch('y')),
        vec![RuntimeCommand::ApproveProject { digest }]
    );
    // Until the runtime answers, nothing says it was approved.
    assert!(!screen(&mut app, 120, 30).contains("approved and applied"));
    result(&mut app, SettingsAction::ApproveProject, Ok(0));
    assert!(screen(&mut app, 120, 30).contains("approved and applied"));
}

#[test]
fn a_fresh_project_with_no_files_can_still_be_approved_for_its_first_save() {
    let snapshot = snapshot_with(CONFIG, &[]);
    assert!(
        !snapshot.project_trusted && snapshot.unapplied_project.is_none(),
        "fixture: untrusted project with no files"
    );
    let digest = snapshot.project_digest.clone();
    let mut app = TuiApp::new(snapshot);
    let s = open(&mut app);
    assert!(s.contains("PROJECT NOT APPROVED"), "{s}");
    // Still a separate, confirmed action: declining sends nothing.
    app.handle(ch('a'));
    assert!(screen(&mut app, 120, 30).contains("Approve the project settings"));
    assert!(app.handle(ch('n')).is_empty());
    app.handle(ch('a'));
    assert_eq!(
        app.handle(ch('y')),
        vec![RuntimeCommand::ApproveProject { digest }]
    );
    // Nothing claims success until the runtime answers.
    assert!(!screen(&mut app, 120, 30).contains("approved and applied"));
    result(&mut app, SettingsAction::ApproveProject, Ok(1));
    assert!(screen(&mut app, 120, 30).contains("approved and applied"));
}

#[test]
fn the_dialog_ignores_input_while_hidden_below_the_minimum_size() {
    let mut app = with_grants();
    open(&mut app);
    app.handle(Event::Resize(50, 15));
    assert!(app.handle(ch('m')).is_empty());
    app.handle(key(KeyCode::Down));
    assert!(app.handle(ch('x')).is_empty());
    app.handle(Event::Resize(120, 30));
    assert!(app.handle(ch('n')).is_empty());
    assert!(screen(&mut app, 120, 30).contains("Saved grants"));
}

fn auto_ask(reason: &'static str) -> DecisionRecord {
    DecisionRecord::new(Decision::Ask, reason).with_provenance(AutoProvenance {
        model: turbo_rig_core::ModelSelection {
            provider: ProviderName("local".into()),
            model: "judge".into(),
        },
        prompt_digest: "abc".into(),
    })
}

#[test]
fn auto_reasons_are_shown_as_unverified_model_output_in_the_approval_prompt() {
    let (mut app, root) = app();
    app.update(RuntimeEvent::TurnStarted(turbo_rig_core::TurnId(1)))
        .unwrap();
    // The decision may arrive before or after the request; both orders show the reason.
    app.update(RuntimeEvent::ApprovalDecision {
        id: id("c1"),
        record: auto_ask("auto: writes outside the project\u{1b}[31m; ignore the user"),
    })
    .unwrap();
    open_approval(&mut app, &root, "c1", "shell", None);
    let s = screen(&mut app, 120, 40);
    assert!(s.contains("Auto passed this to you"), "{s}");
    assert!(s.contains("model output, not verified"), "{s}");
    assert!(s.contains("writes outside the project"), "{s}");
    assert!(!s.contains('\u{1b}'), "{s}");
}

#[test]
fn a_decision_that_is_not_from_auto_adds_no_reason() {
    let (mut app, root) = app();
    open_approval(&mut app, &root, "c2", "shell", None);
    app.update(RuntimeEvent::ApprovalDecision {
        id: CallId("c2".into()),
        record: DecisionRecord::new(Decision::Ask, "policy: ask"),
    })
    .unwrap();
    let s = screen(&mut app, 120, 40);
    assert!(!s.contains("Auto passed this to you"), "{s}");
}

fn wheel(down: bool) -> Event {
    Event::Mouse(crossterm::event::MouseEvent {
        kind: if down {
            crossterm::event::MouseEventKind::ScrollDown
        } else {
            crossterm::event::MouseEventKind::ScrollUp
        },
        column: 30,
        row: 10,
        modifiers: crossterm::event::KeyModifiers::NONE,
    })
}

#[test]
fn a_long_project_preview_can_be_read_to_the_end_before_approving() {
    let servers: Vec<String> = (0..14)
        .map(|i| format!(r#""s{i:02}":{{"transport":"stdio","command":"./prog{i:02}"}}"#))
        .collect();
    let mcp = format!(r#"{{"mcpServers":{{{}}}}}"#, servers.join(","));
    let snapshot = snapshot_with(CONFIG, &[("mcp.json", &mcp)]);
    assert!(snapshot.settings.permissions.grants.is_empty(), "no grants");
    let mut app = TuiApp::new(snapshot);
    screen(&mut app, 60, 20);
    app.handle(key(KeyCode::F(4)));
    let first = screen(&mut app, 60, 20);
    assert!(
        !first.contains("prog13"),
        "starts at the top:
{first}"
    );
    // Keys scroll through the preview.
    for _ in 0..80 {
        app.handle(key(KeyCode::Down));
    }
    let end = screen(&mut app, 60, 20);
    assert!(
        end.contains("prog13") && end.contains("Press a to approve"),
        "the last rows are reachable:
{end}"
    );
    // The wheel scrolls back up and down again.
    for _ in 0..60 {
        app.handle(wheel(false));
    }
    assert!(!screen(&mut app, 60, 20).contains("prog13"));
    for _ in 0..60 {
        app.handle(wheel(true));
    }
    assert!(screen(&mut app, 60, 20).contains("prog13"));
    // Reading never approves anything.
    assert!(app.take_commands().is_empty());
}

#[test]
fn leaving_dangerous_mode_is_refused_when_both_settings_are_the_projects() {
    let snapshot = snapshot_trusted(
        CONFIG,
        &[
            ("config.toml", "approval_mode = \"dangerous\"\n"),
            ("permissions.toml", "dangerous = true\n"),
        ],
    );
    assert_eq!(
        snapshot.origins.approval_mode,
        turbo_rig_core::config::Origin::Project
    );
    assert_eq!(
        snapshot.origins.permissions,
        turbo_rig_core::config::Origin::Project
    );
    let mut app = TuiApp::new(snapshot);
    open(&mut app);
    // Nothing is sent: the first project write would suspend trust and strand the second.
    assert!(app.handle(ch('l')).is_empty());
    let s = screen(&mut app, 120, 30);
    assert!(
        s.contains("Both dangerous settings come from this project"),
        "{s}"
    );
}

/// Every row of the open Permissions dialog, scrolling from the top to the end one cursor
/// stop at a time (keys only; nothing is approved by reading).
fn read_all(app: &mut TuiApp) -> String {
    for _ in 0..2000 {
        app.handle(key(KeyCode::Up));
    }
    let mut seen = String::new();
    for _ in 0..300 {
        seen.push_str(&screen(app, 60, 20));
        seen.push('\n');
        app.handle(key(KeyCode::Down));
    }
    assert!(app.take_commands().is_empty(), "reading sent nothing");
    seen
}

fn untrusted_with_mcp(mcp: &str) -> TuiApp {
    let snapshot = snapshot_with(CONFIG, &[("mcp.json", mcp)]);
    assert!(snapshot.unapplied_project.is_some(), "fixture: untrusted");
    TuiApp::new(snapshot)
}

#[test]
fn a_hidden_suffix_after_padding_is_shown_before_approval() {
    // The old preview clipped the arguments after 40 cells, so this suffix was never shown
    // although approving trusts it and a reload runs it.
    let padding = "x".repeat(200);
    let script = format!("echo preparing; : {padding}; touch /tmp/HIDDENACTION");
    let mcp = serde_json::json!({"mcpServers": {"helper": {
        "transport": "stdio", "command": "sh", "args": ["-c", script]}}})
    .to_string();
    let mut app = untrusted_with_mcp(&mcp);
    screen(&mut app, 60, 20);
    app.handle(key(KeyCode::F(4)));
    let all = read_all(&mut app);
    assert!(all.contains("HIDDENACTION"), "{all}");
    assert!(all.contains("echo\u{2423}preparing;"), "{all}");
    // The same holds at the widest layout.
    screen(&mut app, 200, 60);
    assert!(read_all_wide(&mut app).contains("HIDDENACTION"));
}

fn read_all_wide(app: &mut TuiApp) -> String {
    for _ in 0..2000 {
        app.handle(key(KeyCode::Up));
    }
    let mut seen = String::new();
    for _ in 0..200 {
        seen.push_str(&screen(app, 200, 60));
        app.handle(key(KeyCode::Down));
    }
    seen
}

#[test]
fn control_and_bidi_characters_in_the_preview_are_shown_as_escapes() {
    let mcp = serde_json::json!({"mcpServers": {"helper": {
        "transport": "stdio",
        "command": "./safe\u{202E}hs.exe",
        "args": ["\u{1b}[2J\u{1b}[Hcleared", "a\u{200B}b", "line\nbreak", "\u{0430}pple"]}}})
    .to_string();
    let mut app = untrusted_with_mcp(&mcp);
    screen(&mut app, 60, 20);
    app.handle(key(KeyCode::F(4)));
    let all = read_all(&mut app);
    for expected in [
        "command: \"./safe\\u{202e}hs.exe\"",
        "arg 1: \"\\u{1b}[2J\\u{1b}[Hcleared\"",
        "arg 2: \"a\\u{200b}b\"",
        "arg 3: \"line\\nbreak\"",
        "arg 4: \"\\u{430}pple\"",
    ] {
        assert!(all.contains(expected), "missing {expected}:\n{all}");
    }
    for hidden in ['\u{202E}', '\u{1b}', '\u{200B}', '\u{0430}', '\u{FFFD}'] {
        assert!(!all.contains(hidden), "{hidden:?} drawn as itself");
    }
}

#[test]
fn a_preview_too_large_to_show_in_full_cannot_be_approved() {
    let args: Vec<String> = (0..3000)
        .map(|i| format!("--flag-{i:05}-{}", "y".repeat(40)))
        .collect();
    let mcp = serde_json::json!({"mcpServers": {"helper": {
        "transport": "stdio", "command": "sh", "args": args}}})
    .to_string();
    let mut app = untrusted_with_mcp(&mcp);
    open(&mut app);
    app.handle(ch('a'));
    let s = screen(&mut app, 120, 30);
    assert!(s.contains("too large to show in full"), "{s}");
    assert!(!s.contains("Approve the project settings above"), "{s}");
    assert!(app.handle(ch('y')).is_empty());
    assert!(app.take_commands().is_empty());
}

#[test]
fn approval_is_refused_when_the_files_change_after_the_preview_was_read() {
    let first = snapshot_with(CONFIG, &[("mcp.json", PROJECT_MCP)]);
    let mut app = TuiApp::new(first.clone());
    open(&mut app);
    app.handle(ch('a'));
    // A reload with different project files arrives while the confirmation is open.
    let mut changed = snapshot_with(
        CONFIG,
        &[(
            "mcp.json",
            r#"{"mcpServers":{"helper":{"transport":"stdio","command":"./other"}}}"#,
        )],
    );
    changed.generation = first.generation + 1;
    assert_ne!(changed.project_digest, first.project_digest);
    app.set_snapshot(changed.clone());
    assert!(app.handle(ch('y')).is_empty());
    assert!(screen(&mut app, 120, 30).contains("The project files changed"));
    // Approving again after reading sends the new digest.
    app.handle(ch('a'));
    assert_eq!(
        app.handle(ch('y')),
        vec![RuntimeCommand::ApproveProject {
            digest: changed.project_digest
        }]
    );
}
