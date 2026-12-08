//! Configuration commands: scoped saves, trust approval, grant revocation, mode changes and
//! model listing, through the real runtime with fake providers and real files.
#[path = "support/runtime.rs"]
mod support;

use support::{FakeService, Harness, Setup, Step, selection};
use turbo_rig_core::{
    Fingerprint, ProviderName, RevokeTarget, RuntimeCommand, RuntimeEvent, Scope, ServerId,
    SettingsAction, SettingsError,
    approval::ApprovalMode,
    config::{Grant, McpServer, Origin, Permissions, SettingsPatch},
    providers::{InventoryOrigin, InventoryStatus, ModelEntry, ModelInventory},
};

fn setup(service: &FakeService) -> Setup {
    let mut setup = Setup::new(service);
    // Nothing from the environment: saved values are the effective ones.
    setup.selected = None;
    setup.env_mode = false;
    setup.models = vec![
        (selection("demo", "m1"), service.clone()),
        (selection("demo", "m2"), service.clone()),
    ];
    setup
}

fn provider_patch() -> SettingsPatch {
    let mut patch = SettingsPatch::default();
    patch.providers.insert(
        ProviderName("demo".into()),
        turbo_rig_core::config::Provider {
            backend: "openai".into(),
            endpoint: Some("https://example.com".into()),
            credential: None,
            models: vec!["m1".into(), "m2".into()],
        },
    );
    patch
}

async fn result(h: &mut Harness) -> (SettingsAction, Result<u64, SettingsError>) {
    match h
        .until(|e| matches!(e, RuntimeEvent::SettingsResult { .. }))
        .await
    {
        RuntimeEvent::SettingsResult { action, outcome } => (action, outcome),
        _ => unreachable!(),
    }
}

async fn save(
    h: &mut Harness,
    scope: Scope,
    patch: SettingsPatch,
    generation: u64,
) -> (SettingsAction, Result<u64, SettingsError>) {
    h.send(RuntimeCommand::SaveSettings {
        scope,
        patch,
        expected_generation: generation,
    })
    .await;
    result(h).await
}

fn choose(model: &str) -> SettingsPatch {
    SettingsPatch {
        selected_model: Some(selection("demo", model)),
        ..Default::default()
    }
}

#[tokio::test]
async fn global_save_reports_its_scope_and_the_effective_model_matches() {
    let service = FakeService::scripted([]);
    let mut h = Harness::start(setup(&service));
    let (action, outcome) = save(&mut h, Scope::Global, provider_patch(), 0).await;
    assert_eq!(
        (action, outcome),
        (SettingsAction::Save(Scope::Global), Ok(1))
    );
    let (_, outcome) = save(&mut h, Scope::Global, choose("m2"), 1).await;
    assert_eq!(outcome, Ok(2));
    let snapshot = h.handle.settings().await.unwrap();
    assert_eq!(
        snapshot.settings.selected_model,
        Some(selection("demo", "m2"))
    );
    assert_eq!(snapshot.origins.selected_model, Origin::Global);
    // The reload announced the same selection to the frontend.
    assert!(h.trace.iter().any(|e| matches!(
        e,
        RuntimeEvent::ModelsChanged { selected: Some(s), .. } if s.model == "m2"
    )));
}

#[tokio::test]
async fn a_failed_save_reports_the_reason_and_changes_nothing() {
    let service = FakeService::scripted([]);
    let mut h = Harness::start(setup(&service));
    let _ = save(&mut h, Scope::Global, provider_patch(), 0).await;
    h.trace.clear();
    // A stale generation, an external edit, and invalid content are each refused.
    let (_, outcome) = save(&mut h, Scope::Global, choose("m2"), 9).await;
    assert_eq!(outcome, Err(SettingsError::Conflict));
    std::fs::write(h.paths.global.join("config.toml"), "# edited elsewhere\n").unwrap();
    let (_, outcome) = save(&mut h, Scope::Global, choose("m2"), 1).await;
    assert_eq!(outcome, Err(SettingsError::Conflict));
    assert_eq!(
        std::fs::read_to_string(h.paths.global.join("config.toml")).unwrap(),
        "# edited elsewhere\n",
        "a refused save leaves the file alone"
    );
    // No success was reported and nothing was reloaded.
    assert!(
        !h.trace
            .iter()
            .any(|e| matches!(e, RuntimeEvent::ConfigReloaded { .. }))
    );
    assert_eq!(
        h.handle.settings().await.unwrap().settings.selected_model,
        None
    );
}

