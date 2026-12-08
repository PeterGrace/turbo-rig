#![allow(dead_code)]
mod support {
    pub mod approval;
}
use serde_json::json;
use std::{
    path::Path,
    process::{Child, Command, Stdio},
    time::Duration,
};
use support::approval::Fixture;
use tokio_util::sync::CancellationToken;
use turbo_rig_core::{
    CallId, Limits,
    approval::{ApprovalMode, ToolOutcome},
    tools::BuiltinTools,
};

struct OwnedChild(Child);
impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn proposal(
    f: &Fixture,
    tools: &BuiltinTools,
    id: &str,
    command: &str,
    timeout_ms: u64,
) -> turbo_rig_core::approval::ToolProposal {
    tools
        .proposal(
            "shell",
            id,
            json!({"command":command,"cwd":".","timeout_ms":timeout_ms}),
            f.paths.project_root.clone(),
            f.broker.generation().unwrap(),
        )
        .unwrap()
}

async fn wait_for(path: &Path) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !path.exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("fixture did not become ready");
}

struct ProcessIdentity {
    pid: u32,
    start_time: String,
    parent: String,
}

#[derive(Debug)]
enum ProcessState {
    Gone,
    Reused {
        current_start: String,
    },
    Zombie {
        parent: String,
        reparented: bool,
    },
    Live {
        state: String,
        parent: String,
        reparented: bool,
    },
    Unknown(String),
}

impl ProcessIdentity {
    fn capture(pid: u32) -> Self {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
        let (_, tail) = stat.rsplit_once(") ").unwrap();
        let fields: Vec<_> = tail.split_whitespace().collect();
        let start_time = fields[19].to_owned();
        let parent = fields[1].to_owned();
        Self {
            pid,
            start_time,
            parent,
        }
    }

    fn status(&self) -> ProcessState {
        let stat = match std::fs::read_to_string(format!("/proc/{}/stat", self.pid)) {
            Ok(stat) => stat,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return ProcessState::Gone,
            Err(e) => return ProcessState::Unknown(e.to_string()),
        };
        let Some((_, tail)) = stat.rsplit_once(") ") else {
            return ProcessState::Unknown("malformed stat".into());
        };
        let fields: Vec<_> = tail.split_whitespace().collect();
        let (Some(state), Some(parent), Some(start)) =
            (fields.first(), fields.get(1), fields.get(19))
        else {
            return ProcessState::Unknown("short stat".into());
        };
        if *start != self.start_time {
            return ProcessState::Reused {
                current_start: (*start).to_owned(),
            };
        }
        let parent = (*parent).to_owned();
        let reparented = parent != self.parent;
        if *state == "Z" || *state == "X" {
            ProcessState::Zombie { parent, reparented }
        } else {
            ProcessState::Live {
                state: (*state).to_owned(),
                parent,
                reparented,
            }
        }
    }

    async fn assert_stopped(&self) {
        let result = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                match self.status() {
                    ProcessState::Live { .. } => tokio::time::sleep(Duration::from_millis(5)).await,
                    state => return state,
                }
            }
        })
        .await;
        match result.unwrap_or_else(|_| {
            panic!(
                "owned pid {} remained live after cleanup: {:?}",
                self.pid,
                self.status()
            )
        }) {
            ProcessState::Gone => {}
            ProcessState::Reused { current_start } => eprintln!(
                "owned pid {} reused: old={} current={current_start}",
                self.pid, self.start_time
            ),
            ProcessState::Zombie { parent, reparented } => eprintln!(
                "owned pid {} zombie: parent={parent} reparented={reparented}",
                self.pid
            ),
            ProcessState::Live {
                state,
                parent,
                reparented,
            } => panic!(
                "owned pid {} still live: state={state} parent={parent} reparented={reparented}",
                self.pid
            ),
            ProcessState::Unknown(reason) => {
                panic!("owned pid {} status unknown: {reason}", self.pid)
            }
        }
    }
}

#[tokio::test]
async fn shell_returns_distinct_stdout_stderr_and_exit() {
    let f = Fixture::new(ApprovalMode::Dangerous, 64);
    let tools =
        BuiltinTools::register(&f.executor, &f.paths.project_root, &Limits::default()).unwrap();
    let p = proposal(
        &f,
        &tools,
        "shell-1",
        "printf out; printf err >&2; exit 4",
        1000,
    );
    match f
        .executor
        .execute(p, CancellationToken::new())
        .await
        .unwrap()
    {
        ToolOutcome::Success(v) => {
            assert_eq!(v["stdout"], "out");
            assert_eq!(v["stderr"], "err");
            assert_eq!(v["exit_code"], 4);
        }
        other => panic!("{other:?}"),
    }
    assert!(
        tools.take_shell_result(&CallId("shell-1".into())).is_none(),
        "delivered results must not be retained"
    );
}

