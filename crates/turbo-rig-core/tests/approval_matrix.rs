#[path = "support/approval.rs"]
mod support;
use support::*;
use tokio_util::sync::CancellationToken;
use turbo_rig_core::{approval::*, config::*, *};

#[tokio::test]
async fn ask_and_auto_without_evaluator_require_a_human_even_for_reads() {
    for mode in [ApprovalMode::Ask, ApprovalMode::Auto] {
        let mut f = Fixture::new(mode, 64);
        let job = f.start(f.proposal("read"), CancellationToken::new());
        let id = f.requested().await;
        assert_eq!(f.count(), 0);
        f.broker.resolve(&id, ApprovalAction::Deny, false).unwrap();
        assert_eq!(outcome(job).await, ToolOutcome::Denied);
    }
}

#[tokio::test]
async fn dangerous_requires_confirmation_and_emits_visible_mode() {
    let mut f = Fixture::new(ApprovalMode::Ask, 64);
    let job = f.start(f.proposal("mode"), CancellationToken::new());
    let id = f.requested().await;
    assert!(
        f.broker
            .resolve(&id, ApprovalAction::AllowEverything(Scope::Global), false)
            .is_err()
    );
    assert!(!f.paths.global.join("permissions.toml").exists());
    assert_eq!(f.count(), 0);
    f.broker
        .resolve(&id, ApprovalAction::AllowEverything(Scope::Global), true)
        .unwrap();
    assert!(matches!(outcome(job).await, ToolOutcome::Success(_)));
    let mut visible = false;
    while let Ok(event) = f.events.try_recv() {
        if let RuntimeEvent::ApprovalMode {
            dangerous: true, ..
        } = event
        {
            visible = true;
        }
    }
    assert!(visible);
    let next = f.start(f.proposal("bypass"), CancellationToken::new());
    assert!(matches!(outcome(next).await, ToolOutcome::Success(_)));
    assert_eq!(f.count(), 2);
}

#[tokio::test]
async fn grants_are_source_qualified_and_schema_bound() {
    for source_wide in [false, true] {
        let mut f = Fixture::new(ApprovalMode::Ask, 64);
        let job = f.start(f.proposal("grant"), CancellationToken::new());
        let id = f.requested().await;
        let action = if source_wide {
            ApprovalAction::AllowSource(Scope::Global)
        } else {
            ApprovalAction::AllowTool(Scope::Global)
        };
        f.broker.resolve(&id, action, false).unwrap();
        assert!(matches!(outcome(job).await, ToolOutcome::Success(_)));
        let same = f.start(f.proposal("same"), CancellationToken::new());
        assert!(matches!(outcome(same).await, ToolOutcome::Success(_)));
        let mut p = f.proposal("other-server");
        p.identity = identity("server-b", "read");
        f.register(p.identity.clone());
        let job = f.start(p, CancellationToken::new());
        let id = f.requested().await;
        f.broker.resolve(&id, ApprovalAction::Deny, false).unwrap();
        assert_eq!(outcome(job).await, ToolOutcome::Denied);
        let mut p = f.proposal("new-schema");
        p.identity.schema_fingerprint = Fingerprint("schema-v2".into());
        f.register(p.identity.clone());
        let job = f.start(p, CancellationToken::new());
        if source_wide {
            assert!(matches!(outcome(job).await, ToolOutcome::Success(_)));
            let mut future = f.proposal("future");
            future.identity = identity("server-a", "future-tool");
            f.register(future.identity.clone());
            assert!(matches!(
                outcome(f.start(future, CancellationToken::new())).await,
                ToolOutcome::Success(_)
            ));
        } else {
            let id = f.requested().await;
            assert_eq!(f.count(), 2);
            f.broker.resolve(&id, ApprovalAction::Deny, false).unwrap();
            assert_eq!(outcome(job).await, ToolOutcome::Denied);
        }
    }
}

#[tokio::test]
async fn persistent_scope_and_project_trust_are_not_conflated() {
    for scope in [Scope::Global, Scope::Project] {
        let mut f = Fixture::new(ApprovalMode::Ask, 64);
        if scope == Scope::Project {
            let snapshot =
                ConfigLoader::load(&f.paths, &Default::default(), &Default::default()).unwrap();
            TrustStore::new(&f.paths)
                .approve(&snapshot.project_id, &snapshot.project_digest)
                .unwrap();
            // Construct a broker after separately reviewing the original project digest.
            f = trusted_fixture(f);
        }
        let job = f.start(f.proposal("persist"), CancellationToken::new());
        let id = f.requested().await;
        f.broker
            .resolve(&id, ApprovalAction::AllowTool(scope), false)
            .unwrap();
        let result = outcome(job).await;
        if scope == Scope::Project {
            assert_eq!(result, ToolOutcome::Denied);
        } else {
            assert!(matches!(result, ToolOutcome::Success(_)));
        }
        let root = if scope == Scope::Project {
            &f.paths.project
        } else {
            &f.paths.global
        };
        assert!(root.join("permissions.toml").exists());
        let snapshot =
            ConfigLoader::load(&f.paths, &Default::default(), &Default::default()).unwrap();
        if scope == Scope::Project {
            assert!(!snapshot.project_trusted);
            assert!(snapshot.settings.permissions.grants.is_empty());
            TrustStore::new(&f.paths)
                .approve(&snapshot.project_id, &snapshot.project_digest)
                .unwrap();
        }
        let snapshot =
            ConfigLoader::load(&f.paths, &Default::default(), &Default::default()).unwrap();
        assert_eq!(snapshot.settings.permissions.grants.len(), 1);
        let before = f.count();
        f = trusted_fixture(f);
        assert!(matches!(
            outcome(f.start(f.proposal("after-reload"), CancellationToken::new())).await,
            ToolOutcome::Success(_)
        ));
        assert_eq!(f.count(), before + 1);
    }
}
fn trusted_fixture(mut f: Fixture) -> Fixture {
    let snapshot = ConfigLoader::load(&f.paths, &Default::default(), &Default::default()).unwrap();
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
        std::time::Duration::from_secs(2),
    )
    .unwrap();
    f.executor = std::sync::Arc::new(GuardedExecutor::new(f.broker.clone()));
    f.events = rx;
    f.register(identity("server-a", "read"));
    f
}

#[tokio::test]
async fn untrusted_project_cannot_gain_trust_from_allow_tool() {
    let mut f = Fixture::new(ApprovalMode::Ask, 64);
    std::fs::create_dir_all(&f.paths.project).unwrap();
    std::fs::write(
        f.paths.project.join("config.toml"),
        "approval_mode = 'dangerous'",
    )
    .unwrap();
    f = trusted_fixture(f); // Reload only: deliberately no TrustStore::approve.
    let job = f.start(f.proposal("untrusted"), CancellationToken::new());
    let id = f.requested().await;
    assert!(matches!(
        f.broker
            .resolve(&id, ApprovalAction::AllowTool(Scope::Project), false),
        Err(AppError::ProjectUntrusted)
    ));
    assert!(!f.paths.project.join("permissions.toml").exists());
    let snapshot = ConfigLoader::load(&f.paths, &Default::default(), &Default::default()).unwrap();
    assert!(!snapshot.project_trusted);
    f.broker.resolve(&id, ApprovalAction::Deny, false).unwrap();
    assert_eq!(outcome(job).await, ToolOutcome::Denied);
    assert_eq!(f.count(), 0);
}
