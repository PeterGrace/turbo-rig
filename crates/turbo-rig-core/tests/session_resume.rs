//! Restart resumes context but never unfinished actions: through the real runtime, with fake
//! providers and a private state directory.

#[path = "support/mcp.rs"]
mod mcp_support;
#[path = "support/runtime.rs"]
mod runtime_support;
#[path = "support/oauth.rs"]
mod support;

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use runtime_support::*;
use serde_json::json;
use support::{FakeOAuth, SERVER, entry, id, options, redirect_back, service};
use turbo_rig_core::{
    ProjectId, RuntimeCommand, RuntimeEvent, SessionId, ToolStatus, TurnOutcome,
    approval::ApprovalAction,
    auth::{AuthEvent, MemoryBackend, SensitiveUrl},
    runtime::Record,
    sessions::{FaultHook, ResumeFailure, SaveStage, SessionSnapshot, SessionStore},
};

fn state() -> (tempfile::TempDir, SessionStore) {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().join("state"));
    (dir, store)
}

fn start(service: &FakeService, store: &SessionStore, reuse: Option<&Harness>) -> Harness {
    let mut setup = Setup::new(service);
    setup.sessions = Some(store.clone());
    setup.reuse = reuse.map(Harness::dirs);
    Harness::start(setup)
}

/// The session the runtime announced as active.
async fn active(h: &mut Harness) -> SessionId {
    match h
        .until(|e| matches!(e, RuntimeEvent::SessionActive(_)))
        .await
    {
        RuntimeEvent::SessionActive(id) => id,
        _ => unreachable!(),
    }
}

async fn finish_turn(h: &mut Harness) {
    assert_eq!(
        h.auto_approve_until_finished().await,
        TurnOutcome::Completed
    );
}

async fn resume(h: &mut Harness, session: &SessionId) -> RuntimeEvent {
    h.send(RuntimeCommand::ResumeSession(session.clone())).await;
    h.until(|e| {
        matches!(
            e,
            RuntimeEvent::SessionResumed { .. } | RuntimeEvent::SessionResumeFailed { .. }
        )
    })
    .await
}

fn saved_file(store: &SessionStore) -> PathBuf {
    let mut found = Vec::new();
    let mut stack = vec![store.root().to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "session") {
                found.push(path);
            }
        }
    }
    assert_eq!(found.len(), 1, "{found:?}");
    found.remove(0)
}

fn all_state_text(root: &Path) -> String {
    let mut out = String::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                out.push_str(&String::from_utf8_lossy(&std::fs::read(&path).unwrap()));
            }
        }
    }
    out
}

async fn next(rx: &mut tokio::sync::mpsc::Receiver<AuthEvent>) -> AuthEvent {
    tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv())
        .await
        .expect("auth event")
        .expect("channel open")
}

fn lines(h: &Harness, name: &str) -> usize {
    std::fs::read_to_string(h.project.join(name)).map_or(0, |t| t.lines().count())
}

#[tokio::test]
async fn completed_tool_context_reaches_the_next_model_request() {
    let (_state, store) = state();
    let first = FakeService::scripted([
        Step::tool("c1", "read_file", json!({"path": "target.txt"})),
        Step::text("the file says broken"),
    ]);
    let mut h1 = start(&first, &store, None);
    let session = active(&mut h1).await;
    h1.submit("read the file").await;
    finish_turn(&mut h1).await;
    h1.handle.shutdown().await.unwrap();

    let second = FakeService::scripted([Step::text("understood")]);
    let mut h2 = start(&second, &store, Some(&h1));
    // Resume needs an explicit choice: starting again restores nothing.
    assert!(h2.handle.history().await.unwrap().records().is_empty());
    h2.until(|e| matches!(e, RuntimeEvent::SessionsListed(l) if l.len() == 1))
        .await;

    let RuntimeEvent::SessionResumed {
        session: resumed,
        events,
        uncertain_calls,
        interrupted_turn,
        ..
    } = resume(&mut h2, &session).await
    else {
        panic!("resume failed: {:?}", h2.trace)
    };
    assert_eq!(
        (resumed, uncertain_calls, interrupted_turn),
        (session, 0, false)
    );
    assert!(events.iter().any(|e| format!("{e:?}").contains("Tool")));
    h2.submit("and now?").await;
    finish_turn(&mut h2).await;
    let sent = format!("{:?}", second.requests()[0]);
    assert!(sent.contains("read the file"), "earlier user turn");
    assert!(
        sent.contains("broken"),
        "completed tool result reached the model"
    );
    assert!(sent.contains("and now?"));
}