#[tokio::test]
async fn timeout_kills_owned_descendant_but_not_unrelated_process() {
    let f = Fixture::new(ApprovalMode::Dangerous, 64);
    let mut unrelated = OwnedChild(
        Command::new("sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let limits = Limits {
        shutdown_grace: Duration::from_millis(50),
        ..Limits::default()
    };
    let tools = BuiltinTools::register(&f.executor, &f.paths.project_root, &limits).unwrap();
    let p = proposal(
        &f,
        &tools,
        "timeout",
        "sh -c 'trap \"\" TERM; echo ready > child-ready; exec sleep 30' & echo $! > child; while [ ! -f child-ready ]; do :; done; wait",
        2000,
    );
    let job = f.start(p, CancellationToken::new());
    wait_for(&f.paths.project_root.join("child-ready")).await;
    let pid: u32 = std::fs::read_to_string(f.paths.project_root.join("child"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let descendant = ProcessIdentity::capture(pid);
    let outcome = tokio::time::timeout(Duration::from_secs(5), job)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let unrelated_alive = unrelated.0.try_wait().unwrap().is_none();
    assert!(unrelated_alive, "unrelated process was signalled");
    assert!(matches!(
        outcome,
        ToolOutcome::TimedOut | ToolOutcome::Uncertain
    ));
    assert!(tools.drain(Duration::from_secs(2)).await);
    descendant.assert_stopped().await;
    let value = tools
        .take_shell_result(&CallId("timeout".into()))
        .expect("timeout result retained");
    assert!(value["status"] == "timed_out" || value["status"] == "cleanup_uncertain");
}

#[tokio::test]
async fn pre_cancelled_shell_has_no_side_effects() {
    let f = Fixture::new(ApprovalMode::Dangerous, 64);
    let tools =
        BuiltinTools::register(&f.executor, &f.paths.project_root, &Limits::default()).unwrap();
    let p = proposal(&f, &tools, "pre-cancel", "printf bad > started", 1000);
    let token = CancellationToken::new();
    token.cancel();
    assert_eq!(
        f.executor.execute(p, token).await.unwrap(),
        ToolOutcome::Cancelled
    );
    assert!(!f.paths.project_root.join("started").exists());
    assert!(tools.drain(Duration::from_millis(100)).await);
}

#[tokio::test]
async fn cancellation_after_barrier_drains_and_retains_result() {
    let f = Fixture::new(ApprovalMode::Dangerous, 64);
    let limits = Limits {
        shutdown_grace: Duration::from_millis(50),
        ..Limits::default()
    };
    let tools = BuiltinTools::register(&f.executor, &f.paths.project_root, &limits).unwrap();
    let p = proposal(
        &f,
        &tools,
        "cancel",
        "sleep 30 & echo $! > child; printf ready > ready; wait",
        5000,
    );
    let token = CancellationToken::new();
    let job = f.start(p, token.clone());
    wait_for(&f.paths.project_root.join("ready")).await;
    let pid: u32 = std::fs::read_to_string(f.paths.project_root.join("child"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let descendant = ProcessIdentity::capture(pid);
    token.cancel();
    assert_eq!(
        support::approval::outcome(job).await,
        ToolOutcome::Uncertain
    );
    assert!(tools.drain(Duration::from_secs(3)).await);
    descendant.assert_stopped().await;
    let result = tools
        .take_shell_result(&CallId("cancel".into()))
        .expect("retained completion");
    assert_eq!(result["status"], "cancelled");
    assert!(tools.take_shell_result(&CallId("cancel".into())).is_none());
}

#[tokio::test]
async fn escaped_pipe_holder_does_not_block_completion() {
    let f = Fixture::new(ApprovalMode::Dangerous, 64);
    let limits = Limits {
        shutdown_grace: Duration::from_millis(50),
        ..Limits::default()
    };
    let tools = BuiltinTools::register(&f.executor, &f.paths.project_root, &limits).unwrap();
    // The detached child exits on its own; wait until it has inherited the pipes.
    let p = proposal(
        &f,
        &tools,
        "escaped",
        "setsid sh -c 'printf ready > detached-ready; sleep 3' & while [ ! -f detached-ready ]; do :; done; printf done",
        1000,
    );
    let outcome = tokio::time::timeout(
        Duration::from_secs(2),
        f.executor.execute(p, CancellationToken::new()),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(matches!(outcome, ToolOutcome::Success(_)));
    assert!(tools.drain(Duration::from_millis(500)).await);
}

#[tokio::test]
async fn successful_shell_cleans_owned_descendant() {
    let f = Fixture::new(ApprovalMode::Dangerous, 64);
    let limits = Limits {
        shutdown_grace: Duration::from_millis(30),
        ..Limits::default()
    };
    let tools = BuiltinTools::register(&f.executor, &f.paths.project_root, &limits).unwrap();
    let p = proposal(
        &f,
        &tools,
        "success-child",
        "sh -c 'trap \"\" TERM; echo ready > child-ready; exec sleep 30' & echo $! > child; while [ ! -f release ]; do :; done",
        2000,
    );
    let job = f.start(p, CancellationToken::new());
    wait_for(&f.paths.project_root.join("child-ready")).await;
    let pid: u32 = std::fs::read_to_string(f.paths.project_root.join("child"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let descendant = ProcessIdentity::capture(pid);
    std::fs::write(f.paths.project_root.join("release"), "").unwrap();
    let result = tokio::time::timeout(Duration::from_secs(3), job)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(matches!(
        result,
        ToolOutcome::Success(_) | ToolOutcome::Uncertain
    ));
    assert!(tools.drain(Duration::from_secs(2)).await);
    descendant.assert_stopped().await;
}

#[tokio::test]
async fn sanitized_output_is_bounded_even_for_invalid_utf8() {
    let f = Fixture::new(ApprovalMode::Dangerous, 64);
    let limits = Limits {
        tool_output_bytes: 128,
        shutdown_grace: Duration::from_millis(20),
        ..Limits::default()
    };
    let tools = BuiltinTools::register(&f.executor, &f.paths.project_root, &limits).unwrap();
    let p = proposal(
        &f,
        &tools,
        "output",
        "printf '\\033[31mred\\033[0m'; printf '\\377%.0s' 1 2 3 4 5 6 7 8 9 10; printf 'err\\033]0;title\\007end' >&2",
        1000,
    );
    let result = f
        .executor
        .execute(p, CancellationToken::new())
        .await
        .unwrap();
    let ToolOutcome::Success(value) = result else {
        panic!("unexpected outcome: {result:?}")
    };
    let stdout = value["stdout"].as_str().unwrap();
    let stderr = value["stderr"].as_str().unwrap();
    assert_eq!(value["status"], "exited");
    assert_eq!(value["exit_code"], 0);
    assert!(stdout.starts_with("red"));
    assert_eq!(stderr, "errend");
    assert!(serde_json::to_vec(&value).unwrap().len() <= 128);
    assert_eq!(value["stdout_truncated"], true);
    assert!(!stdout.contains('\u{1b}') && !stderr.contains('\u{1b}'));
}

#[tokio::test]
async fn abandoned_results_respect_capacity_until_taken() {
    let f = Fixture::new(ApprovalMode::Dangerous, 64);
    let limits = Limits {
        tool_calls_per_turn: 1,
        shutdown_grace: Duration::from_millis(20),
        ..Limits::default()
    };
    let tools = BuiltinTools::register(&f.executor, &f.paths.project_root, &limits).unwrap();
    let p = proposal(
        &f,
        &tools,
        "first",
        "printf ready > ready; exec sleep 30",
        5000,
    );
    let token = CancellationToken::new();
    let job = f.start(p, token.clone());
    wait_for(&f.paths.project_root.join("ready")).await;
    token.cancel();
    assert_eq!(
        support::approval::outcome(job).await,
        ToolOutcome::Uncertain
    );
    assert!(tools.drain(Duration::from_secs(3)).await);
    let p = proposal(&f, &tools, "blocked", "printf unexpected > blocked", 1000);
    assert_eq!(
        f.executor
            .execute(p, CancellationToken::new())
            .await
            .unwrap(),
        ToolOutcome::Error
    );
    assert!(!f.paths.project_root.join("blocked").exists());
    assert!(tools.take_shell_result(&CallId("first".into())).is_some());
    let p = proposal(&f, &tools, "next", "printf ok", 1000);
    assert!(matches!(
        f.executor
            .execute(p, CancellationToken::new())
            .await
            .unwrap(),
        ToolOutcome::Success(_)
    ));
}
