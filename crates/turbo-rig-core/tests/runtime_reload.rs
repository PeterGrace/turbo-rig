#[path = "support/runtime.rs"]
mod support;

use support::{FakeService, Harness, Setup};
use turbo_rig_core::{ModelSelection, ProviderName, RuntimeCommand, RuntimeEvent};

fn choice(model: &str) -> ModelSelection {
    ModelSelection {
        provider: ProviderName("demo".into()),
        model: model.into(),
    }
}

fn write_models(h: &Harness, models: &str) {
    std::fs::write(
        h.paths.global.join("config.toml"),
        format!("[providers.demo]\nbackend = 'openai'\nendpoint = 'https://example.com'\nmodels = [{models}]\n"),
    )
    .unwrap();
}

#[tokio::test]
async fn reload_and_new_session_announce_the_effective_models() {
    let service = FakeService::scripted([]);
    let mut h = Harness::start(Setup::new(&service));
    write_models(&h, "'a', 'b'");
    h.send(RuntimeCommand::ReloadConfig).await;
    let event = h
        .until(|e| matches!(e, RuntimeEvent::ModelsChanged { .. }))
        .await;
    let RuntimeEvent::ModelsChanged { models, selected } = event else {
        unreachable!()
    };
    assert_eq!(models, vec![choice("a"), choice("b")]);
    assert_eq!(selected.map(|s| s.model), Some("m1".to_string()));
    h.until(|e| matches!(e, RuntimeEvent::ConfigReloaded { .. }))
        .await;
    // Removing a model is announced the same way, on a new session too.
    write_models(&h, "'b'");
    h.send(RuntimeCommand::NewSession).await;
    let event = h
        .until(|e| matches!(e, RuntimeEvent::ModelsChanged { .. }))
        .await;
    let RuntimeEvent::ModelsChanged { models, .. } = event else {
        unreachable!()
    };
    assert_eq!(models, vec![choice("b")]);
    h.until(|e| matches!(e, RuntimeEvent::SessionReset)).await;
}
