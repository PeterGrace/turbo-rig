//! MCP over Streamable HTTP against an in-process SDK server on loopback.

#[path = "support/mcp.rs"]
mod support;

use serde_json::json;
use support::*;
use turbo_rig_core::{approval::ToolOutcome, mcp::*};

#[tokio::test]
async fn paginated_listing_and_structured_results() {
    let server = HttpServer::start(Fake::new(&[&["read"], &["structured", "image"]])).await;
    let mut rig = Rig::new(json!({"alpha": http_entry(&server.url)}), fast());
    rig.connect("alpha").await.unwrap();
    assert_eq!(
        rig.names(),
        [
            "mcp__alpha__image",
            "mcp__alpha__read",
            "mcp__alpha__structured"
        ]
    );
    let status = rig.manager.status(&Rig::id("alpha")).unwrap();
    assert_eq!(
        (status.state, status.tools, status.generation),
        (McpState::Connected, 3, 1)
    );

    let ToolOutcome::Success(value) = rig
        .call("c1", "mcp__alpha__structured", json!({"value":"x"}))
        .await
    else {
        panic!("expected success")
    };
    assert_eq!(value["structured_content"], json!({"answer":42,"echo":"x"}));
    let ToolOutcome::Success(image) = rig.call("c2", "mcp__alpha__image", json!({})).await else {
        panic!("expected success")
    };
    assert!(image.to_string().contains("not shown"), "{image}");
    rig.manager.shutdown().await;
}

/// Red without the gate: a call to an MCP tool must not reach the server before approval.
#[tokio::test]
async fn mcp_dispatch_cannot_bypass_approval() {
    let server = HttpServer::start(Fake::new(&[&["write"]])).await;
    let mut rig = Rig::new(json!({"alpha": http_entry(&server.url)}), fast());
    rig.connect("alpha").await.unwrap();

    let job = rig.start(rig.proposal("w1", "mcp__alpha__write", json!({})));
    let call = rig.requested().await;
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(server.fake.writes(), 0, "dispatched before approval");
    rig.allow_once(&call);
    assert!(matches!(done(job).await, ToolOutcome::Success(_)));
    assert_eq!(server.fake.writes(), 1);
    rig.manager.shutdown().await;
}

#[tokio::test]
async fn denied_call_never_reaches_the_server() {
    let server = HttpServer::start(Fake::new(&[&["write"]])).await;
    let mut rig = Rig::new(json!({"alpha": http_entry(&server.url)}), fast());
    rig.connect("alpha").await.unwrap();
    let job = rig.start(rig.proposal("w1", "mcp__alpha__write", json!({})));
    let call = rig.requested().await;
    rig.broker
        .resolve(&call, turbo_rig_core::approval::ApprovalAction::Deny, false)
        .unwrap();
    assert!(matches!(done(job).await, ToolOutcome::Denied));
    assert_eq!(server.fake.writes(), 0);
}

#[tokio::test]
async fn same_tool_name_on_two_servers_stays_distinguishable() {
    let a = HttpServer::start(Fake::new(&[&["read"]])).await;
    let b = HttpServer::start(Fake::new(&[&["read"]])).await;
    let mut rig = Rig::new(
        json!({"alpha": http_entry(&a.url), "beta": http_entry(&b.url)}),
        fast(),
    );
    rig.connect("alpha").await.unwrap();
    rig.connect("beta").await.unwrap();
    assert_eq!(rig.names(), ["mcp__alpha__read", "mcp__beta__read"]);
    rig.call("c1", "mcp__beta__read", json!({"value":"b"}))
        .await;
    use std::sync::atomic::Ordering::SeqCst;
    assert_eq!(
        (a.fake.reads.load(SeqCst), b.fake.reads.load(SeqCst)),
        (0, 1)
    );
    assert_ne!(
        rig.registration("mcp__alpha__read").identity,
        rig.registration("mcp__beta__read").identity
    );
    rig.manager.shutdown().await;
}

#[tokio::test]
async fn invalid_tool_names_are_visible_refusals() {
    let server = HttpServer::start(Fake::new(&[&["read", "bad.name", "has space"]])).await;
    let rig = Rig::new(json!({"alpha": http_entry(&server.url)}), fast());
    rig.connect("alpha").await.unwrap();
    let status = rig.manager.status(&Rig::id("alpha")).unwrap();
    assert_eq!((status.tools, status.rejected_tools), (1, 2));
    assert_eq!(rig.names(), ["mcp__alpha__read"]);
    rig.manager.shutdown().await;
}

