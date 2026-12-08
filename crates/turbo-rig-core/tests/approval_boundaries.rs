#[path = "support/approval.rs"]
mod support;
use support::*;
use tokio_util::sync::CancellationToken;
use turbo_rig_core::{approval::*, config::*, *};

#[tokio::test]
async fn duplicate_denial_is_not_a_terminal_decision_for_the_original_call() {
    let mut f = Fixture::new(ApprovalMode::Ask, 64);
    let proposal = f.proposal("duplicate-event");
    let job = f.start(proposal.clone(), CancellationToken::new());
    let id = f.requested().await;
    assert_eq!(
        outcome(f.start(proposal, CancellationToken::new())).await,
        ToolOutcome::Denied
    );
    while let Ok(event) = f.events.try_recv() {
        assert!(
            !matches!(event, RuntimeEvent::ApprovalDecision { id: ref event_id, record: ref r } if *event_id == id && r.decision == Decision::Deny)
        );
    }
    assert!(f.broker.proposal(&id).unwrap().is_some());
    f.broker
        .resolve(&id, ApprovalAction::AllowOnce, false)
        .unwrap();
    assert!(matches!(outcome(job).await, ToolOutcome::Success(_)));
    assert_eq!(f.count(), 1);
}

#[test]
fn constructor_rejects_tampered_settings_even_when_the_store_received_them_too() {
    for tamper_store in [false, true] {
        let f = Fixture::new(ApprovalMode::Ask, 64);
        let original =
            ConfigLoader::load(&f.paths, &Default::default(), &Default::default()).unwrap();
        let mut tampered = original.clone();
        tampered.settings.permissions.dangerous = true;
        let store = ConfigStore::new(
            f.paths.clone(),
            Default::default(),
            Default::default(),
            if tamper_store {
                tampered.clone()
            } else {
                original
            },
        );
        let (tx, _rx) = tokio::sync::mpsc::channel(64);
        assert!(
            ApprovalBroker::new(
                f.paths.clone(),
                store,
                tampered,
                tx,
                std::time::Duration::from_secs(1)
            )
            .is_err()
        );
    }
}

#[tokio::test]
async fn persistent_save_transition_cannot_survive_a_second_intervening_generation() {
    let mut f = Fixture::new(ApprovalMode::Ask, 64);
    let p = f.proposal("first-save");
    let executor = f.executor.clone();
    let future = executor.execute(p.clone(), CancellationToken::new());
    futures::pin_mut!(future);
    assert!(futures::poll!(&mut future).is_pending());
    assert_eq!(f.requested().await, p.id);
    f.broker
        .resolve(&p.id, ApprovalAction::AllowTool(Scope::Global), false)
        .unwrap();
    assert_eq!(f.broker.generation().unwrap(), 1);
    let mut second = f.proposal("second-save");
    second.identity = identity("server-b", "write");
    f.register(second.identity.clone());
    let job = f.start(second, CancellationToken::new());
    let id = f.requested().await;
    f.broker
        .resolve(&id, ApprovalAction::AllowTool(Scope::Global), false)
        .unwrap();
    assert!(matches!(outcome(job).await, ToolOutcome::Success(_)));
    assert_eq!(f.broker.generation().unwrap(), 2);
    assert_eq!(future.await.unwrap(), ToolOutcome::Denied);
    assert_eq!(f.count(), 1);
}

/// A frontend that asks the runtime for settings after an always-allow decision must see the
/// grant and the generation the next change has to use, not the state from the last reload.
#[tokio::test]
async fn the_gate_snapshot_includes_a_grant_saved_by_an_approval() {
    let mut f = Fixture::new(ApprovalMode::Ask, 64);
    let before = f.broker.snapshot().unwrap();
    assert!(before.settings.permissions.grants.is_empty());
    let p = f.proposal("grant-me");
    let job = f.start(p.clone(), CancellationToken::new());
    assert_eq!(f.requested().await, p.id);
    f.broker
        .resolve(&p.id, ApprovalAction::AllowTool(Scope::Global), false)
        .unwrap();
    assert!(matches!(outcome(job).await, ToolOutcome::Success(_)));
    let after = f.broker.snapshot().unwrap();
    assert_eq!(after.generation, before.generation + 1);
    assert_eq!(after.settings.permissions.grants.len(), 1);
}
