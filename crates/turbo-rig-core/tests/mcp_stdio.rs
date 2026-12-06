//! MCP over stdio: the test binary re-executes itself as the fake server.

#[path = "support/mcp.rs"]
mod support;

use serde_json::json;
use support::*;
use turbo_rig_core::{approval::ToolOutcome, mcp::*};

const SERVER: &[&[&str]] = &[&["read"], &["structured", "pid", "image"]];

/// Not a test when run normally: it is the server process when started with the marker.
#[tokio::test]
async fn fake_stdio_server() {
    stdio_server_main(SERVER).await;
}

fn entry() -> serde_json::Value {
    stdio_entry("fake_stdio_server", &[])
}

#[tokio::test]
async fn paginated_listing_and_structured_results() {
    let mut rig = Rig::new(json!({"local": entry()}), fast());
    rig.connect("local").await.unwrap();
    assert_eq!(
        rig.names(),
        [
            "mcp__local__image",
            "mcp__local__pid",
            "mcp__local__read",
            "mcp__local__structured"
        ]
    );
    let ToolOutcome::Success(value) = rig
        .call("c1", "mcp__local__structured", json!({"value":"y"}))
        .await
    else {
        panic!("expected success")
    };
    assert_eq!(value["structured_content"]["echo"], "y");
    rig.manager.shutdown().await;
}

#[tokio::test]
async fn stderr_is_diagnostics_not_protocol_and_is_bounded() {
    let rig = Rig::new(json!({"local": entry()}), fast());
    rig.connect("local").await.unwrap();
    let deadline = tokio::time::Instant::now() + WAIT;
    let lines = loop {
        let lines = rig.manager.diagnostics(&Rig::id("local"));
        if !lines.is_empty() {
            break lines;
        }
        assert!(tokio::time::Instant::now() < deadline, "no diagnostics");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    };
    assert!(lines.iter().any(|l| l.contains("booting")), "{lines:?}");
    assert!(
        lines.len() <= 32
            && lines
                .iter()
                .all(|l| l.len() <= 512 && !l.contains('\u{1b}'))
    );
    rig.manager.shutdown().await;
}

#[tokio::test]
async fn shutdown_leaves_no_child_behind() {
    let mut rig = Rig::new(json!({"local": entry()}), fast());
    rig.connect("local").await.unwrap();
    let ToolOutcome::Success(value) = rig.call("c1", "mcp__local__pid", json!({})).await else {
        panic!("expected success")
    };
    let pid = value["content"][0]["text"].as_str().unwrap().to_owned();
    assert!(std::path::Path::new(&format!("/proc/{pid}")).exists());
    rig.manager.shutdown().await;
    let deadline = tokio::time::Instant::now() + WAIT;
    while std::path::Path::new(&format!("/proc/{pid}")).exists() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "child {pid} survived shutdown"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn a_missing_command_is_a_visible_launch_failure() {
    let rig = Rig::new(
        json!({"local": {"transport":"stdio","command":"/nonexistent/example-mcp-server"}}),
        fast(),
    );
    assert!(rig.connect("local").await.is_err());
    let status = rig.manager.status(&Rig::id("local")).unwrap();
    assert_eq!(status.state, McpState::Failed);
    assert_eq!(status.error.unwrap().kind(), McpErrorKind::Launch);
}

#[tokio::test]
async fn a_child_that_is_not_an_mcp_server_times_out_visibly() {
    let limits = turbo_rig_core::config::LimitsPatch {
        mcp_request_seconds: Some(1),
        shutdown_grace_seconds: Some(1),
        ..Default::default()
    };
    let rig = Rig::new(
        json!({"local": {"transport":"stdio","command":"sleep","args":["30"]}}),
        limits,
    );
    assert!(rig.connect("local").await.is_err());
    let status = rig.manager.status(&Rig::id("local")).unwrap();
    assert_eq!(status.state, McpState::Failed);
    assert_eq!(status.error.unwrap().kind(), McpErrorKind::Timeout);
}

#[tokio::test]
async fn an_endless_stderr_line_stays_bounded() {
    let sh = r#"head -c 2000000 /dev/zero | tr '\0' x >&2; echo >&2; echo after >&2; sleep 30"#;
    let limits = turbo_rig_core::config::LimitsPatch {
        mcp_request_seconds: Some(1),
        shutdown_grace_seconds: Some(1),
        ..Default::default()
    };
    let rig = Rig::new(
        json!({"local": {"transport":"stdio","command":"sh","args":["-c", sh]}}),
        limits,
    );
    assert!(rig.connect("local").await.is_err());
    let lines = rig.manager.diagnostics(&Rig::id("local"));
    assert!(lines.iter().any(|l| l == "after"), "{}", lines.len());
    assert!(lines.iter().all(|l| l.len() <= 512));
}

/// The server exits first, leaving a descendant that ignores TERM in its process group.
#[tokio::test]
async fn shutdown_kills_a_descendant_that_outlives_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("descendant.pid");
    let marker = format!("descendant={}", file.display());
    let rig = Rig::new(
        json!({"local": stdio_entry("fake_stdio_server", &[&marker])}),
        fast(),
    );
    rig.connect("local").await.unwrap();
    let pid = read_pid(&file).await;
    assert!(alive(&pid));
    rig.manager.shutdown().await;
    let deadline = tokio::time::Instant::now() + WAIT;
    while alive(&pid) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "descendant {pid} survived"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn a_failed_connect_kills_the_whole_group() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("group.pid");
    let script = format!(
        "trap '' TERM; echo $$ > {f}.tmp; mv {f}.tmp {f}; exec sleep 300",
        f = file.display()
    );
    let limits = turbo_rig_core::config::LimitsPatch {
        mcp_request_seconds: Some(1),
        shutdown_grace_seconds: Some(1),
        ..Default::default()
    };
    let rig = Rig::new(
        json!({"local": {"transport":"stdio","command":"sh","args":["-c", script]}}),
        limits,
    );
    assert!(rig.connect("local").await.is_err());
    let pid = read_pid(&file).await;
    let deadline = tokio::time::Instant::now() + WAIT;
    while alive(&pid) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "{pid} survived a failed connect"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

/// Red on the old stop: a lone server (no descendants) got KILL right after TERM, so its
/// TERM handler never finished. The handler here needs a moment, then writes a marker.
#[tokio::test]
async fn a_term_handler_gets_time_to_finish() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("cleaned");
    // The handler spends 0.3s in shell builtins only, so the group has no other member
    // to keep the old wait going: the leader itself is all that is left.
    let script = format!(
        "trap 't=${{EPOCHREALTIME/./}}; while [ \"${{EPOCHREALTIME/./}}\" -lt $((t+300000)) ]; do :; done; echo done > {m}; exit 0' TERM; sleep 300 & wait",
        m = marker.display()
    );
    let limits = turbo_rig_core::config::LimitsPatch {
        mcp_request_seconds: Some(1),
        shutdown_grace_seconds: Some(2),
        ..Default::default()
    };
    let rig = Rig::new(
        json!({"local": {"transport":"stdio","command":"bash","args":["-c", script]}}),
        limits,
    );
    // The handshake never completes, so the connect fails and the child is stopped.
    assert!(rig.connect("local").await.is_err());
    let deadline = tokio::time::Instant::now() + WAIT;
    while !marker.exists() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the TERM handler was killed before it finished"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}