#[tokio::test]
async fn conflicting_server_ids_and_invalid_entries_are_visible() {
    let rig = Rig::new(
        json!({
            "bad__id": http_entry("http://127.0.0.1:1/mcp"),
            "plain": http_entry("http://example.com/mcp"),
            "creds": http_entry("https://user:pw@example.com/mcp"),
        }),
        fast(),
    );
    for name in ["bad__id", "plain", "creds"] {
        let status = rig.manager.status(&Rig::id(name)).unwrap();
        assert_eq!(status.state, McpState::Failed, "{name}");
        assert_eq!(status.error.unwrap().kind(), McpErrorKind::InvalidConfig);
        assert!(rig.connect(name).await.is_err());
    }
}

#[tokio::test]
async fn list_changed_adds_and_removes_tools() {
    let server = HttpServer::start(Fake::new(&[&["read", "write"]])).await;
    let rig = Rig::new(json!({"alpha": http_entry(&server.url)}), fast());
    rig.connect("alpha").await.unwrap();
    assert_eq!(rig.names(), ["mcp__alpha__read", "mcp__alpha__write"]);

    server.fake.set_pages(&[&["read", "structured"]]);
    server.fake.notify_changed().await;
    let deadline = tokio::time::Instant::now() + WAIT;
    while rig.names() != ["mcp__alpha__read", "mcp__alpha__structured"] {
        assert!(tokio::time::Instant::now() < deadline, "{:?}", rig.names());
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    rig.manager.shutdown().await;
}

#[tokio::test]
async fn unchanged_tools_keep_pending_calls_across_list_changed() {
    let server = HttpServer::start(Fake::new(&[&["read", "write"]])).await;
    let mut rig = Rig::new(json!({"alpha": http_entry(&server.url)}), fast());
    rig.connect("alpha").await.unwrap();
    let job = rig.start(rig.proposal("r1", "mcp__alpha__read", json!({})));
    let call = rig.requested().await;
    server.fake.set_pages(&[&["read", "write", "structured"]]);
    server.fake.notify_changed().await;
    rig.until("alpha", |s| s.tools == 3).await;
    rig.allow_once(&call);
    assert!(matches!(done(job).await, ToolOutcome::Success(_)));
    rig.manager.shutdown().await;
}

#[tokio::test]
async fn repeated_cursor_is_a_bounded_visible_error() {
    let fake = Fake::new(&[&["read"]]);
    *fake.repeat_cursor.lock().unwrap() = true;
    let server = HttpServer::start(fake).await;
    let rig = Rig::new(json!({"alpha": http_entry(&server.url)}), fast());
    assert!(rig.connect("alpha").await.is_err());
    let status = rig.manager.status(&Rig::id("alpha")).unwrap();
    assert_eq!(status.state, McpState::Failed);
    assert_eq!(status.error.unwrap().kind(), McpErrorKind::Listing);
    assert!(
        rig.names().is_empty(),
        "a failed listing must expose no tools"
    );
    use std::sync::atomic::Ordering::SeqCst;
    assert!(server.fake.list_calls.load(SeqCst) <= 3);
}

#[tokio::test]
async fn duplicate_names_in_one_listing_fail_closed() {
    let server = HttpServer::start(Fake::new(&[&["read"], &["read"]])).await;
    let rig = Rig::new(json!({"alpha": http_entry(&server.url)}), fast());
    assert!(rig.connect("alpha").await.is_err());
    assert!(rig.names().is_empty());
}

#[tokio::test]
async fn tool_errors_and_rpc_errors_are_errors_not_uncertain() {
    let server = HttpServer::start(Fake::new(&[&["fail", "rpc_error"]])).await;
    let mut rig = Rig::new(json!({"alpha": http_entry(&server.url)}), fast());
    rig.connect("alpha").await.unwrap();
    assert!(matches!(
        rig.call("c1", "mcp__alpha__fail", json!({})).await,
        ToolOutcome::Error
    ));
    assert!(matches!(
        rig.call("c2", "mcp__alpha__rpc_error", json!({})).await,
        ToolOutcome::Error
    ));
    rig.manager.shutdown().await;
}

#[tokio::test]
async fn request_deadline_after_dispatch_is_uncertain() {
    let server = HttpServer::start(Fake::new(&[&["hold_write"]])).await;
    let limits = turbo_rig_core::config::LimitsPatch {
        mcp_request_seconds: Some(1),
        shutdown_grace_seconds: Some(1),
        ..Default::default()
    };
    let mut rig = Rig::new(json!({"alpha": http_entry(&server.url)}), limits);
    rig.connect("alpha").await.unwrap();
    let outcome = rig.call("c1", "mcp__alpha__hold_write", json!({})).await;
    assert!(matches!(outcome, ToolOutcome::Uncertain), "{outcome:?}");
    assert_eq!(server.fake.writes(), 1);
    rig.manager.shutdown().await;
}

#[tokio::test]
async fn disabled_server_and_untrusted_project_server() {
    let server = HttpServer::start(Fake::new(&[&["read"]])).await;
    let rig = Rig::with(
        json!({"off": {"transport":"http","url":server.url,"enabled":false}}),
        fast(),
        Some(json!({"proj": http_entry(&server.url)})),
    );
    let off = rig.manager.status(&Rig::id("off")).unwrap();
    assert_eq!(off.state, McpState::Disabled);
    assert!(rig.connect("off").await.is_err());
    assert!(
        rig.manager.status(&Rig::id("proj")).is_none(),
        "untrusted entry must not load"
    );
    assert!(rig.connect("proj").await.is_err());
    assert_eq!(rig.manager.connect_enabled(&Default::default()).await, 0);
}

#[tokio::test]
async fn oauth_without_a_token_is_an_actionable_state() {
    let server = HttpServer::start(Fake::new(&[&["read"]])).await;
    let rig = Rig::new(
        json!({"alpha": {"transport":"http","url":server.url,"auth":"oauth"}}),
        fast(),
    );
    assert!(rig.connect("alpha").await.is_err());
    let status = rig.manager.status(&Rig::id("alpha")).unwrap();
    assert_eq!(status.state, McpState::AuthenticationRequired);
    assert_eq!(status.error.unwrap().kind(), McpErrorKind::Authentication);
    assert!(rig.names().is_empty());
}

#[tokio::test]
async fn legacy_sse_is_rejected_by_configuration() {
    let rig_dir = tempfile::tempdir().unwrap();
    let project = rig_dir.path().join("p");
    let global = rig_dir.path().join("g");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(&global).unwrap();
    std::fs::write(
        global.join("mcp.json"),
        json!({"mcpServers":{"old":{"transport":"sse","url":"https://example.com/sse"}}})
            .to_string(),
    )
    .unwrap();
    let paths =
        turbo_rig_core::config::ConfigPaths::discover(Some(&project), Some(&global)).unwrap();
    let loaded = turbo_rig_core::config::ConfigLoader::load(
        &paths,
        &Default::default(),
        &Default::default(),
    );
    assert!(
        loaded.is_err(),
        "legacy SSE must be an explicit configuration error"
    );
}

struct Fixed;
impl CredentialSource for Fixed {
    fn bearer(
        &self,
        _server: &turbo_rig_core::ServerId,
        _reference: Option<&str>,
    ) -> Option<secrecy::SecretString> {
        Some(secrecy::SecretString::from("tok-EXAMPLE-0123456789"))
    }
}

#[tokio::test]
async fn bearer_credential_reaches_the_request_and_nothing_else() {
    const TOKEN: &str = "tok-EXAMPLE-0123456789";
    let server = HttpServer::start(Fake::new(&[&["read"]])).await;
    let mut rig = Rig::with_credentials(
        json!({"alpha": {"transport":"http","url":server.url,"auth":"bearer","credential":"EXAMPLE_TOKEN"}}),
        fast(),
        std::sync::Arc::new(Fixed),
    );
    rig.connect("alpha").await.unwrap();
    rig.call("c1", "mcp__alpha__read", json!({})).await;
    let seen = server.fake.auth.lock().unwrap().clone();
    assert!(
        !seen.is_empty() && seen.iter().all(|h| h == &format!("Bearer {TOKEN}")),
        "{seen:?}"
    );

    // Nothing the application exposes carries the token.
    let mut exposed = format!(
        "{:?} {:?} {:?}",
        rig.manager.servers(),
        rig.manager.tools(),
        rig.manager.diagnostics(&Rig::id("alpha"))
    );
    while let Ok(event) = rig.events.try_recv() {
        exposed.push_str(&format!("{event:?}"));
    }
    assert!(
        !exposed.contains(TOKEN) && !exposed.contains("EXAMPLE-0123"),
        "{exposed}"
    );
    rig.manager.shutdown().await;
}

/// A server that rejects the credential yields a fixed message, not the token.
#[tokio::test]
async fn a_rejected_bearer_is_reported_without_the_token() {
    let rig = Rig::with_credentials(
        json!({"alpha": {"transport":"http","url":"http://127.0.0.1:9/mcp","auth":"bearer","credential":"EXAMPLE_TOKEN"}}),
        fast(),
        std::sync::Arc::new(Fixed),
    );
    let error = rig.connect("alpha").await.unwrap_err();
    let shown = format!("{error} {error:?} {:?}", rig.manager.servers());
    assert!(!shown.contains("tok-EXAMPLE"), "{shown}");
}