#[tokio::test]
async fn invalid_configuration_is_refused_before_writing() {
    let service = FakeService::scripted([]);
    let mut h = Harness::start(setup(&service));
    let mut patch = SettingsPatch::default();
    patch.servers.insert(
        ServerId("bad".into()),
        McpServer::Stdio {
            command: "tool".into(),
            args: vec![],
            enabled: true,
            auth: None,
            // A secret-shaped value is not an environment variable name.
            credential: Some("not-an-env-name".into()),
        },
    );
    let (_, outcome) = save(&mut h, Scope::Global, patch, 0).await;
    assert_eq!(outcome, Err(SettingsError::Invalid));
    assert!(!h.paths.global.join("mcp.json").exists());
}

#[tokio::test]
async fn project_saves_need_trust_and_apply_only_after_a_separate_approval() {
    let service = FakeService::scripted([]);
    let mut h = Harness::start(setup(&service));
    let _ = save(&mut h, Scope::Global, provider_patch(), 0).await;
    // Untrusted project: refused, never silently trusted.
    let (action, outcome) = save(&mut h, Scope::Project, choose("m2"), 1).await;
    assert_eq!(
        (action, outcome),
        (
            SettingsAction::Save(Scope::Project),
            Err(SettingsError::ProjectUntrusted)
        )
    );
    // The user approves the (empty) project as previewed.
    let digest = h.handle.settings().await.unwrap().project_digest;
    h.send(RuntimeCommand::ApproveProject { digest }).await;
    assert_eq!(
        result(&mut h).await,
        (SettingsAction::ApproveProject, Ok(2))
    );
    let (_, outcome) = save(&mut h, Scope::Project, choose("m2"), 2).await;
    assert_eq!(outcome, Ok(3));
    // The save suspended trust: the new value is previewed, not applied.
    let snapshot = h.handle.settings().await.unwrap();
    assert!(!snapshot.project_trusted);
    assert_eq!(snapshot.settings.selected_model, None);
    assert!(snapshot.unapplied_project.is_some());
    // A stale preview digest cannot approve changed files.
    h.send(RuntimeCommand::ApproveProject {
        digest: Fingerprint("stale".into()),
    })
    .await;
    assert_eq!(
        result(&mut h).await,
        (SettingsAction::ApproveProject, Err(SettingsError::Conflict))
    );
    h.send(RuntimeCommand::ApproveProject {
        digest: snapshot.project_digest,
    })
    .await;
    assert_eq!(result(&mut h).await.1, Ok(4));
    let snapshot = h.handle.settings().await.unwrap();
    assert_eq!(
        snapshot.settings.selected_model,
        Some(selection("demo", "m2"))
    );
    assert_eq!(snapshot.origins.selected_model, Origin::Project);
}

#[tokio::test]
async fn configuration_waits_for_no_turn_and_is_refused_during_one() {
    let service = FakeService::scripted([Step::partial_then_hang("working")]);
    let mut h = Harness::start(setup(&service));
    let _ = save(&mut h, Scope::Global, provider_patch(), 0).await;
    let _ = save(&mut h, Scope::Global, choose("m1"), 1).await;
    h.submit("go").await;
    h.until(|e| matches!(e, RuntimeEvent::TextDelta { .. }))
        .await;
    let (_, outcome) = save(&mut h, Scope::Global, choose("m2"), 2).await;
    assert_eq!(outcome, Err(SettingsError::Busy));
    h.send(RuntimeCommand::SetMode {
        mode: ApprovalMode::Auto,
        scope: Scope::Global,
        expected_generation: 2,
    })
    .await;
    assert_eq!(
        result(&mut h).await,
        (
            SettingsAction::SetMode(Scope::Global),
            Err(SettingsError::Busy)
        )
    );
    h.send(RuntimeCommand::Cancel).await;
    h.until(|e| matches!(e, RuntimeEvent::TurnFinished { .. }))
        .await;
    let (_, outcome) = save(&mut h, Scope::Global, choose("m2"), 2).await;
    assert_eq!(outcome, Ok(3), "accepted once the turn has ended");
}