#[tokio::test]
async fn resume_never_reexecutes_interrupted_call() {
    let (_state, store) = state();
    let command = json!({"command": "echo ran >> count.txt", "cwd": "."});
    let first = FakeService::scripted([
        Step::tool("c1", "shell", command.clone()),
        Step::tool("c2", "shell", command),
        Step::text("never reached"),
    ]);
    let mut h1 = start(&first, &store, None);
    let session = active(&mut h1).await;
    h1.submit("run it twice").await;
    // The first call runs; the second waits for approval when the process is stopped.
    let c1 = h1.approval_request().await;
    h1.resolve(&c1, ApprovalAction::AllowOnce).await;
    let _c2 = h1.approval_request().await;
    let tool_calls_before_restart = lines(&h1, "count.txt");
    h1.handle.shutdown().await.unwrap();
    assert_eq!(tool_calls_before_restart, 1);

    let second = FakeService::scripted([Step::text("checked")]);
    let mut h2 = start(&second, &store, Some(&h1));
    let RuntimeEvent::SessionResumed {
        interrupted_turn, ..
    } = resume(&mut h2, &session).await
    else {
        panic!("resume failed: {:?}", h2.trace)
    };
    assert!(interrupted_turn, "the cut-off turn is reported");
    h2.drain();
    let tool_calls_after_resume = lines(&h2, "count.txt");
    assert_eq!(tool_calls_after_resume, tool_calls_before_restart);
    assert!(
        !h2.trace.iter().any(|e| matches!(
            e,
            RuntimeEvent::ApprovalRequested(_)
                | RuntimeEvent::ToolStarted(_)
                | RuntimeEvent::ToolProposed { .. }
        )),
        "nothing is proposed or run by resuming: {:?}",
        h2.trace
    );
    // The model is told the turn was cut off, and the call count is still unchanged after it
    // speaks.
    h2.submit("what happened?").await;
    finish_turn(&mut h2).await;
    assert!(format!("{:?}", second.requests()[0]).contains("interrupted"));
    assert_eq!(lines(&h2, "count.txt"), tool_calls_before_restart);
}

