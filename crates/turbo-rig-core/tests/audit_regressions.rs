#[path = "support/providers.rs"]
mod support;

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use turbo_rig_core::config::Provider;
use turbo_rig_core::providers::{InventoryStatus, ProviderRegistry};
use turbo_rig_core::{ModelSelection, ProviderName};

fn configured(backend: &str, endpoint: &str, key: bool) -> Provider {
    Provider {
        backend: backend.into(),
        endpoint: Some(endpoint.into()),
        credential: key.then(|| "KEY".into()),
        models: vec![],
    }
}

#[tokio::test]
async fn known_gemini_embedding_is_not_selectable() {
    let server = support::FakeServer::new(|_| {
        (
            200,
            r#"{"models":[{"name":"models/gemini-embedding-001"},{"name":"models/fixture-chat"}]}"#
                .into(),
        )
    });
    let mut config = support::snapshot();
    let name = ProviderName("gemini".into());
    config
        .settings
        .providers
        .insert(name.clone(), configured("gcp.gemini", &server.url(), true));
    let registry =
        ProviderRegistry::from_config_with_credentials(&config, |_| Some("fixture-secret".into()))
            .unwrap();
    let list = registry
        .list(&name, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        list.entries
            .iter()
            .map(|m| m.id.as_str())
            .collect::<Vec<_>>(),
        ["fixture-chat"]
    );
    assert!(
        registry
            .model(&ModelSelection {
                provider: name,
                model: "gemini-embedding-001".into()
            })
            .is_err()
    );
}

