#![allow(dead_code)]
mod support {
    pub mod approval;
}
use serde_json::json;
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use turbo_rig_core::{
    Limits,
    approval::{ApprovalMode, ToolOutcome},
    tools::BuiltinTools,
};

#[tokio::test]
async fn output_is_available_before_command_exits() {
    let f = support::approval::Fixture::new(ApprovalMode::Dangerous, 64);
    let tools =
        BuiltinTools::register(&f.executor, &f.paths.project_root, &Limits::default()).unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    tools.set_output_channel(tx);
    let proposal=tools.proposal("shell","stream",json!({"command":"printf hello; while [ ! -e release ]; do :; done","cwd":".","timeout_ms":5000}),f.paths.project_root.clone(),f.broker.generation().unwrap()).unwrap();
    let token = CancellationToken::new();
    let job = f.start(proposal, token.clone());
    let chunk = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(chunk.text, "hello");
    assert!(!chunk.stderr);
    std::fs::write(f.paths.project_root.join("release"), b"").unwrap();
    let _ = support::approval::outcome(job).await;
    assert!(tools.drain(Duration::from_secs(2)).await);
}

#[tokio::test]
async fn unused_stderr_budget_is_available_to_stdout() {
    let f = support::approval::Fixture::new(ApprovalMode::Dangerous, 64);
    let limits = Limits {
        tool_output_bytes: 512,
        shutdown_grace: Duration::from_millis(10),
        ..Limits::default()
    };
    let tools = BuiltinTools::register(&f.executor, &f.paths.project_root, &limits).unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    tools.set_output_channel(tx);
    let proposal = tools
        .proposal(
            "shell",
            "one-stream",
            json!({"command":"printf '%0300d' 0","cwd":".","timeout_ms":1000}),
            f.paths.project_root.clone(),
            f.broker.generation().unwrap(),
        )
        .unwrap();
    let result = f
        .executor
        .execute(proposal, CancellationToken::new())
        .await
        .unwrap();
    let ToolOutcome::Success(value) = result else {
        panic!("{result:?}")
    };
    assert_eq!(value["stdout"].as_str().unwrap().len(), 300);
    assert_eq!(value["stdout_truncated"], false);
    let mut streamed = String::new();
    while let Ok(chunk) = rx.try_recv() {
        streamed.push_str(&chunk.text);
    }
    assert_eq!(streamed.len(), 300);
}

#[tokio::test]
async fn stdout_and_stderr_share_one_stream_budget() {
    let f = support::approval::Fixture::new(ApprovalMode::Dangerous, 64);
    let limits = Limits {
        tool_output_bytes: 128,
        shutdown_grace: Duration::from_millis(10),
        ..Limits::default()
    };
    let tools = BuiltinTools::register(&f.executor, &f.paths.project_root, &limits).unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    tools.set_output_channel(tx);
    let proposal = tools.proposal("shell", "both-streams", json!({"command":"printf '%0128d' 0; printf '%0128d' 0 >&2","cwd":".","timeout_ms":1000}), f.paths.project_root.clone(), f.broker.generation().unwrap()).unwrap();
    let result = f
        .executor
        .execute(proposal, CancellationToken::new())
        .await
        .unwrap();
    let ToolOutcome::Success(value) = result else {
        panic!("{result:?}")
    };
    assert_eq!(value["status"], "exited");
    assert!(serde_json::to_vec(&value).unwrap().len() <= 128);
    let mut streamed = 0;
    while let Ok(chunk) = rx.try_recv() {
        streamed += chunk.text.len();
    }
    assert_eq!(streamed, 128, "streamed {streamed} bytes");
    assert!(value["stdout_truncated"] == true || value["stderr_truncated"] == true);
}

#[tokio::test]
async fn invalid_utf8_expansion_cannot_exceed_stream_budget() {
    let f = support::approval::Fixture::new(ApprovalMode::Dangerous, 64);
    let limits = Limits {
        tool_output_bytes: 128,
        shutdown_grace: Duration::from_millis(10),
        ..Limits::default()
    };
    let tools = BuiltinTools::register(&f.executor, &f.paths.project_root, &limits).unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    tools.set_output_channel(tx);
    let proposal = tools
        .proposal(
            "shell",
            "invalid-stream",
            json!({"command":"i=0; while [ $i -lt 128 ]; do printf '\\377'; i=$((i+1)); done","cwd":".","timeout_ms":1000}),
            f.paths.project_root.clone(),
            f.broker.generation().unwrap(),
        )
        .unwrap();
    let result = f
        .executor
        .execute(proposal, CancellationToken::new())
        .await
        .unwrap();
    let ToolOutcome::Success(value) = result else {
        panic!("{result:?}")
    };
    assert!(serde_json::to_vec(&value).unwrap().len() <= 128);
    assert_eq!(value["stdout_truncated"], true);
    let mut streamed = 0;
    while let Ok(chunk) = rx.try_recv() {
        streamed += chunk.text.len();
    }
    assert!(streamed > 0 && streamed <= 128, "streamed {streamed} bytes");
}
