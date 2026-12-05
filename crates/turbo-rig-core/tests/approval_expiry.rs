#[path = "support/approval.rs"]
#[allow(dead_code)]
mod support;
use futures::poll;
use std::time::Duration;
use support::*;
use tokio_util::sync::CancellationToken;
use turbo_rig_core::{approval::*, config::*, *};

#[tokio::test(start_paused = true)]
async fn expired_unpolled_requests_cannot_persist_permissions_or_mutate_trust() {
    for scope in [Scope::Global, Scope::Project] {
        for action in [
            ApprovalAction::AllowTool(scope),
            ApprovalAction::AllowSource(scope),
            ApprovalAction::AllowEverything(scope),
        ] {
            for existing in [false, true] {
                let mut f = Fixture::new(ApprovalMode::Ask, 64);
                let root = if scope == Scope::Global {
                    &f.paths.global
                } else {
                    &f.paths.project
                };
                std::fs::create_dir_all(root).unwrap();
                let permission_path = root.join("permissions.toml");
                if existing {
                    std::fs::write(&permission_path, b"dangerous = false\ngrants = []\n").unwrap();
                }
                let snapshot =
                    ConfigLoader::load(&f.paths, &Default::default(), &Default::default()).unwrap();
                TrustStore::new(&f.paths)
                    .approve(&snapshot.project_id, &snapshot.project_digest)
                    .unwrap();
                let before_trust = std::fs::read(f.paths.global.join("trust.json")).unwrap();
                let before_permissions = std::fs::read(&permission_path).ok();
                let snapshot =
                    ConfigLoader::load(&f.paths, &Default::default(), &Default::default()).unwrap();
                let store = ConfigStore::new(
                    f.paths.clone(),
                    Default::default(),
                    Default::default(),
                    snapshot.clone(),
                );
                let (tx, rx) = tokio::sync::mpsc::channel(64);
                f.broker = ApprovalBroker::new(
                    f.paths.clone(),
                    store,
                    snapshot,
                    tx,
                    Duration::from_secs(2),
                )
                .unwrap();
                f.executor = std::sync::Arc::new(GuardedExecutor::new(f.broker.clone()));
                f.events = rx;
                f.register(identity("server-a", "read"));
                let p = f.proposal("expired");
                let executor = f.executor.clone();
                let future = executor.execute(p.clone(), CancellationToken::new());
                futures::pin_mut!(future);
                assert!(poll!(&mut future).is_pending());
                assert_eq!(f.requested().await, p.id);
                tokio::time::advance(Duration::from_secs(2)).await;
                assert!(
                    matches!(
                        f.broker.resolve(&p.id, action, true),
                        Err(AppError::InvalidProposal)
                    ),
                    "{action:?} existing={existing}"
                );
                assert_eq!(std::fs::read(&permission_path).ok(), before_permissions);
                assert_eq!(
                    std::fs::read(f.paths.global.join("trust.json")).unwrap(),
                    before_trust
                );
                assert_eq!(f.count(), 0);
                assert!(!f.events.try_recv().is_ok_and(|event| matches!(
                    event,
                    RuntimeEvent::ApprovalMode {
                        dangerous: true,
                        ..
                    }
                )));
                assert_eq!(future.await.unwrap(), ToolOutcome::Denied);
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn unpolled_live_request_accepts_persistent_decision_before_deadline() {
    let mut f = Fixture::new(ApprovalMode::Ask, 64);
    let p = f.proposal("live");
    let executor = f.executor.clone();
    let future = executor.execute(p.clone(), CancellationToken::new());
    futures::pin_mut!(future);
    assert!(poll!(&mut future).is_pending());
    assert_eq!(f.requested().await, p.id);
    tokio::time::advance(Duration::from_millis(1999)).await;
    f.broker
        .resolve(&p.id, ApprovalAction::AllowTool(Scope::Global), false)
        .unwrap();
    assert!(matches!(future.await.unwrap(), ToolOutcome::Success(_)));
    assert_eq!(f.count(), 1);
}
