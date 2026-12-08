//! Every model-reachable tool must pass the approval gate before any effect.
#[path = "support/runtime.rs"]
mod support;

use serde_json::json;
use support::{FakeService, Harness, Setup, Step};
use turbo_rig_core::{RuntimeCommand, RuntimeEvent, ToolStatus};

#[tokio::test]
async fn mutating_tools_do_nothing_until_approved_and_nothing_when_cancelled() {
    let calls = [
        (
            "edit_file",
            json!({"path":"target.txt","old_text":"broken","new_text":"x"}),
        ),
        (
            "write_file",
            json!({"path":"new.txt","content":"x","overwrite":false}),
        ),
        ("shell", json!({"command":"echo x > shell-made","cwd":"."})),
    ];
    for (name, args) in calls {
        let service = FakeService::scripted([Step::tool("c", name, args)]);
        let mut h = Harness::start(Setup::new(&service));
        h.submit("go").await;
        let _call = h.approval_request().await;
        // Give an ungated path ample opportunity to act, then cancel.
        tokio::task::yield_now().await;
        h.send(RuntimeCommand::Cancel).await;
        h.until(|e| matches!(e, RuntimeEvent::TurnFinished { .. }))
            .await;
        h.drain();
        assert_eq!(h.file("target.txt"), b"broken\n", "{name}");
        assert!(!h.project.join("new.txt").exists(), "{name}");
        assert!(!h.project.join("shell-made").exists(), "{name}");
        assert_eq!(h.finished()[0].1, ToolStatus::Cancelled, "{name}");
        h.handle.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn every_registered_tool_requests_approval_in_ask_mode() {
    let calls = [
        ("list_directory", json!({"path":"."})),
        ("glob", json!({"pattern":"*.txt"})),
        ("search", json!({"pattern":"broken"})),
        ("read_file", json!({"path":"target.txt"})),
    ];
    for (name, args) in calls {
        let service = FakeService::scripted([Step::tool("c", name, args)]);
        let mut h = Harness::start(Setup::new(&service));
        h.submit("go").await;
        let _call = h.approval_request().await;
        assert!(
            !h.trace
                .iter()
                .any(|e| matches!(e, RuntimeEvent::ToolStarted(_))),
            "{name}"
        );
        h.send(RuntimeCommand::Cancel).await;
        h.until(|e| matches!(e, RuntimeEvent::TurnFinished { .. }))
            .await;
        h.handle.shutdown().await.unwrap();
    }
}
