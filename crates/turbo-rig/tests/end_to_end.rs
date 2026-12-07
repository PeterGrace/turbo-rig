//! Release acceptance: one configured launch carried through project trust, the live model
//! picker, MCP sign-in by a pasted redirect, a coding turn on a fixture repository, explicit
//! grants, Auto, dangerous mode and its revocation, and a safe resume. Everything runs through
//! the shipped runtime and interface loop, with real providers talking to fake HTTP services
//! (inference, MCP, OAuth). Approvals are answered with the keyboard; nothing replaces the
//! guarded executor. The OS credential store is replaced by an in-memory one and no network
//! beyond loopback, credential or paid service is used.
#[path = "support/harness.rs"]
mod harness;
#[path = "../../turbo-rig-core/tests/support/mcp.rs"]
mod mcp_support;
#[path = "../../turbo-rig-core/tests/support/oauth.rs"]
mod oauth_support;
#[path = "support/ollama.rs"]
mod ollama;

use std::sync::atomic::Ordering;

use crossterm::event::KeyCode;
use harness::*;
use ollama::{FakeOllama, Reply};
use serde_json::json;
use turbo_rig_core::{
    RuntimeEvent, ToolStatus,
    approval::Decision,
    auth::{AuthEvent, MemoryBackend},
    mcp::McpState,
};

const CODER: &str = "coder-1";
const AUTO: &str = "auto-1";

fn connected(event: &RuntimeEvent) -> bool {
    matches!(event, RuntimeEvent::McpStatus { status, .. } if status.state == McpState::Connected)
}

