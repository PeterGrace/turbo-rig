#[path = "support/providers.rs"]
mod support;

use tokio_util::sync::CancellationToken;
use turbo_rig_core::config::Provider;
use turbo_rig_core::providers::{InventoryStatus, ProviderRegistry};
use turbo_rig_core::{ModelSelection, ProviderName};

fn configured(backend: &str, endpoint: &str) -> Provider {
    Provider {
        backend: backend.into(),
        endpoint: Some(endpoint.into()),
        credential: Some("KEY".into()),
        models: vec![],
    }
}

#[tokio::test]
async fn failed_provider_does_not_erase_healthy_inventory_or_selection_route() {
    let a = support::FakeServer::new(|request| {
        if request.starts_with("GET ") {
            (
                200,
                r#"{"data":[{"id":"fixture-coder","display_name":"Coder"}],"has_more":false}"#
                    .into(),
            )
        } else {
            (200, r#"{"id":"msg_1","type":"message","role":"assistant","content":[{"type":"text","text":"ok"}],"model":"fixture-coder","stop_reason":"end_turn","stop_sequence":null,"usage":{"input_tokens":1,"output_tokens":1}}"#.into())
        }
    });
    let b = support::FakeServer::new(|_| (401, "denied".into()));
    let mut config = support::snapshot();
    let name_a = ProviderName("a".into());
    let name_b = ProviderName("b".into());
    config
        .settings
        .providers
        .insert(name_a.clone(), configured("anthropic", &a.url()));
    config
        .settings
        .providers
        .insert(name_b.clone(), configured("gcp.gemini", &b.url()));
    let registry =
        ProviderRegistry::from_config_with_credentials(&config, |_| Some("fixture-secret".into()))
            .unwrap();
    let (healthy, failed) = tokio::join!(
        registry.list(&name_a, CancellationToken::new()),
        registry.list(&name_b, CancellationToken::new())
    );
    let healthy = healthy.unwrap();
    assert_eq!(
        healthy
            .entries
            .iter()
            .map(|m| m.id.as_str())
            .collect::<Vec<_>>(),
        ["fixture-coder"]
    );
    assert_eq!(
        failed.unwrap().status,
        InventoryStatus::AuthenticationFailed
    );
    registry
        .model(&ModelSelection {
            provider: name_a,
            model: "fixture-coder".into(),
        })
        .unwrap()
        .call(rig_core::completion::CompletionRequest::new("hello").max_tokens(10))
        .await
        .unwrap();
    let requests = a.wait_for_requests(2);
    assert!(requests[1].starts_with("POST /v1/messages "));
    assert!(requests[1].contains("\"model\":\"fixture-coder\""));
    assert!(
        requests[1]
            .to_ascii_lowercase()
            .contains("x-api-key: fixture-secret")
    );
    assert!(
        b.wait_for_requests(1)
            .iter()
            .all(|request| request.starts_with("GET "))
    );
}

#[tokio::test]
async fn gemini_completion_uses_native_model_route_and_header() {
    let server = support::FakeServer::new(|_| {
        (200, r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"ok"}]},"finishReason":"STOP","index":0}],"usageMetadata":{"promptTokenCount":1,"candidatesTokenCount":1,"totalTokenCount":2}}"#.into())
    });
    let mut config = support::snapshot();
    let name = ProviderName("gemini".into());
    config
        .settings
        .providers
        .insert(name.clone(), configured("gcp.gemini", &server.url()));
    let registry =
        ProviderRegistry::from_config_with_credentials(&config, |_| Some("fixture-secret".into()))
            .unwrap();
    registry
        .model(&ModelSelection {
            provider: name,
            model: "fixture-coder".into(),
        })
        .unwrap()
        .call("hello")
        .await
        .unwrap();
    let requests = server.wait_for_requests(1);
    assert!(requests[0].starts_with("POST /v1beta/models/fixture-coder:generateContent "));
    assert!(
        requests[0]
            .to_ascii_lowercase()
            .contains("x-goog-api-key: fixture-secret")
    );
}