#[tokio::test]
async fn revoking_a_grant_removes_exactly_that_grant() {
    let service = FakeService::scripted([]);
    let mut h = Harness::start(setup(&service));
    let keep = Grant {
        source_kind: "mcp".into(),
        source_id: "other".into(),
        tool: None,
        source_fingerprint: Fingerprint("f2".into()),
        schema_fingerprint: None,
    };
    let revoked = Grant {
        source_kind: "builtin".into(),
        source_id: "builtin".into(),
        tool: Some("shell".into()),
        source_fingerprint: Fingerprint("f1".into()),
        schema_fingerprint: Some(Fingerprint("s1".into())),
    };
    let (_, outcome) = save(
        &mut h,
        Scope::Global,
        SettingsPatch {
            permissions: Some(Permissions {
                dangerous: true,
                grants: vec![revoked.clone(), keep.clone()],
            }),
            ..Default::default()
        },
        0,
    )
    .await;
    assert_eq!(outcome, Ok(1));
    let revoke = |target, expected_generation| RuntimeCommand::RevokeGrant {
        target,
        scope: Scope::Global,
        expected_generation,
    };
    h.send(revoke(RevokeTarget::Grant(revoked.clone()), 1))
        .await;
    assert_eq!(
        result(&mut h).await,
        (SettingsAction::RevokeGrant(Scope::Global), Ok(2))
    );
    let permissions = h.handle.settings().await.unwrap().settings.permissions;
    assert_eq!(permissions.grants, vec![keep]);
    assert!(permissions.dangerous, "other entries are untouched");
    // Revoking it again finds nothing.
    h.send(revoke(RevokeTarget::Grant(revoked), 2)).await;
    assert_eq!(result(&mut h).await.1, Err(SettingsError::NotFound));
    // The dangerous flag has its own target, and the reload announces the new mode.
    h.send(revoke(RevokeTarget::Dangerous, 2)).await;
    assert_eq!(result(&mut h).await.1, Ok(3));
    assert!(
        !h.handle
            .settings()
            .await
            .unwrap()
            .settings
            .permissions
            .dangerous
    );
    assert!(h.trace.iter().any(|e| matches!(
        e,
        RuntimeEvent::ApprovalMode {
            dangerous: false,
            ..
        }
    )));
}

#[tokio::test]
async fn set_mode_persists_and_an_environment_override_wins() {
    let service = FakeService::scripted([]);
    let mut h = Harness::start(setup(&service));
    h.send(RuntimeCommand::SetMode {
        mode: ApprovalMode::Auto,
        scope: Scope::Global,
        expected_generation: 0,
    })
    .await;
    assert_eq!(result(&mut h).await.1, Ok(1));
    let snapshot = h.handle.settings().await.unwrap();
    assert_eq!(snapshot.settings.approval_mode, ApprovalMode::Auto);
    assert_eq!(snapshot.origins.approval_mode, Origin::Global);
    h.handle.shutdown().await.unwrap();

    let mut overridden = setup(&service);
    overridden.env_mode = true;
    let mut h = Harness::start(overridden);
    h.send(RuntimeCommand::SetMode {
        mode: ApprovalMode::Auto,
        scope: Scope::Global,
        expected_generation: 0,
    })
    .await;
    assert_eq!(result(&mut h).await.1, Ok(1));
    let snapshot = h.handle.settings().await.unwrap();
    assert_eq!(snapshot.settings.approval_mode, ApprovalMode::Ask);
    assert_eq!(
        snapshot.origins.approval_mode,
        Origin::Environment,
        "the file changed, the effective mode did not, and the origin says why"
    );
}

