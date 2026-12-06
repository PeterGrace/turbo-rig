#[path = "support/providers.rs"]
mod support;

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tokio_util::sync::CancellationToken;
use turbo_rig_core::ProviderName;
use turbo_rig_core::config::Provider;
use turbo_rig_core::providers::{Capability, InventoryOrigin, InventoryStatus, ProviderRegistry};

fn provider(backend: &str, endpoint: &str) -> Provider {
    Provider {
        backend: backend.into(),
        endpoint: Some(endpoint.into()),
        credential: None,
        models: vec!["manual-only".into()],
    }
}

#[tokio::test]
async fn native_provider_pages_are_isolated_and_cache_failures() {
    let failing = Arc::new(AtomicBool::new(false));
    let failure = failing.clone();
    let a = support::FakeServer::new(move |request| {
        if failure.load(Ordering::SeqCst) {
            return (401, "private response".into());
        }
        if request.contains("after_id=first") {
            (
                200,
                r#"{"data":[{"id":"second","display_name":"Second"}],"has_more":false}"#.into(),
            )
        } else {
            (200, r#"{"data":[{"id":"first","display_name":"First"}],"has_more":true,"last_id":"first"}"#.into())
        }
    });
    let b = support::FakeServer::new(|request| {
        if request.contains("pageToken=next") {
            (200, r#"{"models":[{"name":"models/other"}]}"#.into())
        } else {
            (
                200,
                r#"{"models":[{"name":"models/fixture-coder"}],"nextPageToken":"next"}"#.into(),
            )
        }
    });
    let mut config = support::snapshot();
    let name_a = ProviderName("a".into());
    let name_b = ProviderName("b".into());
    let mut pa = provider("anthropic", &a.url());
    pa.credential = Some("A_KEY".into());
    let mut pb = provider("gcp.gemini", &b.url());
    pb.credential = Some("B_KEY".into());
    config.settings.providers.insert(name_a.clone(), pa);
    config.settings.providers.insert(name_b.clone(), pb);
    let registry =
        ProviderRegistry::from_config_with_credentials(&config, |_| Some("test-key".into()))
            .unwrap();
    let (a_list, b_list) = tokio::join!(
        registry.list(&name_a, CancellationToken::new()),
        registry.list(&name_b, CancellationToken::new())
    );
    let a_list = a_list.unwrap();
    let b_list = b_list.unwrap();
    assert_eq!(a_list.status, InventoryStatus::Ready);
    assert_eq!(
        a_list
            .entries
            .iter()
            .map(|m| m.id.as_str())
            .collect::<Vec<_>>(),
        ["first", "second"]
    );
    assert_eq!(
        b_list
            .entries
            .iter()
            .map(|m| m.id.as_str())
            .collect::<Vec<_>>(),
        ["fixture-coder", "other"]
    );
    assert_eq!(a_list.entries[0].tools, Capability::Unknown);
    failing.store(true, Ordering::SeqCst);
    let stale = registry
        .list(&name_a, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(stale.origin, InventoryOrigin::Cached);
    assert_eq!(stale.status, InventoryStatus::AuthenticationFailed);
    assert_eq!(stale.entries.len(), 2);
    assert_eq!(b_list.status, InventoryStatus::Ready);
    let a_requests = a.wait_for_requests(3);
    let b_requests = b.wait_for_requests(2);
    assert!(a_requests[0].starts_with("GET /v1/models "));
    assert!(a_requests[1].contains("after_id=first"));
    assert!(
        a_requests[0]
            .to_ascii_lowercase()
            .contains("x-api-key: test-key")
    );
    assert!(b_requests[0].starts_with("GET /v1beta/models?"));
    assert!(
        b_requests[0]
            .to_ascii_lowercase()
            .contains("x-goog-api-key: test-key")
    );
    assert!(b_requests[1].contains("pageToken=next"));
}

#[tokio::test]
async fn unsupported_discovery_retains_explicit_manual_models() {
    let mut config = support::snapshot();
    let name = ProviderName("azure-instance".into());
    let mut value = provider("azure.openai", "https://example.com");
    value.credential = Some("KEY".into());
    config.settings.providers.insert(name.clone(), value);
    let registry =
        ProviderRegistry::from_config_with_credentials(&config, |_| Some("fixture".into()))
            .unwrap();
    let inventory = registry
        .list(&name, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(inventory.origin, InventoryOrigin::Manual);
    assert_eq!(inventory.status, InventoryStatus::DiscoveryUnsupported);
    assert_eq!(inventory.entries[0].id, "manual-only");
}

#[tokio::test]
async fn rejects_cycles_and_conflicting_ids_without_caching_partial_pages() {
    for conflict in [false, true] {
        let server = support::FakeServer::new(move |request| {
            if request.contains("after_id=first") {
                if conflict {
                    (
                        200,
                        r#"{"data":[{"id":"first","display_name":"Changed"}],"has_more":false}"#
                            .into(),
                    )
                } else {
                    (
                        200,
                        r#"{"data":[],"has_more":true,"last_id":"first"}"#.into(),
                    )
                }
            } else {
                (200, r#"{"data":[{"id":"first","display_name":"Original"}],"has_more":true,"last_id":"first"}"#.into())
            }
        });
        let mut config = support::snapshot();
        let name = ProviderName("a".into());
        let mut value = provider("anthropic", &server.url());
        value.credential = Some("KEY".into());
        config.settings.providers.insert(name.clone(), value);
        let registry =
            ProviderRegistry::from_config_with_credentials(&config, |_| Some("fixture".into()))
                .unwrap();
        let inventory = registry
            .list(&name, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(inventory.status, InventoryStatus::InvalidInventory);
        assert!(inventory.entries.is_empty());
    }
}

#[tokio::test]
async fn noncompletion_types_are_filtered_and_unknown_tools_remain_unknown() {
    let server = support::FakeServer::new(|_| {
        (200, r#"{"data":[{"id":"chat","type":"chat"},{"id":"embed","type":"embedding"},{"id":"uncertain","type":"base"}]}"#.into())
    });
    let mut config = support::snapshot();
    let name = ProviderName("local".into());
    config
        .settings
        .providers
        .insert(name.clone(), provider("llamacpp", &server.url()));
    let registry = ProviderRegistry::from_config(&config).unwrap();
    let inventory = registry
        .list(&name, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        inventory
            .entries
            .iter()
            .map(|m| m.id.as_str())
            .collect::<Vec<_>>(),
        ["chat", "uncertain"]
    );
    assert_eq!(inventory.entries[0].completion, Capability::Supported);
    assert_eq!(inventory.entries[0].tools, Capability::Unknown);
    assert_eq!(inventory.entries[1].completion, Capability::Unknown);
    assert!(
        registry
            .model(&turbo_rig_core::ModelSelection {
                provider: name,
                model: "embed".into()
            })
            .is_err()
    );
}

#[tokio::test]
async fn provider_cannot_echo_credential_into_model_metadata() {
    let server = support::FakeServer::new(|_| {
        (200, r#"{"data":[{"id":"fixture-secret","display_name":"fixture-secret"}],"has_more":false}"#.into())
    });
    let mut config = support::snapshot();
    let name = ProviderName("a".into());
    let mut value = provider("anthropic", &server.url());
    value.credential = Some("KEY".into());
    config.settings.providers.insert(name.clone(), value);
    let registry =
        ProviderRegistry::from_config_with_credentials(&config, |_| Some("fixture-secret".into()))
            .unwrap();
    let inventory = registry
        .list(&name, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(inventory.status, InventoryStatus::InvalidInventory);
    assert!(!format!("{inventory:?}").contains("fixture-secret"));
}

#[tokio::test]
async fn oversized_listing_is_rejected_without_partial_cache() {
    let server = support::FakeServer::new(|_| {
        (
            200,
            format!(
                "{{\"data\":[],\"padding\":\"{}\"}}",
                "x".repeat(2 * 1024 * 1024)
            ),
        )
    });
    let mut config = support::snapshot();
    let name = ProviderName("local".into());
    config
        .settings
        .providers
        .insert(name.clone(), provider("llamacpp", &server.url()));
    let registry = ProviderRegistry::from_config(&config).unwrap();
    let inventory = registry
        .list(&name, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(inventory.status, InventoryStatus::RequestFailed);
    assert!(inventory.entries.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn in_flight_cancellation_and_deadline_are_bounded() {
    for cancel_request in [true, false] {
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let server = support::FakeServer::new(move |_| {
            let _ = release_rx.recv_timeout(std::time::Duration::from_secs(3));
            (200, r#"{"data":[]}"#.into())
        });
        let mut config = support::snapshot();
        config.settings.limits.provider_request = std::time::Duration::from_millis(50);
        let name = ProviderName("local".into());
        config
            .settings
            .providers
            .insert(name.clone(), provider("llamacpp", &server.url()));
        let registry = ProviderRegistry::from_config(&config).unwrap();
        let cancel = CancellationToken::new();
        let future = registry.list(&name, cancel.clone());
        let trigger = async {
            if cancel_request {
                tokio::task::spawn_blocking(move || {
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
                    while server.requests.lock().unwrap().is_empty() {
                        assert!(std::time::Instant::now() < deadline);
                        std::thread::yield_now();
                    }
                    cancel.cancel();
                    server
                })
                .await
                .unwrap()
            } else {
                server
            }
        };
        let (result, server) = tokio::join!(future, trigger);
        assert_eq!(
            result.unwrap().status,
            if cancel_request {
                InventoryStatus::Cancelled
            } else {
                InventoryStatus::TimedOut
            }
        );
        let _ = release_tx.send(());
        drop(server);
    }
}

#[tokio::test]
async fn cancelled_listing_does_not_send_request() {
    let server = support::FakeServer::new(|_| (200, "{}".into()));
    let mut config = support::snapshot();
    let name = ProviderName("local".into());
    config
        .settings
        .providers
        .insert(name.clone(), provider("llamacpp", &server.url()));
    let registry = ProviderRegistry::from_config(&config).unwrap();
    let cancel = CancellationToken::new();
    cancel.cancel();
    let inventory = registry.list(&name, cancel).await.unwrap();
    assert_eq!(inventory.status, InventoryStatus::Cancelled);
    assert!(server.requests.lock().unwrap().is_empty());
}