#[tokio::test]
async fn a_call_with_no_recorded_result_resumes_as_uncertain_and_is_not_run() {
    let (_state, store) = state();
    let first = FakeService::scripted([]);
    let h1 = start(&first, &store, None);
    let project: ProjectId = h1.paths.project_id.clone();
    h1.handle.shutdown().await.unwrap();
    // What a save taken after a dispatch but before its result would hold.
    let session = SessionId("crashed01".into());
    store
        .save(&SessionSnapshot {
            project: project.clone(),
            session: session.clone(),
            sequence: 1,
            model: None,
            history: vec![
                Record::User("run it".into()),
                Record::ToolCall {
                    call: turbo_rig_core::CallId("t1-c1".into()),
                    model_id: "c1".into(),
                    name: "shell".into(),
                    arguments: json!({"command": "echo ran >> count.txt", "cwd": "."}),
                },
            ],
            events: Vec::new(),
            turns: vec![turbo_rig_core::sessions::TurnMarker {
                turn: turbo_rig_core::TurnId(1),
                state: turbo_rig_core::sessions::TurnState::Interrupted,
            }],
        })
        .unwrap();

    let second = FakeService::scripted([
        Step::tool("c9", "read_file", json!({"path": "target.txt"})),
        Step::text("fine"),
    ]);
    let mut h2 = start(&second, &store, Some(&h1));
    let RuntimeEvent::SessionResumed {
        uncertain_calls, ..
    } = resume(&mut h2, &session).await
    else {
        panic!("resume failed: {:?}", h2.trace)
    };
    assert_eq!(uncertain_calls, 1);
    let history = h2.handle.history().await.unwrap();
    let outcome = history
        .records()
        .iter()
        .find_map(|r| match r {
            Record::ToolResult { status, .. } => Some(*status),
            _ => None,
        })
        .expect("the open call was answered");
    let interrupted_outcome_kind = format!("{outcome:?}").to_lowercase();
    assert_eq!(interrupted_outcome_kind, "uncertain");
    assert_eq!(outcome, ToolStatus::Uncertain);
    assert_eq!(lines(&h2, "count.txt"), 0, "the call was not executed");
    assert!(!h2.trace.iter().any(|e| matches!(
        e,
        RuntimeEvent::ToolStarted(_) | RuntimeEvent::ApprovalRequested(_)
    )));
    // The uncertainty is durable, not just this process's view of it.
    let reloaded = store.load(&project, &session).unwrap();
    assert!(reloaded.history.iter().any(|r| matches!(
        r,
        Record::ToolResult {
            status: ToolStatus::Uncertain,
            ..
        }
    )));
    assert_eq!(reloaded.sequence, 2);
    // New calls get fresh identities, never a saved one.
    h2.submit("go on").await;
    finish_turn(&mut h2).await;
    let proposed: Vec<_> = h2
        .trace
        .iter()
        .filter_map(|e| match e {
            RuntimeEvent::ToolProposed { call, .. } => Some(call.0.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(proposed, vec!["t2-c2".to_owned()]);
    assert!(format!("{:?}", second.requests()[0]).contains("not run again"));
}

#[tokio::test]
async fn approvals_are_asked_again_after_resume_and_are_not_in_the_file() {
    let (_state, store) = state();
    let read = json!({"path": "target.txt"});
    let first = FakeService::scripted([
        Step::tool("c1", "read_file", read.clone()),
        Step::text("done"),
    ]);
    let mut h1 = start(&first, &store, None);
    let session = active(&mut h1).await;
    h1.submit("read it").await;
    let call = h1.approval_request().await;
    h1.resolve(&call, ApprovalAction::AllowOnce).await;
    h1.until(|e| matches!(e, RuntimeEvent::TurnFinished { .. }))
        .await;
    h1.handle.shutdown().await.unwrap();
    let saved = std::fs::read_to_string(saved_file(&store)).unwrap();
    assert!(!saved.to_lowercase().contains("allow") && !saved.contains("decision"));

    let second = FakeService::scripted([
        Step::tool("c2", "read_file", read),
        Step::text("done again"),
    ]);
    let mut h2 = start(&second, &store, Some(&h1));
    assert!(matches!(
        resume(&mut h2, &session).await,
        RuntimeEvent::SessionResumed { .. }
    ));
    h2.submit("read it again").await;
    let again = h2.approval_request().await;
    assert!(
        !h2.trace
            .iter()
            .any(|e| matches!(e, RuntimeEvent::ToolStarted(_))),
        "the earlier approval did not carry over"
    );
    h2.resolve(&again, ApprovalAction::Deny).await;
    h2.until(|e| matches!(e, RuntimeEvent::TurnFinished { .. }))
        .await;
    assert!(
        h2.finished()
            .iter()
            .all(|(_, status, _)| *status == ToolStatus::Denied)
    );
}

#[tokio::test]
async fn resume_enforces_project_identity() {
    let (_state, store) = state();
    let first = FakeService::scripted([Step::text("hello")]);
    let mut h1 = start(&first, &store, None);
    let session = active(&mut h1).await;
    h1.submit("hi").await;
    finish_turn(&mut h1).await;
    let original_project_id = h1.paths.project_id.clone();
    h1.handle.shutdown().await.unwrap();

    // Another project (fresh directories) sees nothing of it.
    let other = FakeService::scripted([]);
    let mut h2 = start(&other, &store, None);
    assert_ne!(h2.paths.project_id, original_project_id);
    let failed = resume(&mut h2, &session).await;
    assert!(matches!(
        failed,
        RuntimeEvent::SessionResumeFailed {
            reason: ResumeFailure::NotFound,
            ..
        }
    ));
    // Copying the file into that project's directory does not fool it.
    let file = saved_file(&store);
    let other_dir = {
        let probe = SessionId("probe01".into());
        store
            .save(&SessionSnapshot {
                project: h2.paths.project_id.clone(),
                session: probe.clone(),
                sequence: 1,
                model: None,
                history: vec![Record::User("x".into())],
                events: Vec::new(),
                turns: Vec::new(),
            })
            .unwrap();
        let mut dirs: Vec<PathBuf> = Vec::new();
        for entry in std::fs::read_dir(store.root().join("projects"))
            .unwrap()
            .flatten()
        {
            if entry.path().join("probe01.session").exists() {
                dirs.push(entry.path());
            }
        }
        dirs.remove(0)
    };
    std::fs::copy(&file, other_dir.join(file.file_name().unwrap())).unwrap();
    let failed = resume(&mut h2, &session).await;
    assert!(matches!(
        failed,
        RuntimeEvent::SessionResumeFailed {
            reason: ResumeFailure::ProjectMismatch,
            ..
        }
    ));

    // The right project resumes into the same identity.
    let third = FakeService::scripted([]);
    let mut h3 = start(&third, &store, Some(&h1));
    assert!(matches!(
        resume(&mut h3, &session).await,
        RuntimeEvent::SessionResumed { .. }
    ));
    let resumed_project_id = store.load(&h3.paths.project_id, &session).unwrap().project;
    assert_eq!(resumed_project_id, original_project_id);
}

#[tokio::test]
async fn a_damaged_or_newer_file_is_refused_and_the_current_session_keeps_working() {
    let (_state, store) = state();
    let first = FakeService::scripted([Step::text("hello")]);
    let mut h1 = start(&first, &store, None);
    let session = active(&mut h1).await;
    h1.submit("hi").await;
    finish_turn(&mut h1).await;
    h1.handle.shutdown().await.unwrap();
    let file = saved_file(&store);
    let good = std::fs::read(&file).unwrap();

    let second = FakeService::scripted([Step::text("still here")]);
    let mut h2 = start(&second, &store, Some(&h1));
    std::fs::write(&file, &good[..good.len() / 2]).unwrap();
    assert!(matches!(
        resume(&mut h2, &session).await,
        RuntimeEvent::SessionResumeFailed {
            reason: ResumeFailure::Corrupt,
            ..
        }
    ));
    let newer =
        String::from_utf8(good.clone())
            .unwrap()
            .replacen("\"version\":1", "\"version\":2", 1);
    std::fs::write(&file, newer).unwrap();
    assert!(matches!(
        resume(&mut h2, &session).await,
        RuntimeEvent::SessionResumeFailed {
            reason: ResumeFailure::UnsupportedVersion,
            ..
        }
    ));
    // Nothing was installed: the runtime is a working, empty session.
    assert!(h2.handle.history().await.unwrap().records().is_empty());
    h2.submit("hello?").await;
    finish_turn(&mut h2).await;
}

#[tokio::test]
async fn history_that_no_longer_fits_the_window_is_refused_not_truncated() {
    let (_state, store) = state();
    let first = FakeService::scripted([Step::text(&"word ".repeat(4000))]);
    let mut h1 = start(&first, &store, None);
    let session = active(&mut h1).await;
    h1.submit("write a lot").await;
    finish_turn(&mut h1).await;
    h1.handle.shutdown().await.unwrap();

    let second = FakeService::scripted([]);
    let mut setup = Setup::new(&second);
    setup.sessions = Some(store.clone());
    setup.reuse = Some(h1.dirs());
    setup.limits.session_window_bytes = Some(10_000);
    let mut h2 = Harness::start(setup);
    assert!(matches!(
        resume(&mut h2, &session).await,
        RuntimeEvent::SessionResumeFailed {
            reason: ResumeFailure::ExceedsWindow,
            ..
        }
    ));
    assert!(h2.handle.history().await.unwrap().records().is_empty());
}

#[tokio::test]
async fn a_failed_save_warns_once_and_keeps_the_last_good_copy() {
    let (_state, plain) = state();
    let fail = Arc::new(AtomicBool::new(false));
    let flag = fail.clone();
    let store = SessionStore::new(plain.root()).with_fault_hook(FaultHook(Arc::new(move |at| {
        if at == SaveStage::Rename && flag.load(Ordering::SeqCst) {
            Err(std::io::Error::from_raw_os_error(28))
        } else {
            Ok(())
        }
    })));
    let service = FakeService::scripted([
        Step::text("one"),
        Step::text("two"),
        Step::text("three"),
        Step::text("four"),
    ]);
    let mut h = start(&service, &store, None);
    let session = active(&mut h).await;
    h.submit("first").await;
    finish_turn(&mut h).await;
    h.until(|e| matches!(e, RuntimeEvent::SessionsListed(l) if !l.is_empty()))
        .await;
    let good = plain.load(&h.paths.project_id, &session).unwrap();

    fail.store(true, Ordering::SeqCst);
    h.submit("second").await;
    finish_turn(&mut h).await;
    h.submit("third").await;
    finish_turn(&mut h).await;
    h.drain();
    let warnings = h
        .trace
        .iter()
        .filter(|e| matches!(e, RuntimeEvent::Error(t) if t.contains("could not be saved")))
        .count();
    assert_eq!(
        warnings, 1,
        "one warning, not one per failed save: {:?}",
        h.trace
    );
    assert_eq!(plain.load(&h.paths.project_id, &session).unwrap(), good);

    // Once storage works the next turn saves everything, and a new failure warns again.
    fail.store(false, Ordering::SeqCst);
    h.submit("fourth").await;
    finish_turn(&mut h).await;
    h.handle.shutdown().await.unwrap();
    let latest = plain.load(&h.paths.project_id, &session).unwrap();
    assert_eq!(
        latest
            .history
            .iter()
            .filter(|r| matches!(r, Record::User(_)))
            .count(),
        4
    );
}

#[tokio::test]
async fn a_session_open_elsewhere_cannot_be_resumed_or_deleted() {
    let (_state, store) = state();
    let first = FakeService::scripted([Step::text("hello")]);
    let mut h1 = start(&first, &store, None);
    let session = active(&mut h1).await;
    h1.submit("hi").await;
    finish_turn(&mut h1).await;
    h1.until(|e| matches!(e, RuntimeEvent::SessionsListed(l) if !l.is_empty()))
        .await;

    let second = FakeService::scripted([]);
    let mut h2 = start(&second, &store, Some(&h1));
    assert!(matches!(
        resume(&mut h2, &session).await,
        RuntimeEvent::SessionResumeFailed {
            reason: ResumeFailure::Locked,
            ..
        }
    ));
    h2.send(RuntimeCommand::DeleteSession(session.clone()))
        .await;
    h2.until(|e| matches!(e, RuntimeEvent::Error(t) if t.contains("open in another process")))
        .await;
    // Once the first process is gone the session is free.
    h1.handle.shutdown().await.unwrap();
    assert!(matches!(
        resume(&mut h2, &session).await,
        RuntimeEvent::SessionResumed { .. }
    ));
}

#[tokio::test]
async fn new_session_delete_and_the_active_session_guard() {
    let (_state, store) = state();
    let service = FakeService::scripted([Step::text("a"), Step::text("b")]);
    let mut h = start(&service, &store, None);
    let first = active(&mut h).await;
    h.submit("first conversation").await;
    finish_turn(&mut h).await;
    h.send(RuntimeCommand::NewSession).await;
    let RuntimeEvent::SessionActive(second) = h
        .until(|e| matches!(e, RuntimeEvent::SessionActive(_)))
        .await
    else {
        unreachable!()
    };
    assert_ne!(first, second);
    h.submit("second conversation").await;
    finish_turn(&mut h).await;

    // The active session cannot be deleted from under itself.
    h.send(RuntimeCommand::DeleteSession(second.clone())).await;
    h.until(|e| matches!(e, RuntimeEvent::Error(t) if t.contains("active session")))
        .await;
    h.send(RuntimeCommand::DeleteSession(first.clone())).await;
    h.until(|e| matches!(e, RuntimeEvent::SessionDeleted(id) if *id == first))
        .await;
    let RuntimeEvent::SessionsListed(left) = h
        .until(|e| matches!(e, RuntimeEvent::SessionsListed(_)))
        .await
    else {
        unreachable!()
    };
    assert_eq!(
        left.iter().map(|s| s.session.clone()).collect::<Vec<_>>(),
        vec![second.clone()]
    );
    assert!(matches!(
        resume(&mut h, &first).await,
        RuntimeEvent::SessionResumeFailed {
            reason: ResumeFailure::NotFound,
            ..
        }
    ));
}

#[tokio::test]
async fn resume_is_refused_while_a_turn_runs() {
    let (_state, store) = state();
    let service = FakeService::scripted([Step::partial_then_hang("working")]);
    let mut h = start(&service, &store, None);
    h.submit("start").await;
    h.until(|e| matches!(e, RuntimeEvent::TextDelta { .. }))
        .await;
    h.send(RuntimeCommand::ResumeSession(SessionId("whatever".into())))
        .await;
    h.until(|e| matches!(e, RuntimeEvent::Error(t) if t.contains("turn is running")))
        .await;
    h.send(RuntimeCommand::Cancel).await;
    h.until(|e| matches!(e, RuntimeEvent::TurnFinished { .. }))
        .await;
}

#[tokio::test]
async fn without_a_store_nothing_is_saved_and_resume_says_so() {
    let service = FakeService::scripted([]);
    let mut h = Harness::start(Setup::new(&service));
    h.send(RuntimeCommand::ResumeSession(SessionId("x".into())))
        .await;
    h.until(|e| matches!(e, RuntimeEvent::Error(t) if t.contains("not enabled")))
        .await;
}

#[tokio::test]
async fn credentials_sign_in_urls_and_withheld_text_never_reach_the_state_directory() {
    let fake = FakeOAuth::start_with(|c| c.expires_in = 3600).await;
    let tmp = tempfile::tempdir().unwrap();
    let svc = service(
        Arc::new(MemoryBackend::new()),
        tmp.path().join("locks"),
        options(),
    );
    let (_state, store) = state();
    let provider = FakeService::scripted([Step::text("noted")]);
    let mut setup = Setup::new(&provider);
    setup.mcp = Some(json!({"mcpServers": {SERVER: entry(&fake.mcp_url, json!({}))}}).to_string());
    setup.oauth = Some(svc);
    setup.sessions = Some(store.clone());
    let mut h = Harness::start(setup);
    let mut auth = h.handle.take_auth_events().expect("auth channel");
    assert!(matches!(
        next(&mut auth).await,
        AuthEvent::Capability { .. }
    ));
    h.send(RuntimeCommand::BeginSignIn(id())).await;
    let AuthEvent::SignInReady { pending, .. } = next(&mut auth).await else {
        panic!("expected a consent URL")
    };
    let url = pending.authorization_url.expose().to_owned();
    let code = fake.arm(&url);
    let back = redirect_back(&url, &code, Some(&fake.origin));
    h.send(RuntimeCommand::CompleteSignIn {
        server: id(),
        flow: pending.id.clone(),
        callback: SensitiveUrl::new(&back),
    })
    .await;
    assert!(matches!(next(&mut auth).await, AuthEvent::SignedIn(_)));

    // A user pastes a secret into the conversation: it is redacted on its way to disk.
    let pasted = concat!("gh", "p_", "0123456789abcdefghijABCDEFGHIJ012345");
    h.submit(&format!("my token is {pasted}")).await;
    finish_turn(&mut h).await;
    h.handle.shutdown().await.unwrap();

    let stored = all_state_text(store.root());
    assert!(
        stored.contains("my token is"),
        "the conversation itself is saved"
    );
    let access = fake.cfg().access.clone();
    for secret in [
        url.as_str(),
        code.as_str(),
        back.as_str(),
        access.as_str(),
        pasted,
    ] {
        assert!(
            !stored.contains(secret),
            "{secret} reached the session files"
        );
    }
    assert!(!stored.contains("code=") && !stored.contains("access_token"));
}

#[tokio::test]
async fn a_window_shrunk_after_startup_is_enforced_at_resume() {
    let (_state, store) = state();
    let first = FakeService::scripted([Step::text(&"word ".repeat(4000))]);
    let mut h1 = start(&first, &store, None);
    let session = active(&mut h1).await;
    h1.submit("write a lot").await;
    finish_turn(&mut h1).await;
    h1.handle.shutdown().await.unwrap();

    // The runtime starts under the default window; the settings shrink it before resume.
    let second = FakeService::scripted([Step::text("still here")]);
    let mut h2 = start(&second, &store, Some(&h1));
    std::fs::write(
        h2.paths.global.join("config.toml"),
        "[limits]\nsession_window_bytes = 10000\n",
    )
    .unwrap();
    assert!(matches!(
        resume(&mut h2, &session).await,
        RuntimeEvent::SessionResumeFailed {
            reason: ResumeFailure::ExceedsWindow,
            ..
        }
    ));
    assert!(h2.handle.history().await.unwrap().records().is_empty());
}

#[tokio::test]
async fn a_refused_resume_publishes_nothing_from_the_candidate_host() {
    let (_state, store) = state();
    let first = FakeService::scripted([Step::text(&"word ".repeat(4000))]);
    let mut h1 = start(&first, &store, None);
    let session = active(&mut h1).await;
    h1.submit("write a lot").await;
    finish_turn(&mut h1).await;
    h1.handle.shutdown().await.unwrap();

    let second = FakeService::scripted([]);
    let mut h2 = start(&second, &store, Some(&h1));
    // Startup announcements first, so only what the resume itself emits is checked.
    active(&mut h2).await;
    h2.until(|e| matches!(e, RuntimeEvent::SessionsListed(_)))
        .await;
    h2.trace.clear();
    std::fs::write(
        h2.paths.global.join("config.toml"),
        "[limits]\nsession_window_bytes = 10000\n",
    )
    .unwrap();
    assert!(matches!(
        resume(&mut h2, &session).await,
        RuntimeEvent::SessionResumeFailed {
            reason: ResumeFailure::ExceedsWindow,
            ..
        }
    ));
    h2.drain();
    assert!(
        !h2.trace.iter().any(|e| matches!(
            e,
            RuntimeEvent::ApprovalMode { .. } | RuntimeEvent::ModelsChanged { .. }
        )),
        "a refused resume announced candidate state: {:?}",
        h2.trace
    );
}

#[tokio::test]
async fn unsupported_history_still_requires_a_new_session_after_resume() {
    let (_state, store) = state();
    let first = FakeService::scripted([Step::image()]);
    let mut h1 = start(&first, &store, None);
    let session = active(&mut h1).await;
    h1.submit("show").await;
    h1.until(|e| matches!(e, RuntimeEvent::NewSessionRequired))
        .await;
    h1.handle.shutdown().await.unwrap();

    let second = FakeService::scripted([Step::text("must not run"), Step::text("fresh")]);
    let mut h2 = start(&second, &store, Some(&h1));
    assert!(matches!(
        resume(&mut h2, &session).await,
        RuntimeEvent::SessionResumed { .. }
    ));
    h2.until(|e| matches!(e, RuntimeEvent::NewSessionRequired))
        .await;
    h2.submit("again").await;
    h2.until(|e| matches!(e, RuntimeEvent::NewSessionRequired))
        .await;
    assert_eq!(second.request_count(), 0, "no model call after resume");
    // An explicit new session clears the requirement.
    h2.send(RuntimeCommand::NewSession).await;
    h2.until(|e| matches!(e, RuntimeEvent::SessionReset)).await;
    h2.submit("go").await;
    finish_turn(&mut h2).await;
    assert_eq!(second.request_count(), 1);
}