#[tokio::test]
async fn deleting_a_server_rewrites_mcp_json_and_drops_it() {
    let service = FakeService::scripted([]);
    let mut s = setup(&service);
    s.mcp = Some(
        r#"{"mcpServers":{"gone":{"transport":"stdio","command":"x","enabled":false},"kept":{"transport":"stdio","command":"y","enabled":false}}}"#
            .into(),
    );
    let mut h = Harness::start(s);
    let mut patch = SettingsPatch::default();
    patch.removed_servers.insert(ServerId("gone".into()));
    let (_, outcome) = save(&mut h, Scope::Global, patch, 0).await;
    assert_eq!(outcome, Ok(1));
    let servers: Vec<_> = h
        .handle
        .settings()
        .await
        .unwrap()
        .settings
        .servers
        .into_keys()
        .map(|s| s.0)
        .collect();
    assert_eq!(servers, vec!["kept".to_string()]);
}

#[tokio::test]
async fn refresh_models_reports_each_provider_on_its_own() {
    let service = FakeService::scripted([]);
    let mut s = setup(&service);
    s.inventories = vec![ModelInventory {
        provider: ProviderName("demo".into()),
        entries: vec![ModelEntry {
            id: "live-1".into(),
            completion: turbo_rig_core::providers::Capability::Supported,
            tools: turbo_rig_core::providers::Capability::Unknown,
        }],
        origin: InventoryOrigin::Cached,
        status: InventoryStatus::RequestFailed,
        refreshed_at: None,
    }];
    let mut h = Harness::start(s);
    h.send(RuntimeCommand::RefreshModels(ProviderName("demo".into())))
        .await;
    h.send(RuntimeCommand::RefreshModels(ProviderName("down".into())))
        .await;
    let mut seen = Vec::new();
    while seen.len() < 2 {
        if let RuntimeEvent::ModelInventory(inv) = h
            .until(|e| matches!(e, RuntimeEvent::ModelInventory(_)))
            .await
        {
            seen.push(inv);
        }
    }
    seen.sort_by(|a, b| a.provider.0.cmp(&b.provider.0));
    // A provider that fails keeps its cached list and a failure status; another that cannot
    // be reached at all is a failed request with nothing invented in its place.
    assert_eq!(seen[0].provider.0, "demo");
    assert_eq!(seen[0].origin, InventoryOrigin::Cached);
    assert_eq!(seen[0].entries[0].id, "live-1");
    assert_eq!(seen[0].status, InventoryStatus::RequestFailed);
    assert_eq!(seen[1].provider.0, "down");
    assert!(seen[1].entries.is_empty());
    assert_eq!(seen[1].status, InventoryStatus::RequestFailed);
}

#[tokio::test]
async fn a_command_prepared_before_a_save_is_stale_after_it() {
    let service = FakeService::scripted([]);
    let mut h = Harness::start(setup(&service));
    // Two commands prepared against the same generation: the first wins.
    let (_, first) = save(&mut h, Scope::Global, provider_patch(), 0).await;
    assert_eq!(first, Ok(1));
    let (_, second) = save(&mut h, Scope::Global, choose("m2"), 0).await;
    assert_eq!(
        second,
        Err(SettingsError::Conflict),
        "the generation never resets"
    );
    // A plain reload also moves the generation on.
    h.send(RuntimeCommand::ReloadConfig).await;
    let event = h
        .until(|e| matches!(e, RuntimeEvent::ConfigReloaded { .. }))
        .await;
    assert!(matches!(
        event,
        RuntimeEvent::ConfigReloaded { generation: 2 }
    ));
    let (_, outcome) = save(&mut h, Scope::Global, choose("m2"), 1).await;
    assert_eq!(outcome, Err(SettingsError::Conflict));
}

