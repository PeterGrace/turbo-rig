#[path = "support/providers.rs"]
mod support;

use rig_core::providers::registry::{Format, ProviderId};
use tokio_util::sync::CancellationToken;
use turbo_rig_core::config::Provider;
use turbo_rig_core::providers::{DiscoveryStrategy, InventoryStatus, ProviderRegistry, strategy};
use turbo_rig_core::{ModelSelection, ProviderName};

fn local(endpoint: &str) -> Provider {
    Provider {
        backend: "llamacpp".into(),
        endpoint: Some(endpoint.into()),
        credential: None,
        models: vec!["example".into()],
    }
}

#[test]
fn registry_table_covers_every_rig_selection_and_declares_noncompletion() {
    use DiscoveryStrategy::{
        Anthropic as A, Gemini as G, Manual as M, Ollama as O, OpenAi as P, UnsupportedAuth as U,
    };
    let rows = [
        ("openai/openai", P),
        ("azure.openai/openai", M),
        ("deepseek/openai", P),
        ("groq/openai", P),
        ("hyperbolic/openai", P),
        ("mira/openai", P),
        ("perplexity/openai", P),
        ("together/openai", P),
        ("huggingface/openai", P),
        ("llamacpp/openai", P),
        ("mistral/openai", P),
        ("openrouter/openai", P),
        ("venice/openai", P),
        ("doubleword/openai", P),
        ("zai/openai", P),
        ("minimax/openai", P),
        ("moonshot/openai", P),
        ("xiaomimimo/openai", P),
        ("cohere/openai", P),
        ("ollama/openai", O),
        ("opencode/openai", P),
        ("opencode-go/openai", P),
        ("xai/openai", P),
        ("chatgpt/openai", U),
        ("copilot/openai", U),
        ("anthropic/anthropic", A),
        ("zai/anthropic", A),
        ("minimax/anthropic", A),
        ("moonshot/anthropic", A),
        ("xiaomimimo/anthropic", A),
        ("ollama/anthropic", O),
        ("opencode/anthropic", M),
        ("opencode-go/anthropic", M),
        ("gcp.gemini/gemini", G),
    ];
    let mut actual = ProviderId::all()
        .map(|id| format!("{}/{}", id.vendor(), id.format().unwrap()))
        .collect::<Vec<_>>();
    let mut expected = rows
        .iter()
        .map(|(id, _)| id.to_string())
        .collect::<Vec<_>>();
    actual.sort();
    expected.sort();
    assert_eq!(actual, expected);
    for (name, expected) in rows {
        let id = ProviderId::resolve(name).unwrap();
        assert_eq!(strategy(id), expected, "{name}");
        assert!(id.config("").is_some());
    }
    assert!(ProviderId::resolve("ollama").is_err());
    assert_eq!(
        ProviderId::resolve("gcp.gemini").unwrap().format(),
        Some(Format::Gemini)
    );
    for id in [
        "voyageai",
        "aws_bedrock",
        "vertexai",
        "gemini-grpc",
        "candle",
    ] {
        assert!(ProviderId::catalog(id).is_some(), "{id}");
        assert!(ProviderId::resolve(id).is_err(), "{id}");
    }
}

