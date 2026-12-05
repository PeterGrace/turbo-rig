#[path = "support/approval.rs"]
mod support;
use support::*;
use tokio_util::sync::CancellationToken;
use turbo_rig_core::{approval::*, config::ApprovalMode, *};

#[tokio::test]
async fn allow_once_is_bound_to_one_call_and_replay_never_executes() {
    let mut f = Fixture::new(ApprovalMode::Ask, 64);
    let p = f.proposal("first");
    let first = f.start(p.clone(), CancellationToken::new());
    let id = f.requested().await;
    assert_eq!(f.count(), 0);
    let duplicate = f.start(p.clone(), CancellationToken::new());
    assert_eq!(outcome(duplicate).await, ToolOutcome::Denied);
    f.broker
        .resolve(&id, ApprovalAction::AllowOnce, false)
        .unwrap();
    assert!(matches!(outcome(first).await, ToolOutcome::Success(_)));
    assert_eq!(f.count(), 1);
    assert_eq!(
        outcome(f.start(p, CancellationToken::new())).await,
        ToolOutcome::Denied
    );
    let next = f.start(f.proposal("second"), CancellationToken::new());
    let second = f.requested().await;
    assert_ne!(id, second);
    assert_eq!(f.count(), 1);
    f.broker
        .resolve(&second, ApprovalAction::Deny, false)
        .unwrap();
    assert_eq!(outcome(next).await, ToolOutcome::Denied);
    assert_eq!(f.count(), 1);
}

#[tokio::test]
async fn cancellation_wakes_pending_and_late_allow_is_rejected() {
    let mut f = Fixture::new(ApprovalMode::Ask, 64);
    let cancel = CancellationToken::new();
    let job = f.start(f.proposal("cancel"), cancel.clone());
    let id = f.requested().await;
    cancel.cancel();
    assert_eq!(outcome(job).await, ToolOutcome::Cancelled);
    assert!(
        f.broker
            .resolve(&id, ApprovalAction::AllowOnce, false)
            .is_err()
    );
    assert_eq!(f.count(), 0);
}

#[tokio::test]
async fn registry_change_invalidates_pending_even_when_caller_keeps_old_identity() {
    let mut f = Fixture::new(ApprovalMode::Ask, 64);
    let job = f.start(f.proposal("pending"), CancellationToken::new());
    let id = f.requested().await;
    let mut changed = identity("server-a", "read");
    changed.source_fingerprint = Fingerprint("new-endpoint".into());
    f.register(changed);
    assert!(
        f.broker
            .resolve(&id, ApprovalAction::AllowOnce, false)
            .is_err()
    );
    assert_eq!(outcome(job).await, ToolOutcome::Denied);
    assert_eq!(
        outcome(f.start(f.proposal("spoof"), CancellationToken::new())).await,
        ToolOutcome::Denied
    );
    assert_eq!(f.count(), 0);
}

#[tokio::test]
async fn real_disk_edit_and_read_error_invalidate_pending() {
    for corrupt in [false, true] {
        let mut f = Fixture::new(ApprovalMode::Ask, 64);
        let job = f.start(f.proposal("pending"), CancellationToken::new());
        let id = f.requested().await;
        std::fs::write(
            f.paths.global.join("config.toml"),
            if corrupt {
                "invalid!!!"
            } else {
                "approval_mode = 'dangerous'"
            },
        )
        .unwrap();
        assert!(
            f.broker
                .resolve(&id, ApprovalAction::AllowOnce, false)
                .is_err()
        );
        assert_eq!(outcome(job).await, ToolOutcome::Denied);
        assert_eq!(f.count(), 0);
    }
}

#[tokio::test]
async fn dangerous_does_not_skip_arguments_cwd_generation_or_identity() {
    let mut f = Fixture::new(ApprovalMode::Ask, 64);
    let job = f.start(f.proposal("enable"), CancellationToken::new());
    let id = f.requested().await;
    f.broker
        .resolve(&id, ApprovalAction::AllowEverything(Scope::Global), true)
        .unwrap();
    assert!(matches!(outcome(job).await, ToolOutcome::Success(_)));
    for n in 0..5 {
        let mut p = f.proposal(&format!("bad-{n}"));
        match n {
            0 => p.arguments = serde_json::json!({"wrong":1}),
            1 => p.cwd = "relative".into(),
            2 => p.config_generation += 1,
            3 => p.identity.schema_fingerprint.0.push('x'),
            _ => p.identity.name = "missing".into(),
        }
        assert_eq!(
            outcome(f.start(p, CancellationToken::new())).await,
            ToolOutcome::Denied
        );
    }
    assert_eq!(f.count(), 1);
}

#[tokio::test]
async fn changed_arguments_or_cwd_cannot_replace_a_pending_call() {
    let mut f = Fixture::new(ApprovalMode::Ask, 64);
    let p = f.proposal("exact");
    let job = f.start(p.clone(), CancellationToken::new());
    let id = f.requested().await;
    for change_cwd in [false, true] {
        let mut changed = p.clone();
        if change_cwd {
            changed.cwd = f.paths.global.clone();
        } else {
            changed.arguments["path"] = "different".into();
        }
        assert_eq!(
            outcome(f.start(changed, CancellationToken::new())).await,
            ToolOutcome::Denied
        );
    }
    assert_eq!(f.broker.proposal(&id).unwrap(), Some(p));
    f.broker
        .resolve(&id, ApprovalAction::AllowOnce, false)
        .unwrap();
    assert!(matches!(outcome(job).await, ToolOutcome::Success(_)));
    assert_eq!(f.count(), 1);
}

#[tokio::test]
async fn full_control_queue_can_be_cancelled_without_backend_start() {
    let f = Fixture::new(ApprovalMode::Ask, 1);
    let cancel = CancellationToken::new();
    let job = f.start(f.proposal("full"), cancel.clone());
    cancel.cancel();
    assert_eq!(outcome(job).await, ToolOutcome::Cancelled);
    assert_eq!(f.count(), 0);
}
