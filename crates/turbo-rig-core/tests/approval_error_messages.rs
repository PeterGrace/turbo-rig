//! Issue 44: a refused approval says why, with fixed text, and leaves the call pending.
#[path = "support/runtime.rs"]
mod support;
use support::{FakeService, Harness, Setup, Step};
use turbo_rig_core::{RuntimeCommand, RuntimeEvent, Scope, approval::ApprovalAction};

async fn pending() -> (Harness, turbo_rig_core::CallId) {
    let service = FakeService::scripted([
        Step::tool(
            "c1",
            "shell",
            serde_json::json!({"command": "true", "cwd": "."}),
        ),
        Step::text("done"),
    ]);
    let mut h = Harness::start(Setup::new(&service));
    h.submit("go").await;
    let call = h.approval_request().await;
    (h, call)
}

async fn refusal(h: &mut Harness) -> String {
    match h.until(|e| matches!(e, RuntimeEvent::Error(_))).await {
        RuntimeEvent::Error(m) => m,
        _ => unreachable!(),
    }
}

#[tokio::test]
async fn project_scope_in_an_untrusted_project_names_the_cause() {
    let (mut h, call) = pending().await;
    h.resolve(&call, ApprovalAction::AllowTool(Scope::Project))
        .await;
    let m = refusal(&mut h).await;
    assert!(
        m.contains("approved project settings") && m.contains("Global"),
        "{m}"
    );
    assert!(!m.contains("stale"), "{m}");
    assert!(!h.paths.project.join("permissions.toml").exists());
    // Still pending: Allow once resolves it and the turn finishes.
    h.resolve(&call, ApprovalAction::AllowOnce).await;
    h.until(|e| matches!(e, RuntimeEvent::TurnFinished { .. }))
        .await;
}

#[tokio::test]
async fn allow_everything_without_confirmation_names_the_cause() {
    let (mut h, call) = pending().await;
    h.resolve(&call, ApprovalAction::AllowEverything(Scope::Global))
        .await;
    let m = refusal(&mut h).await;
    assert!(m.contains("confirmation"), "{m}");
    assert!(!m.contains("stale"), "{m}");
    h.send(RuntimeCommand::ResolveApproval {
        call: call.clone(),
        action: ApprovalAction::AllowEverything(Scope::Global),
        confirmation: true,
    })
    .await;
    h.until(|e| matches!(e, RuntimeEvent::TurnFinished { .. }))
        .await;
    assert!(h.paths.global.join("permissions.toml").exists());
}

#[tokio::test]
async fn an_unknown_call_is_still_reported_as_stale() {
    let (mut h, _call) = pending().await;
    h.resolve(
        &turbo_rig_core::CallId("nope".into()),
        ApprovalAction::AllowOnce,
    )
    .await;
    let m = refusal(&mut h).await;
    assert!(m.contains("stale or resolved"), "{m}");
}
