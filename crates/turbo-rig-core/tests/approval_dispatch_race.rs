#[path = "support/approval.rs"]
#[allow(dead_code)]
mod support;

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
use turbo_rig_core::{approval::*, config::ApprovalMode};

#[tokio::test(start_paused = true)]
async fn cancellation_or_deadline_during_final_dispatch_validation_prevents_backend_start() {
    for mode in [
        "deadline",
        "cancel",
        "valid",
        "invalid-cancel",
        "invalid-deadline",
    ] {
        let mut f = Fixture::new(ApprovalMode::Ask, 64);
        let checks = Arc::new(AtomicUsize::new(0));
        let validator_checks = checks.clone();
        let (entered_tx, entered_rx) = mpsc::sync_channel::<()>(1);
        let entered_tx = std::sync::Mutex::new(Some(entered_tx));
        let (release_tx, release_rx) = mpsc::sync_channel::<()>(1);
        let release_rx = std::sync::Mutex::new(release_rx);
        let calls = f.calls.clone();
        f.executor
            .register(
                identity("server-a", "read"),
                move |_| {
                    // Initial proposal, resolve, and request-result validation precede dispatch.
                    if validator_checks.fetch_add(1, Ordering::SeqCst) == 3 {
                        entered_tx.lock().unwrap().take().unwrap().send(()).unwrap();
                        release_rx
                            .lock()
                            .unwrap()
                            .recv_timeout(Duration::from_secs(5))
                            .unwrap();
                    }
                    if mode.starts_with("invalid-") && validator_checks.load(Ordering::SeqCst) == 4
                    {
                        Err(turbo_rig_core::AppError::InvalidProposal)
                    } else {
                        Ok(())
                    }
                },
                move |_, _| {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Box::pin(async { Ok(ToolOutcome::Success(serde_json::Value::Null)) })
                },
            )
            .unwrap();
        let proposal = f.proposal("dispatch-race");
        let cancel = CancellationToken::new();
        let executor = f.executor.clone();
        let worker_cancel = cancel.clone();
        let handle = tokio::runtime::Handle::current();
        let (requested_tx, requested_rx) = mpsc::sync_channel(1);
        let worker_events = &mut f.events;
        let job = std::thread::spawn(move || {
            let _entered = handle.enter();
            let mut future = executor.execute(proposal, worker_cancel);
            let waker = futures::task::noop_waker();
            let mut context = std::task::Context::from_waker(&waker);
            assert!(matches!(
                future.as_mut().poll(&mut context),
                std::task::Poll::Pending
            ));
            requested_tx.send(()).unwrap();
            handle.block_on(future)
        });
        requested_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let mut id = None;
        while let Ok(event) = worker_events.try_recv() {
            if let turbo_rig_core::RuntimeEvent::ApprovalRequested(call) = event {
                id = Some(call);
            }
        }
        let id = id.unwrap();
        f.broker
            .resolve(&id, ApprovalAction::AllowOnce, false)
            .unwrap();
        // Validation blocks only the dedicated thread, with a real bounded release wait.
        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        match mode {
            "cancel" | "invalid-cancel" => cancel.cancel(),
            "deadline" | "invalid-deadline" => tokio::time::advance(Duration::from_secs(31)).await,
            _ => (),
        }
        release_tx.send(()).unwrap();
        let result = tokio::task::spawn_blocking(move || job.join().unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(checks.load(Ordering::SeqCst), 4);
        match mode {
            "valid" => {
                assert!(matches!(result, ToolOutcome::Success(_)));
                assert_eq!(f.count(), 1);
            }
            "cancel" => {
                assert_eq!(result, ToolOutcome::Cancelled);
                assert_eq!(f.count(), 0);
            }
            "deadline" => {
                assert_eq!(result, ToolOutcome::TimedOut);
                assert_eq!(f.count(), 0);
            }
            _ => {
                assert_eq!(result, ToolOutcome::Denied);
                assert_eq!(f.count(), 0);
            }
        }
    }
}
