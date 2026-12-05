#[path = "support/approval.rs"]
#[allow(dead_code)]
mod support;
use futures::poll;
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::Duration,
};
use support::*;
use tokio_util::sync::CancellationToken;
use turbo_rig_core::{approval::*, config::*, *};

#[tokio::test(start_paused = true)]
async fn expiry_or_cancellation_during_final_validation_cannot_persist() {
    for expire in [true, false] {
        for scope in [Scope::Global, Scope::Project] {
            let mut f = Fixture::new(ApprovalMode::Ask, 64);
            let snapshot =
                ConfigLoader::load(&f.paths, &Default::default(), &Default::default()).unwrap();
            TrustStore::new(&f.paths)
                .approve(&snapshot.project_id, &snapshot.project_digest)
                .unwrap();
            let before_trust = std::fs::read(f.paths.global.join("trust.json")).unwrap();
            let snapshot =
                ConfigLoader::load(&f.paths, &Default::default(), &Default::default()).unwrap();
            let store = ConfigStore::new(
                f.paths.clone(),
                Default::default(),
                Default::default(),
                snapshot.clone(),
            );
            let (tx, rx) = tokio::sync::mpsc::channel(64);
            f.broker =
                ApprovalBroker::new(f.paths.clone(), store, snapshot, tx, Duration::from_secs(2))
                    .unwrap();
            f.executor = Arc::new(GuardedExecutor::new(f.broker.clone()));
            f.events = rx;
            let count = Arc::new(AtomicUsize::new(0));
            let count2 = count.clone();
            let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
            let entered_tx = std::sync::Mutex::new(Some(entered_tx));
            let (release_tx, release_rx) = mpsc::sync_channel::<()>(1);
            let release_rx = std::sync::Mutex::new(release_rx);
            let calls = f.calls.clone();
            f.executor
                .register(
                    identity("server-a", "read"),
                    move |_| {
                        if count2.fetch_add(1, Ordering::SeqCst) == 2 {
                            entered_tx.lock().unwrap().take().unwrap().send(()).unwrap();
                            release_rx
                                .lock()
                                .unwrap()
                                .recv_timeout(Duration::from_secs(3))
                                .unwrap();
                        }
                        Ok(())
                    },
                    move |_, _| {
                        let calls = calls.clone();
                        Box::pin(async move {
                            calls.fetch_add(1, Ordering::SeqCst);
                            Ok(ToolOutcome::Success(serde_json::Value::Null))
                        })
                    },
                )
                .unwrap();
            let proposal = f.proposal("race");
            let executor = f.executor.clone();
            let cancel = CancellationToken::new();
            let future = executor.execute(proposal.clone(), cancel.clone());
            futures::pin_mut!(future);
            assert!(poll!(&mut future).is_pending());
            assert_eq!(f.requested().await, proposal.id);
            let broker = f.broker.clone();
            let id = proposal.id.clone();
            let task = tokio::task::spawn_blocking(move || {
                broker.resolve(&id, ApprovalAction::AllowEverything(scope), true)
            });
            tokio::time::timeout(Duration::from_secs(2), entered_rx)
                .await
                .unwrap()
                .unwrap();
            if expire {
                tokio::time::advance(Duration::from_secs(2)).await;
            } else {
                cancel.cancel();
            }
            release_tx.send(()).unwrap();
            let result = tokio::time::timeout(Duration::from_secs(3), task)
                .await
                .unwrap()
                .unwrap();
            assert!(
                matches!(result, Err(AppError::InvalidProposal)),
                "expire={expire} scope={scope:?}"
            );
            let root = if scope == Scope::Global {
                &f.paths.global
            } else {
                &f.paths.project
            };
            assert!(!root.join("permissions.toml").exists());
            assert_eq!(
                std::fs::read(f.paths.global.join("trust.json")).unwrap(),
                before_trust
            );
            assert_eq!(f.count(), 0);
            assert!(matches!(
                future.await.unwrap(),
                ToolOutcome::Denied | ToolOutcome::Cancelled
            ));
            assert_eq!(f.count(), 0);
        }
    }
}
