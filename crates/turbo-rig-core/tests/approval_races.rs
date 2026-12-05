#[path = "support/approval.rs"]
mod support;
use futures::{pin_mut, poll};
use support::*;
use tokio_util::sync::CancellationToken;
use turbo_rig_core::{approval::*, *};

#[tokio::test]
async fn full_queue_wakes_on_cancel_and_cannot_persist_dangerous_mode() {
    let f = Fixture::new(ApprovalMode::Ask, 3);
    let p = f.proposal("full");
    let cancel = CancellationToken::new();
    let future = f.executor.execute(p.clone(), cancel.clone());
    pin_mut!(future);
    assert!(poll!(&mut future).is_pending());
    assert_eq!(f.events.len(), 3);
    assert!(matches!(
        f.broker
            .resolve(&p.id, ApprovalAction::AllowEverything(Scope::Global), true),
        Err(AppError::ApprovalUnavailable)
    ));
    assert!(!f.paths.global.join("permissions.toml").exists());
    cancel.cancel();
    assert_eq!(
        tokio::time::timeout(std::time::Duration::from_secs(1), future)
            .await
            .unwrap()
            .unwrap(),
        ToolOutcome::Cancelled
    );
    assert_eq!(f.count(), 0);
}

#[tokio::test]
async fn approved_call_is_rechecked_after_control_backpressure_and_revoked_grant() {
    let mut f = Fixture::new(ApprovalMode::Ask, 3);
    let first = f.start(f.proposal("grant"), CancellationToken::new());
    let id = f.requested().await;
    f.broker
        .resolve(&id, ApprovalAction::AllowTool(Scope::Global), false)
        .unwrap();
    assert!(matches!(outcome(first).await, ToolOutcome::Success(_)));
    // Keep the mode/decision events queued so the next authorized call blocks on events.
    let p = f.proposal("revoked");
    let future = f.executor.execute(p, CancellationToken::new());
    pin_mut!(future);
    assert!(poll!(&mut future).is_pending());
    assert_eq!(f.events.len(), 3);
    std::fs::write(
        f.paths.global.join("permissions.toml"),
        "dangerous = false\ngrants = []\n",
    )
    .unwrap();
    while f.events.try_recv().is_ok() {}
    assert_eq!(future.await.unwrap(), ToolOutcome::Denied);
    assert_eq!(f.count(), 1);
}

#[tokio::test]
async fn persistent_action_does_not_implicitly_allow_an_already_queued_call() {
    let mut f = Fixture::new(ApprovalMode::Ask, 64);
    let one = f.start(f.proposal("one"), CancellationToken::new());
    let id_one = f.requested().await;
    let two = f.start(f.proposal("two"), CancellationToken::new());
    let id_two = f.requested().await;
    f.broker
        .resolve(&id_one, ApprovalAction::AllowSource(Scope::Global), false)
        .unwrap();
    assert!(matches!(outcome(one).await, ToolOutcome::Success(_)));
    assert!(
        f.broker
            .resolve(&id_two, ApprovalAction::AllowOnce, false)
            .is_err()
    );
    assert_eq!(outcome(two).await, ToolOutcome::Denied);
    assert_eq!(f.count(), 1);
}

#[tokio::test]
async fn backend_replacement_with_identical_metadata_still_invalidates_approval() {
    let mut f = Fixture::new(ApprovalMode::Ask, 64);
    let job = f.start(f.proposal("replace"), CancellationToken::new());
    let id = f.requested().await;
    f.register(identity("server-a", "read"));
    assert_eq!(outcome(job).await, ToolOutcome::Denied);
    assert!(
        f.broker
            .resolve(&id, ApprovalAction::AllowOnce, false)
            .is_err()
    );
    assert_eq!(f.count(), 0);
}

#[tokio::test]
async fn backend_gets_exact_reviewed_arguments_cwd_and_call_id() {
    let mut f = Fixture::new(ApprovalMode::Ask, 64);
    let p = f.proposal("exact-backend");
    let expected = p.clone();
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    let tx = std::sync::Mutex::new(Some(tx));
    f.executor
        .register(
            p.identity.clone(),
            |_| Ok(()),
            move |actual, _| {
                let tx = tx.lock().unwrap().take().unwrap();
                Box::pin(async move {
                    tx.send(actual).unwrap();
                    Ok(ToolOutcome::Success(serde_json::Value::Null))
                })
            },
        )
        .unwrap();
    let job = f.start(p, CancellationToken::new());
    let id = f.requested().await;
    assert!(matches!(
        rx.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));
    f.broker
        .resolve(&id, ApprovalAction::AllowOnce, false)
        .unwrap();
    assert!(matches!(outcome(job).await, ToolOutcome::Success(_)));
    assert_eq!(rx.await.unwrap(), expected);
}

#[tokio::test]
async fn cancelled_dispatched_backend_is_uncertain_and_never_replayed() {
    let mut f = Fixture::new(ApprovalMode::Ask, 64);
    let p = f.proposal("uncertain");
    let (tx, rx) = tokio::sync::oneshot::channel();
    let tx = std::sync::Mutex::new(Some(tx));
    f.executor
        .register(
            p.identity.clone(),
            |_| Ok(()),
            move |_, cancel| {
                let tx = tx.lock().unwrap().take().unwrap();
                Box::pin(async move {
                    tx.send(()).unwrap();
                    cancel.cancelled().await;
                    Ok(ToolOutcome::Cancelled)
                })
            },
        )
        .unwrap();
    let cancel = CancellationToken::new();
    let job = f.start(p.clone(), cancel.clone());
    let id = f.requested().await;
    f.broker
        .resolve(&id, ApprovalAction::AllowOnce, false)
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(1), rx)
        .await
        .unwrap()
        .unwrap();
    cancel.cancel();
    assert_eq!(outcome(job).await, ToolOutcome::Uncertain);
    assert_eq!(
        outcome(f.start(p, CancellationToken::new())).await,
        ToolOutcome::Denied
    );
}

#[tokio::test]
async fn dropped_request_removes_pending_and_cannot_be_resolved() {
    let mut f = Fixture::new(ApprovalMode::Ask, 64);
    let job = f.start(f.proposal("drop"), CancellationToken::new());
    let id = f.requested().await;
    job.abort();
    assert!(job.await.unwrap_err().is_cancelled());
    assert_eq!(f.broker.proposal(&id).unwrap(), None);
    assert!(
        f.broker
            .resolve(&id, ApprovalAction::AllowOnce, false)
            .is_err()
    );
    assert_eq!(f.count(), 0);
}