#[tokio::test]
async fn selected_completion_uses_only_its_alias_endpoint_and_model() {
    let a = support::FakeServer::new(|_| {
        (200, r#"{"id":"chatcmpl-1","object":"chat.completion","created":1,"model":"fixture","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}"#.into())
    });
    let b = support::FakeServer::new(|_| (500, "wrong endpoint".into()));
    let mut config = support::snapshot();
    config
        .settings
        .providers
        .insert(ProviderName("a".into()), local(&a.url()));
    config
        .settings
        .providers
        .insert(ProviderName("b".into()), local(&b.url()));
    let registry = ProviderRegistry::from_config(&config).unwrap();
    let model = registry
        .model(&ModelSelection {
            provider: ProviderName("a".into()),
            model: "selected-model".into(),
        })
        .unwrap();
    model.call("hello").await.unwrap();
    let request = &a.wait_for_requests(1)[0];
    assert!(request.starts_with("POST /chat/completions "), "{request}");
    assert!(request.contains("\"model\":\"selected-model\""));
    assert!(b.requests.lock().unwrap().is_empty());
    assert!(
        registry
            .model(&ModelSelection {
                provider: ProviderName("missing".into()),
                model: "example".into()
            })
            .is_err()
    );
}

#[tokio::test]
async fn native_ollama_listing_and_compatible_completion_use_daemon_base() {
    let server = support::FakeServer::new(|request| {
        if request.starts_with("GET /api/tags ") {
            (
                200,
                r#"{"models":[{"name":"local","model":"local"}]}"#.into(),
            )
        } else {
            (200, r#"{"id":"x","object":"chat.completion","created":1,"model":"local","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}"#.into())
        }
    });
    let mut config = support::snapshot();
    let name = ProviderName("ollama".into());
    config.settings.providers.insert(
        name.clone(),
        Provider {
            backend: "ollama/openai".into(),
            ..local(&server.url())
        },
    );
    let registry = ProviderRegistry::from_config(&config).unwrap();
    let inventory = registry
        .list(&name, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(inventory.status, InventoryStatus::Ready);
    assert_eq!(inventory.entries[0].id, "local");
    registry
        .model(&ModelSelection {
            provider: name,
            model: "local".into(),
        })
        .unwrap()
        .call("hello")
        .await
        .unwrap();
    let requests = server.wait_for_requests(2);
    assert!(requests[0].starts_with("GET /api/tags "));
    assert!(requests[1].starts_with("POST /v1/chat/completions "));
}

#[tokio::test]
async fn native_ollama_completion_uses_api_chat() {
    let server = support::FakeServer::new(|_| {
        (200, r#"{"model":"local","created_at":"2026-01-01T00:00:00Z","message":{"role":"assistant","content":"ok"},"done":true,"done_reason":"stop","prompt_eval_count":1,"eval_count":1}"#.into())
    });
    let mut config = support::snapshot();
    let name = ProviderName("local".into());
    config.settings.providers.insert(
        name.clone(),
        Provider {
            backend: "ollama/native".into(),
            ..local(&server.url())
        },
    );
    let registry = ProviderRegistry::from_config(&config).unwrap();
    registry
        .model(&ModelSelection {
            provider: name,
            model: "local".into(),
        })
        .unwrap()
        .call("hello")
        .await
        .unwrap();
    let requests = server.wait_for_requests(1);
    assert!(requests[0].starts_with("POST /api/chat "));
    assert!(requests[0].contains("\"model\":\"local\""));
}

#[tokio::test]
async fn missing_credentials_are_isolated_and_subscription_auth_is_explicit() {
    let mut config = support::snapshot();
    let missing = ProviderName("missing-key".into());
    let good = ProviderName("present-key".into());
    let subscription = ProviderName("subscription".into());
    let keyed = |reference: &str| Provider {
        backend: "anthropic".into(),
        endpoint: None,
        credential: Some(reference.into()),
        models: vec![],
    };
    config
        .settings
        .providers
        .insert(missing.clone(), keyed("MISSING"));
    config
        .settings
        .providers
        .insert(good.clone(), keyed("PRESENT"));
    config.settings.providers.insert(
        subscription.clone(),
        Provider {
            backend: "chatgpt".into(),
            endpoint: None,
            credential: Some("PRESENT".into()),
            models: vec![],
        },
    );
    let copilot = ProviderName("copilot".into());
    config.settings.providers.insert(
        copilot.clone(),
        Provider {
            backend: "copilot".into(),
            endpoint: None,
            credential: None,
            models: vec![],
        },
    );
    let registry = ProviderRegistry::from_config_with_credentials(&config, |name| {
        (name == "PRESENT").then(|| "fixture-secret".into())
    })
    .unwrap();
    assert_eq!(
        registry
            .list(&missing, CancellationToken::new())
            .await
            .unwrap()
            .status,
        InventoryStatus::MissingCredential
    );
    assert_eq!(
        registry
            .list(&subscription, CancellationToken::new())
            .await
            .unwrap()
            .status,
        InventoryStatus::UnsupportedAuth
    );
    assert_eq!(
        registry
            .list(&copilot, CancellationToken::new())
            .await
            .unwrap()
            .status,
        InventoryStatus::UnsupportedAuth
    );
    assert!(
        registry
            .model(&ModelSelection {
                provider: missing,
                model: "x".into()
            })
            .is_err()
    );
    let model = registry
        .model(&ModelSelection {
            provider: good,
            model: "x".into(),
        })
        .unwrap();
    assert!(!format!("{model:?}").contains("fixture-secret"));
}