/// Why the dialog refuses to start leaving dangerous mode when both settings are the
/// project's: the first project write suspends trust, the second is refused, and approving
/// the project again re-arms what is left.
#[tokio::test]
async fn two_dangerous_project_settings_cannot_be_cleared_in_one_chain() {
    let service = FakeService::scripted([]);
    let mut s = setup(&service);
    s.env_mode = false;
    let mut h = Harness::start(s);
    let mut generation = 0;
    // Build the situation through the commands themselves, approving after each project write.
    async fn approve(h: &mut Harness) -> u64 {
        let digest = h.handle.settings().await.unwrap().project_digest;
        h.send(RuntimeCommand::ApproveProject { digest }).await;
        result(h).await.1.unwrap()
    }
    generation = approve(&mut h).await.max(generation);
    h.send(RuntimeCommand::SetMode {
        mode: ApprovalMode::Dangerous,
        scope: Scope::Project,
        expected_generation: generation,
    })
    .await;
    generation = result(&mut h).await.1.unwrap();
    generation = approve(&mut h).await.max(generation);
    let (_, outcome) = save(
        &mut h,
        Scope::Project,
        SettingsPatch {
            permissions: Some(Permissions {
                dangerous: true,
                grants: vec![],
            }),
            ..Default::default()
        },
        generation,
    )
    .await;
    generation = outcome.unwrap();
    generation = approve(&mut h).await.max(generation);
    let snapshot = h.handle.settings().await.unwrap();
    assert!(snapshot.project_trusted && snapshot.settings.permissions.dangerous);
    assert_eq!(snapshot.settings.approval_mode, ApprovalMode::Dangerous);

    // Step one succeeds and suspends the project, so nothing dangerous is in effect...
    h.send(RuntimeCommand::SetMode {
        mode: ApprovalMode::Ask,
        scope: Scope::Project,
        expected_generation: generation,
    })
    .await;
    generation = result(&mut h).await.1.unwrap();
    let snapshot = h.handle.settings().await.unwrap();
    assert!(!snapshot.project_trusted && !snapshot.settings.permissions.dangerous);
    // ...step two cannot be saved...
    h.send(RuntimeCommand::RevokeGrant {
        target: RevokeTarget::Dangerous,
        scope: Scope::Project,
        expected_generation: generation,
    })
    .await;
    assert_eq!(result(&mut h).await.1, Err(SettingsError::ProjectUntrusted));
    // ...and approving the project brings the flag back.
    approve(&mut h).await;
    assert!(
        h.handle
            .settings()
            .await
            .unwrap()
            .settings
            .permissions
            .dangerous
    );
}

/// Always-allow decisions save permission files through the gate and advance its generation
/// past the last reload. The next reload must still install a strictly newer generation than
/// anything a frontend has been shown, or the frontend would drop it as stale.
#[tokio::test]
async fn generations_stay_strictly_increasing_across_saved_grants_and_a_reload() {
    use turbo_rig_core::approval::ApprovalAction;
    let service = FakeService::scripted([
        Step::tool("c1", "read_file", serde_json::json!({"path": "a.txt"})),
        Step::tool(
            "c2",
            "shell",
            serde_json::json!({"command": "true", "cwd": "."}),
        ),
        Step::text("done"),
    ]);
    let mut h = Harness::start(Setup::new(&service));
    std::fs::write(h.project.join("a.txt"), "text\n").unwrap();
    let mut seen = vec![h.handle.settings().await.unwrap().generation];
    h.submit("go").await;
    for _ in 0..2 {
        let call = h.approval_request().await;
        h.resolve(&call, ApprovalAction::AllowTool(Scope::Global))
            .await;
    }
    h.until(|e| matches!(e, RuntimeEvent::TurnFinished { .. }))
        .await;
    let after_grants = h.handle.settings().await.unwrap();
    assert_eq!(after_grants.settings.permissions.grants.len(), 2);
    seen.push(after_grants.generation);
    // A save through the frontend's generation reloads from disk.
    let (_, outcome) = save(
        &mut h,
        Scope::Global,
        provider_patch(),
        after_grants.generation,
    )
    .await;
    let reloaded = outcome.expect("the save at the shown generation is accepted");
    let settled = h.handle.settings().await.unwrap().generation;
    seen.extend([reloaded, settled]);
    assert!(
        seen[0] < seen[1] && seen[1] < seen[2] && seen[2] == seen[3],
        "generations must strictly increase and settle: {seen:?}"
    );
    // The same holds for a new session and a plain reload.
    h.send(RuntimeCommand::NewSession).await;
    h.until(|e| matches!(e, RuntimeEvent::SessionReset)).await;
    assert!(h.handle.settings().await.unwrap().generation > settled);
}