#[tokio::test]
async fn malformed_anthropic_continuation_preserves_prior_cache() {
    for cursor in ["", ",\"last_id\":\"\""] {
        let step = Arc::new(AtomicUsize::new(0));
        let seen = step.clone();
        let cursor = cursor.to_owned();
        let server = support::FakeServer::new(move |_| {
            if seen.fetch_add(1, Ordering::SeqCst) == 0 {
                (
                    200,
                    r#"{"data":[{"id":"good","display_name":"Good"}],"has_more":false}"#.into(),
                )
            } else {
                (
                    200,
                    format!(
                        "{{\"data\":[{{\"id\":\"bad\",\"display_name\":\"Bad\"}}],\"has_more\":true{cursor}}}"
                    ),
                )
            }
        });
        let mut config = support::snapshot();
        let name = ProviderName("a".into());
        config
            .settings
            .providers
            .insert(name.clone(), configured("anthropic", &server.url(), true));
        let registry = ProviderRegistry::from_config_with_credentials(&config, |_| {
            Some("fixture-secret".into())
        })
        .unwrap();
        assert_eq!(
            registry
                .list(&name, CancellationToken::new())
                .await
                .unwrap()
                .status,
            InventoryStatus::Ready
        );
        let stale = registry
            .list(&name, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(stale.status, InventoryStatus::InvalidInventory);
        assert_eq!(stale.entries[0].id, "good");
    }
}

#[tokio::test]
async fn unlisted_openai_model_can_still_be_selected_after_refresh() {
    let server =
        support::FakeServer::new(|_| (200, r#"{"data":[{"id":"first"}],"has_more":true}"#.into()));
    let mut config = support::snapshot();
    let name = ProviderName("local".into());
    config
        .settings
        .providers
        .insert(name.clone(), configured("llamacpp", &server.url(), false));
    let registry = ProviderRegistry::from_config(&config).unwrap();
    assert_eq!(
        registry
            .list(&name, CancellationToken::new())
            .await
            .unwrap()
            .status,
        InventoryStatus::Ready
    );
    assert!(
        registry
            .model(&ModelSelection {
                provider: name,
                model: "second".into()
            })
            .is_ok()
    );
}

#[tokio::test]
async fn completion_error_never_returns_provider_response_secrets() {
    let server = support::FakeServer::new(|_| (401, "fixture-secret".into()));
    let mut config = support::snapshot();
    let name = ProviderName("a".into());
    config
        .settings
        .providers
        .insert(name.clone(), configured("anthropic", &server.url(), true));
    let registry =
        ProviderRegistry::from_config_with_credentials(&config, |_| Some("fixture-secret".into()))
            .unwrap();
    let err = registry
        .model(&ModelSelection {
            provider: name,
            model: "fixture".into(),
        })
        .unwrap()
        .call(rig_core::completion::CompletionRequest::new("hello").max_tokens(100))
        .await
        .unwrap_err();
    assert!(server.wait_for_requests(1)[0].starts_with("POST /v1/messages "));
    assert!(!format!("{err}").contains("fixture-secret"));
    assert!(!format!("{err:?}").contains("fixture-secret"));
}

#[tokio::test]
async fn successful_http_error_envelope_does_not_expose_response_secret() {
    let server = support::FakeServer::new(|_| {
        (200, r#"{"type":"error","error":{"type":"authentication_error","message":"fixture-secret"}}"#.into())
    });
    let mut config = support::snapshot();
    let name = ProviderName("a".into());
    config
        .settings
        .providers
        .insert(name.clone(), configured("anthropic", &server.url(), true));
    let registry =
        ProviderRegistry::from_config_with_credentials(&config, |_| Some("fixture-secret".into()))
            .unwrap();
    let error = registry
        .model(&ModelSelection {
            provider: name,
            model: "fixture".into(),
        })
        .unwrap()
        .call(rig_core::completion::CompletionRequest::new("hello").max_tokens(100))
        .await
        .unwrap_err();
    assert!(!format!("{error}").contains("fixture-secret"));
    assert!(!format!("{error:?}").contains("fixture-secret"));
}

#[tokio::test]
async fn successful_response_with_short_key_and_optional_error_is_preserved() {
    let server = support::FakeServer::new(|_| {
        (200, r#"{"id":"chat-1","object":"chat.completion","created":1,"model":"fixture","choices":[{"index":0,"message":{"role":"assistant","content":"a"},"finish_reason":"stop"}],"error":"","usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}"#.into())
    });
    let mut config = support::snapshot();
    let name = ProviderName("z".into());
    config
        .settings
        .providers
        .insert(name.clone(), configured("llamacpp", &server.url(), true));
    let registry =
        ProviderRegistry::from_config_with_credentials(&config, |_| Some("a".into())).unwrap();
    registry
        .model(&ModelSelection {
            provider: name,
            model: "fixture".into(),
        })
        .unwrap()
        .call("hello")
        .await
        .unwrap();
}

#[tokio::test]
async fn escaped_stream_error_and_secret_response_header_are_redacted() {
    let server = support::FakeServer::new(|_| {
        (
            200,
            r#"data: {"error":{"message":"\u0066ixture-secret"}}

"#
            .into(),
        )
    });
    let mut config = support::snapshot();
    let name = ProviderName("local".into());
    config
        .settings
        .providers
        .insert(name.clone(), configured("llamacpp", &server.url(), true));
    let registry =
        ProviderRegistry::from_config_with_credentials(&config, |_| Some("fixture-secret".into()))
            .unwrap();
    let model = registry
        .model(&ModelSelection {
            provider: name,
            model: "fixture".into(),
        })
        .unwrap();
    let error = model.stream("hello").unwrap().finish().await.unwrap_err();
    assert!(!format!("{error}").contains("fixture-secret"));
    assert!(!format!("{error:?}").contains("fixture-secret"));
    assert!(server.wait_for_requests(1)[0].starts_with("POST /chat/completions "));
}

#[tokio::test]
async fn streaming_success_with_short_key_and_matching_output_is_preserved() {
    let server = support::FakeServer::new(|_| {
        (200, "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"fixture\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"a\"},\"finish_reason\":null}]}\n\ndata: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"fixture\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n".into())
    });
    let mut config = support::snapshot();
    let name = ProviderName("z".into());
    config
        .settings
        .providers
        .insert(name.clone(), configured("llamacpp", &server.url(), true));
    let registry =
        ProviderRegistry::from_config_with_credentials(&config, |_| Some("a".into())).unwrap();
    let model = registry
        .model(&ModelSelection {
            provider: name,
            model: "fixture".into(),
        })
        .unwrap();
    model.stream("hello").unwrap().finish().await.unwrap();
}

#[tokio::test]
async fn streaming_error_envelope_does_not_expose_credential() {
    let server = support::FakeServer::new(|_| {
        (200, "data: {\"type\":\"error\",\"error\":{\"type\":\"authentication_error\",\"message\":\"fixture-secret\"}}\n\n".into())
    });
    let mut config = support::snapshot();
    let name = ProviderName("a".into());
    config
        .settings
        .providers
        .insert(name.clone(), configured("anthropic", &server.url(), true));
    let registry =
        ProviderRegistry::from_config_with_credentials(&config, |_| Some("fixture-secret".into()))
            .unwrap();
    let model = registry
        .model(&ModelSelection {
            provider: name,
            model: "fixture".into(),
        })
        .unwrap();
    let error = model
        .stream(rig_core::completion::CompletionRequest::new("hello").max_tokens(100))
        .unwrap()
        .finish()
        .await
        .unwrap_err();
    assert!(!format!("{error}").contains("fixture-secret"));
    assert!(!format!("{error:?}").contains("fixture-secret"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn simultaneous_refresh_for_same_alias_is_serialized() {
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let server = support::FakeServer::new(move |_| {
        let n = count.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            entered_tx.send(()).unwrap();
            let _ = release_rx.recv_timeout(Duration::from_secs(2));
        }
        (200, format!("{{\"data\":[{{\"id\":\"model-{n}\"}}]}}"))
    });
    let mut config = support::snapshot();
    let name = ProviderName("local".into());
    config
        .settings
        .providers
        .insert(name.clone(), configured("llamacpp", &server.url(), false));
    let registry = ProviderRegistry::from_config(&config).unwrap();
    let first = registry.list(&name, CancellationToken::new());
    let second = async {
        tokio::task::spawn_blocking(move || {
            entered_rx.recv_timeout(Duration::from_secs(1)).unwrap()
        })
        .await
        .unwrap();
        let second = registry.list(&name, CancellationToken::new());
        tokio::pin!(second);
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut second)
                .await
                .is_err()
        );
        release_tx.send(()).unwrap();
        second.await.unwrap()
    };
    let (first, second) = tokio::join!(first, second);
    assert_eq!(first.unwrap().entries[0].id, "model-0");
    assert_eq!(second.entries[0].id, "model-1");
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    let cached = registry.list(&name, cancelled).await.unwrap();
    assert_eq!(cached.entries[0].id, "model-1");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}