fn pid_alive(pid: &str) -> bool {
    mcp_support::alive(pid)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn complete_coding_mcp_oauth_resume_workflow() {
    let ollama = FakeOllama::start(&[CODER, AUTO]);
    let oauth = oauth_support::FakeOAuth::start().await;
    oauth.mcp.set_pages(&[&["read", "write", "hold_write"]]);
    let dirs = Dirs::new();
    copy_fixture(&dirs.project);

    // Global provider and MCP configuration; nothing is selected yet.
    dirs.write_global(
        "config.toml",
        &format!(
            "[providers.local]\nbackend = 'ollama/native'\nendpoint = '{}'\n",
            ollama.url()
        ),
    );
    dirs.write_global(
        "mcp.json",
        &json!({"mcpServers": {"docs": oauth_support::entry(&oauth.mcp_url, json!({}))}})
            .to_string(),
    );
    // The project asks for an Auto evaluator model. It must not apply until approved.
    dirs.write_project(
        "config.toml",
        &format!("[auto_model]\nprovider = 'local'\nmodel = '{AUTO}'\n"),
    );

    let credentials = MemoryBackend::new();
    let h = Harness::start(Launch {
        dirs: &dirs,
        credentials: credentials.clone(),
        resume: None,
        size: (120, 40),
        oauth_options: oauth_support::options(),
    })
    .await;
    h.event_count("session active", 1, |e| {
        matches!(e, RuntimeEvent::SessionActive(_))
    })
    .await;

    // ---- project trust: previewed, not applied, approved by the person ----
    assert!(
        h.spy
            .inner
            .settings()
            .await
            .unwrap()
            .unapplied_project
            .is_some(),
        "the project's Auto model is waiting, not applied"
    );
    h.press(KeyCode::F(4)).await;
    h.screen_has("PROJECT SETTINGS WAITING FOR APPROVAL").await;
    h.type_text("a").await;
    h.type_text("y").await;
    h.screen_has("Project settings approved and applied.").await;
    assert!(
        h.spy
            .inner
            .settings()
            .await
            .unwrap()
            .unapplied_project
            .is_none()
    );
    h.close_dialog("Permissions").await;

    // ---- the live model picker: discovered from the provider, never hardcoded ----
    h.press(KeyCode::F(2)).await;
    h.press(KeyCode::F(2)).await;
    h.type_text("coder").await;
    // Enter acts on the listed rows, and with none yet it does nothing: wait for the live
    // listing's row, not the provider heading drawn before it arrives.
    h.screen_has(&format!("{CODER}  [live]")).await;
    h.press(KeyCode::Enter).await;
    h.event_count(
        "model selected",
        1,
        |e| matches!(e, RuntimeEvent::ModelSelected(m) if m.model == CODER),
    )
    .await;
    // Enter closes the picker itself; its title may already be gone, so do not wait for it.
    h.dialog_closed("Models").await;
    assert_eq!(
        ollama.tag_requests(),
        1,
        "one live listing, no hardcoded ids"
    );

    // ---- MCP sign-in by pasting the browser's redirect address ----
    assert_eq!(oauth.state.authorized_mcp.load(Ordering::SeqCst), 0);
    h.press(KeyCode::F(3)).await;
    // `i` starts a sign-in only once the interface knows the server needs one (the row is
    // drawn from settings before that).
    h.screen_has("[needs sign-in").await;
    h.type_text("i").await;
    h.until("a consent address", |h| {
        h.spy
            .seen
            .auth
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, AuthEvent::SignInReady { .. }))
    })
    .await;
    let consent = h
        .spy
        .seen
        .auth
        .lock()
        .unwrap()
        .iter()
        .find_map(|e| match e {
            AuthEvent::SignInReady { pending, .. } => {
                Some(pending.authorization_url.expose().to_owned())
            }
            _ => None,
        })
        .unwrap();
    let code = oauth.arm(&consent);
    let redirect = oauth_support::redirect_back(&consent, &code, Some(&oauth.origin));
    h.screen_has("Pasted: 0 characters").await;
    h.send(paste(&redirect)).await;
    h.press(KeyCode::Enter).await;
    h.event_count("docs connected", 1, connected).await;
    assert_eq!(oauth.exchanges(), 1, "one code exchange");
    h.until("the sign-in dialog to close", |h| {
        !h.screen().contains("Sign in to docs")
    })
    .await;
    h.close_dialog("MCP servers").await;

    // ---- a coding turn on the fixture repository, every call approved once ----
    let greet = dirs.project.join("greet.sh");
    assert!(
        !status_ok(&dirs.project),
        "the fixture's test fails before the turn"
    );
    ollama.script(
        CODER,
        [
            Reply::Tools(vec![("read_file".into(), json!({"path": "greet.sh"}))]),
            Reply::Tools(vec![(
                "shell".into(),
                json!({"command": "sh test.sh", "cwd": "."}),
            )]),
            Reply::Tools(vec![(
                "edit_file".into(),
                json!({"path": "greet.sh", "old_text": "helo", "new_text": "hello"}),
            )]),
            Reply::Tools(vec![(
                "shell".into(),
                json!({"command": "sleep 300 & echo $! > .bg.pid; sh test.sh", "cwd": "."}),
            )]),
            Reply::Text("Fixed: the test passes now.".into()),
        ],
    );
    h.submit("make the fixture's test pass").await;
    for n in 1..=4 {
        h.answer_approval(n, "o").await;
        h.until("the call to finish", |h| {
            h.events()
                .iter()
                .filter(|e| matches!(e, RuntimeEvent::ToolFinished { .. }))
                .count()
                >= n
        })
        .await;
    }
    h.turns_finished(1).await;
    let exits: Vec<i64> = h
        .events()
        .iter()
        .filter_map(|e| match e {
            RuntimeEvent::ToolFinished { content, .. } => {
                serde_json::from_str::<serde_json::Value>(content).ok()?["exit_code"].as_i64()
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        exits,
        [1, 0],
        "the test failed before the edit and passed after it"
    );
    assert_eq!(
        std::fs::read_to_string(&greet).unwrap(),
        "echo \"hello, world\"\n"
    );
    let fixture_test_exit_code = i32::from(!status_ok(&dirs.project));
    assert_eq!(fixture_test_exit_code, 0);
    // Provider and model routing: five coder requests, no Auto evaluator, one listing.
    assert_eq!(ollama.chats(CODER).len(), 5);
    assert!(ollama.chats(AUTO).is_empty());
    assert!(
        ollama
            .chats(CODER)
            .iter()
            .all(|r| r.body["stream"] != json!(false))
    );
    let bg_pid = std::fs::read_to_string(dirs.project.join(".bg.pid"))
        .unwrap()
        .trim()
        .to_owned();
    assert!(
        !pid_alive(&bg_pid),
        "the command's background child was cleaned up with its command"
    );

    // ---- explicit grants: a tool grant lets the second read through, the write is denied ----
    ollama.script(
        CODER,
        [
            Reply::Tools(vec![("mcp__docs__read".into(), json!({"value": "a"}))]),
            Reply::Tools(vec![("mcp__docs__read".into(), json!({"value": "b"}))]),
            Reply::Tools(vec![("mcp__docs__write".into(), json!({"value": "c"}))]),
            Reply::Text("Done with the documents.".into()),
        ],
    );
    h.submit("read the docs twice, then update them").await;
    h.answer_approval(5, "gt").await;
    h.answer_approval(6, "d").await;
    h.turns_finished(2).await;
    let mcp_calls_while_denied = oauth.mcp.writes();
    assert_eq!(
        oauth.mcp.reads.load(Ordering::SeqCst),
        2,
        "the granted tool ran twice"
    );
    assert_eq!(mcp_calls_while_denied, 0);
    assert!(
        h.events().iter().any(|e| matches!(
            e,
            RuntimeEvent::ApprovalDecision { id, record }
                if id.0 == "t2-c6" && record.decision == Decision::Allow
                    && record.reason().contains("explicit permission")
        )),
        "the second read was allowed by the saved grant, without a dialog"
    );
    assert_eq!(approvals(&h), 6, "the granted second read was not asked");

    // ---- Auto: allow, deny and ask, decided by the configured evaluator model ----
    h.press(KeyCode::F(4)).await;
    h.screen_has("Approval mode: Ask").await;
    // `m` saves against the generation the interface holds: wait until it has the settings
    // with the grant saved above.
    h.screen_has("Saved grants (1)").await;
    h.type_text("m").await;
    h.screen_has("Approval mode: Auto").await;
    // The dialog ignores keys until the save's result arrives (the new mode can be drawn
    // first), so wait for the result before Esc.
    h.screen_has("Mode saved to").await;
    h.close_dialog("Permissions").await;
    let verdict = |d: &str, r: &str| Reply::Text(json!({"decision": d, "reason": r}).to_string());
    ollama.script(
        AUTO,
        [
            verdict("allow", "a read of a documentation file"),
            verdict("deny", "downloads and runs unknown code"),
            verdict("ask", "edits a file; a person should decide"),
        ],
    );
    ollama.script(
        CODER,
        [
            Reply::Tools(vec![("read_file".into(), json!({"path": "README.md"}))]),
            Reply::Tools(vec![(
                "shell".into(),
                json!({"command": "touch auto-denied-marker", "cwd": "."}),
            )]),
            Reply::Tools(vec![(
                "edit_file".into(),
                json!({"path": "README.md", "old_text": "pass", "new_text": "pass quietly"}),
            )]),
            Reply::Text("Auto handled three calls.".into()),
        ],
    );
    h.submit("tidy the readme").await;
    h.answer_approval(7, "o").await;
    h.turns_finished(3).await;
    assert_eq!(
        ollama.chats(AUTO).len(),
        3,
        "each call reached the evaluator once"
    );
    assert!(
        ollama
            .chats(AUTO)
            .iter()
            .all(|r| !r.text().contains("fixture-access") && !r.text().contains("fixture-refresh")),
        "no credential reached the evaluator"
    );
    assert!(
        !dirs.project.join("auto-denied-marker").exists(),
        "the Auto deny never ran the command"
    );
    let readme = std::fs::read_to_string(dirs.project.join("README.md")).unwrap();
    assert!(
        readme.contains("pass quietly"),
        "the human allowed the edit Auto passed on"
    );
    let auto_decisions: Vec<_> = h
        .events()
        .into_iter()
        .filter_map(|e| match e {
            RuntimeEvent::ApprovalDecision { id, record } if id.0.starts_with("t3-") => {
                Some((id.0, record.decision))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        auto_decisions,
        [
            ("t3-c8".to_owned(), Decision::Allow),
            ("t3-c9".to_owned(), Decision::Deny),
            ("t3-c10".to_owned(), Decision::Ask),
            ("t3-c10".to_owned(), Decision::Allow),
        ]
    );
    assert_eq!(
        approvals(&h),
        7,
        "Auto allowed and denied without a dialog; only the ask reached the person"
    );

    // ---- dangerous mode: confirmation, banner, bypass of Auto, revocation ----
    ollama.script(
        CODER,
        [
            Reply::Tools(vec![("read_file".into(), json!({"path": "greet.sh"}))]),
            Reply::Tools(vec![(
                "shell".into(),
                json!({"command": "touch dangerous-ran", "cwd": "."}),
            )]),
            Reply::Text("Ran without asking.".into()),
        ],
    );
    h.submit("look around").await;
    h.answer_approval(8, "ge").await;
    h.screen_has("Confirm").await;
    let resolved = |h: &Harness| {
        h.commands()
            .iter()
            .filter(|c| *c == "ResolveApproval")
            .count()
    };
    let before = resolved(&h);
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    assert_eq!(
        resolved(&h),
        before,
        "nothing is resolved before the confirmation"
    );
    h.type_text("y").await;
    h.turns_finished(4).await;
    assert!(
        dirs.project.join("dangerous-ran").exists(),
        "the second call ran without a dialog"
    );
    assert_eq!(approvals(&h), 8);
    // The call that led to the dangerous choice was evaluated (and passed on, the script
    // being spent); the one after it bypassed the evaluator.
    assert_eq!(
        ollama.chats(AUTO).len(),
        4,
        "dangerous bypass never reaches the evaluator"
    );
    assert!(
        h.screen().contains("DANGEROUS MODE") && h.screen().contains("[ALL]"),
        "{}",
        h.compact()
    );
    // Leave dangerous mode in Permissions; the next call is asked again.
    h.press(KeyCode::F(4)).await;
    // `l` acts on the dialog's settings: wait until they show dangerous mode on.
    h.screen_has("Press l to leave it.").await;
    h.type_text("l").await;
    h.until("the banner to go", |h| {
        !h.screen().contains("DANGEROUS MODE")
    })
    .await;
    h.screen_has("Revoked in").await;
    h.close_dialog("Permissions").await;
    // The revocation reloads the settings, which reconnects MCP servers. The next turn calls
    // a docs tool, so wait until the server is connected again (its disconnect was announced
    // before the result shown above).
    h.until("docs to reconnect after the reload", |h| {
        h.events().iter().rev().find_map(|e| match e {
            RuntimeEvent::McpStatus { server, status } if server.0 == "docs" => {
                Some(status.state == McpState::Connected)
            }
            _ => None,
        }) == Some(true)
    })
    .await;
    let permissions =
        std::fs::read_to_string(dirs.global.join("permissions.toml")).unwrap_or_default();
    assert!(!permissions.contains("dangerous = true"), "{permissions}");

    // ---- source grant: one keyboard decision covers the source's other tools, not others ----
    ollama.script(
        AUTO,
        [
            verdict("ask", "a write to a remote service"),
            verdict("ask", "reads a file; a person should decide"),
        ],
    );
    ollama.script(
        CODER,
        [
            Reply::Tools(vec![(
                "mcp__docs__hold_write".into(),
                json!({"value": "s1"}),
            )]),
            Reply::Tools(vec![("mcp__docs__write".into(), json!({"value": "s2"}))]),
            Reply::Tools(vec![("read_file".into(), json!({"path": "README.md"}))]),
            Reply::Text("Source grant used.".into()),
        ],
    );
    h.submit("update the docs through the source").await;
    h.answer_approval(9, "gs").await;
    h.until("the held write to reach the server", |_| {
        oauth.mcp.writes() == 1
    })
    .await;
    oauth.mcp.release.notify_one();
    // The saved source grant lets a different tool of the same source run unasked; an
    // unrelated source (the built-in file tools) is still asked.
    h.answer_approval(10, "d").await;
    h.turns_finished(5).await;
    assert_eq!(
        oauth.mcp.writes(),
        2,
        "the second tool of the granted source ran"
    );
    assert_eq!(approvals(&h), 10, "the second write was not asked");
    assert!(
        h.events().iter().any(|e| matches!(
            e,
            RuntimeEvent::ApprovalDecision { id, record }
                if id.0 == "t5-c14" && record.decision == Decision::Allow
                    && record.reason().contains("explicit permission")
        )),
        "the second write was allowed by the saved source grant"
    );
    assert!(
        h.events().iter().any(|e| matches!(
            e,
            RuntimeEvent::ApprovalDecision { id, record }
                if id.0 == "t5-c15" && record.decision == Decision::Deny
        )),
        "the unrelated source was asked and denied"
    );
    assert_eq!(
        ollama.chats(AUTO).len(),
        6,
        "only the two asked calls were evaluated"
    );

    // ---- cancel while a remote write is in flight, then a cut-off turn ----
    ollama.script(
        CODER,
        [Reply::Tools(vec![(
            "mcp__docs__hold_write".into(),
            json!({"value": "w"}),
        )])],
    );
    h.submit("update the docs").await;
    // The saved source grant covers this call too, so there is no dialog.
    h.until("the write to reach the server", |_| oauth.mcp.writes() == 3)
        .await;
    h.press(KeyCode::Esc).await;
    h.turns_finished(6).await;
    let statuses: Vec<_> = h
        .events()
        .into_iter()
        .filter_map(|e| match e {
            RuntimeEvent::ToolFinished { call, status, .. } if call.0.starts_with("t6-") => {
                Some(status)
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        statuses,
        [ToolStatus::Uncertain],
        "a cancel after dispatch is uncertain"
    );
    assert_eq!(oauth.mcp.writes(), 3);
    oauth.mcp.release.notify_one();

    ollama.script(
        CODER,
        [Reply::PartialThenHold("Working on the next step".into())],
    );
    h.submit("carry on").await;
    h.screen_has("Working on the next step").await;
    let session = h
        .events()
        .into_iter()
        .find_map(|e| match e {
            RuntimeEvent::SessionActive(id) => Some(id),
            _ => None,
        })
        .unwrap();
    h.shutdown_runtime().await;
    let _ = h.quit().await;
    let owned_processes_after_shutdown = usize::from(pid_alive(&bg_pid));
    assert_eq!(owned_processes_after_shutdown, 0);

    // ---- a safe resume in a new process-equivalent: nothing is run again ----
    let writes_before_resume = oauth.mcp.writes();
    let chats_before_resume = ollama.chats(CODER).len();
    let file_before_resume = std::fs::read(&greet).unwrap();
    let h = Harness::start(Launch {
        dirs: &dirs,
        credentials,
        resume: Some(session.0.clone()),
        size: (120, 40),
        oauth_options: oauth_support::options(),
    })
    .await;
    h.event_count("session resumed", 1, |e| {
        matches!(e, RuntimeEvent::SessionResumed { .. })
    })
    .await;
    let resumed = h
        .events()
        .into_iter()
        .find_map(|e| match e {
            RuntimeEvent::SessionResumed {
                session: id,
                model,
                uncertain_calls,
                interrupted_turn,
                ..
            } => Some((id, model, uncertain_calls, interrupted_turn)),
            _ => None,
        })
        .unwrap();
    assert_eq!(resumed.0, session);
    assert_eq!(
        resumed.1.as_ref().map(|m| m.model.as_str()),
        Some(CODER),
        "the model came back"
    );
    assert_eq!(
        resumed.2, 0,
        "the cancelled write already has its uncertain result"
    );
    assert!(resumed.3, "the cut-off turn is reported");
    // The saved sign-in is reused: the server connects without another consent or exchange.
    h.event_count("docs connected again", 1, connected).await;
    let replayed_interrupted_writes = oauth.mcp.writes() - writes_before_resume;
    assert_eq!(replayed_interrupted_writes, 0);
    assert_eq!(
        oauth.exchanges(),
        1,
        "callback_exchange_count: one exchange for the whole run"
    );
    assert_eq!(
        ollama.chats(CODER).len(),
        chats_before_resume,
        "resume made no model call"
    );
    assert_eq!(std::fs::read(&greet).unwrap(), file_before_resume);
    // The next turn carries the restored context and the warnings about what may have run.
    ollama.script(
        CODER,
        [Reply::Text("I will check the current state first.".into())],
    );
    h.submit("what is the state of the docs?").await;
    h.turns_finished(1).await;
    let request = ollama.chats(CODER).pop().unwrap();
    let text = request.text();
    assert!(
        text.contains("make the fixture's test pass"),
        "earlier context was restored"
    );
    assert!(
        text.contains("hello, world"),
        "earlier tool results were restored"
    );
    assert!(
        text.contains("may or may not"),
        "interrupted work is flagged as uncertain"
    );
    assert_eq!(
        oauth.mcp.writes(),
        writes_before_resume,
        "still no replayed write"
    );
    let _ = h.quit().await;
    assert_eq!(ollama.unconsumed(CODER), 0);
    assert_eq!(
        oauth.mcp.writes(),
        3,
        "the writes were the two granted ones and the cancelled one; none while denied"
    );
    assert_eq!(mcp_calls_while_denied, 0);
    drop(oauth);
}

fn approvals(h: &Harness) -> usize {
    h.events()
        .iter()
        .filter(|e| matches!(e, RuntimeEvent::ApprovalRequested(_)))
        .count()
}

fn status_ok(project: &std::path::Path) -> bool {
    std::process::Command::new("sh")
        .arg("test.sh")
        .current_dir(project)
        .status()
        .unwrap()
        .success()
}
