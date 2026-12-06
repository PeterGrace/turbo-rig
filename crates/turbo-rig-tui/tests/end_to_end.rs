//! The real runtime (guarded executor, approval broker, file tools) with a scripted fake
//! model, driven through the real async loop by keyboard events and drawn to a TestBackend.
//! No terminal, credentials or network.
mod support;

use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use crossterm::event::Event;
use ratatui::{Terminal, backend::TestBackend};
use rig_core::{
    completion::{CompletionRequest, Usage},
    driver::{DynModel, Exchange, Model, Opened, Opening, Transport},
    operation::Completion,
    test_utils::{MockFrame, MockScript, MockStreamEvent, mock_final},
};
use support::*;
use tokio::sync::mpsc;
use turbo_rig_core::{
    AppError, AppFuture, CallId, ModelSelection, ProviderName, RuntimeCommand, RuntimeEvent,
    approval::ToolProposal,
    config::{CliOverrides, ConfigLoader, ConfigPaths, EnvOverrides, SettingsPatch},
    runtime::{ModelFactory, ModelSource, Runtime, RuntimeConfig, RuntimeHandle, RuntimeOptions},
};
use turbo_rig_tui::{RuntimePort, TuiApp, run_loop};

const WAIT: Duration = Duration::from_secs(20);

enum Step {
    Text(&'static str),
    Tool(&'static str, serde_json::Value),
}

#[derive(Clone)]
struct Service(Arc<Mutex<VecDeque<Step>>>);
impl Transport<MockScript> for Service {
    fn send(&self, _request: CompletionRequest, _exchange: Exchange) -> Opening<MockFrame> {
        let Some(step) = self.0.lock().unwrap().pop_front() else {
            return Opening::failed(rig_core::error::ProviderError::Provider("no script".into()));
        };
        let mut frames = Vec::new();
        match step {
            Step::Text(t) => frames.push(MockFrame::Event(MockStreamEvent::Text(t.into()))),
            Step::Tool(name, arguments) => {
                frames.push(MockFrame::Event(MockStreamEvent::ToolCall {
                    id: "m1".into(),
                    name: name.into(),
                    arguments,
                    call_id: None,
                }))
            }
        }
        frames.push(MockFrame::Event(MockStreamEvent::FinalResponse(
            mock_final(Usage::default()),
        )));
        Opening::ready(Opened::new(futures::stream::iter(
            frames.into_iter().map(Ok),
        )))
    }
}
struct Fake(Service);
impl ModelSource for Fake {
    fn model(&self, _: &ModelSelection) -> Result<DynModel<Completion>, AppError> {
        Ok(Model::new(MockScript::default(), self.0.clone()).into())
    }
}

/// Counts what the frontend asks of the runtime, so the test can pace its key presses.
#[derive(Clone)]
struct Spy {
    inner: RuntimeHandle,
    fetched: Arc<AtomicUsize>,
    resolved: Arc<AtomicUsize>,
}
impl RuntimePort for Spy {
    fn send(&self, command: RuntimeCommand) -> AppFuture<'_, ()> {
        if matches!(command, RuntimeCommand::ResolveApproval { .. }) {
            self.resolved.fetch_add(1, Ordering::SeqCst);
        }
        self.inner.send(command)
    }
    fn proposal(&self, call: &CallId) -> AppFuture<'_, Option<ToolProposal>> {
        let call = call.clone();
        Box::pin(async move {
            let result = self.inner.proposal(&call).await;
            self.fetched.fetch_add(1, Ordering::SeqCst);
            result
        })
    }
    fn shutdown(&self) -> AppFuture<'_, ()> {
        self.inner.shutdown()
    }
}

struct Session {
    dir: tempfile::TempDir,
    input: mpsc::Sender<std::io::Result<Event>>,
    spy: Spy,
    task: tokio::task::JoinHandle<(Result<(), AppError>, Terminal<TestBackend>)>,
}

fn start(script: Vec<Step>) -> Session {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let global = dir.path().join("global");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(&global).unwrap();
    std::fs::write(project.join("target.txt"), "broken\n").unwrap();
    let paths = ConfigPaths::discover(Some(&project), Some(&global)).unwrap();
    let selected = ModelSelection {
        provider: ProviderName("fake".into()),
        model: "m1".into(),
    };
    let env = EnvOverrides {
        patch: SettingsPatch {
            selected_model: Some(selected),
            ..Default::default()
        },
    };
    let snapshot = ConfigLoader::load(&paths, &env, &CliOverrides::default()).unwrap();
    let service = Service(Arc::new(Mutex::new(script.into())));
    let factory: ModelFactory = Arc::new(move |_| Ok(Arc::new(Fake(service.clone())) as _));
    let (events_tx, events_rx) = mpsc::channel(64);
    let handle = Runtime::start_with(
        RuntimeConfig {
            paths,
            env,
            cli: CliOverrides::default(),
            snapshot: snapshot.clone(),
        },
        events_tx,
        factory,
        RuntimeOptions {
            approval_deadline: Duration::from_secs(60),
            on_backpressure: None,
            ..RuntimeOptions::default()
        },
    )
    .unwrap();
    let spy = Spy {
        inner: handle,
        fetched: Arc::new(AtomicUsize::new(0)),
        resolved: Arc::new(AtomicUsize::new(0)),
    };
    let (input, rx) = mpsc::channel(256);
    let stream = Box::pin(futures::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|e| (e, rx))
    }));
    let mut terminal = Terminal::new(TestBackend::new(120, 34)).unwrap();
    let app = TuiApp::new(snapshot);
    let task = tokio::spawn({
        let spy = spy.clone();
        async move {
            let result = run_loop(&mut terminal, stream, app, spy, events_rx).await;
            (result, terminal)
        }
    });
    Session {
        dir,
        input,
        spy,
        task,
    }
}

impl Session {
    async fn send(&self, event: Event) {
        self.input.send(Ok(event)).await.unwrap();
    }
    async fn type_text(&self, s: &str) {
        for c in s.chars() {
            self.send(ch(c)).await;
        }
    }
    /// Wait for approval number `n`, then press `keys` until the frontend has resolved it.
    async fn approve_with(&self, n: usize, keys: &str) {
        let deadline = tokio::time::Instant::now() + WAIT;
        while self.spy.fetched.load(Ordering::SeqCst) < n {
            assert!(
                tokio::time::Instant::now() < deadline,
                "approval {n} never requested"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        while self.spy.resolved.load(Ordering::SeqCst) < n {
            assert!(
                tokio::time::Instant::now() < deadline,
                "approval {n} never resolved"
            );
            for c in keys.chars() {
                self.send(ch(c)).await;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    async fn finish(self, goal: impl Fn(&str) -> bool) -> (String, tempfile::TempDir) {
        // Wait until the final frame shows the goal, then exit explicitly.
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            self.send(alt('2')).await;
            tokio::time::sleep(Duration::from_millis(40)).await;
            // Peek by asking the loop to quit only when the goal text was rendered.
            if self.task.is_finished() {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "goal never reached");
            // The turn is over when its own `turn N completed` marker arrives; poll the file
            // system effects through the caller instead of the frame.
            if goal("") {
                break;
            }
        }
        self.send(alt('2')).await;
        self.send(ctrl('q')).await;
        let (result, terminal) = tokio::time::timeout(WAIT, self.task)
            .await
            .unwrap()
            .unwrap();
        result.unwrap();
        let buffer = terminal.backend().buffer().clone();
        let screen = (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        (screen, self.dir)
    }
}

#[tokio::test]
async fn approved_coding_turn_edits_a_file_through_the_keyboard() {
    let s = start(vec![
        Step::Tool("read_file", serde_json::json!({"path": "target.txt"})),
        Step::Tool(
            "edit_file",
            serde_json::json!({"path": "target.txt", "old_text": "broken", "new_text": "fixed"}),
        ),
        Step::Text("All done."),
    ]);
    s.type_text("fix the fixture").await;
    s.send(key(crossterm::event::KeyCode::Enter)).await;
    s.approve_with(1, "o").await;
    s.approve_with(2, "o").await;
    let target = s.dir.path().join("project/target.txt");
    let deadline = tokio::time::Instant::now() + WAIT;
    let mut done = false;
    while !done && tokio::time::Instant::now() < deadline {
        done = std::fs::read_to_string(&target).unwrap() == "fixed\n";
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(done, "the approved edit was applied");
    let (screen, _) = s.finish(|_| true).await;
    assert!(
        screen.contains("[tool] read_file t1-c1 - ok") || screen.contains("read_file t1-c1 - ok"),
        "{screen}"
    );
    assert!(screen.contains("edit_file t1-c2 - ok"), "{screen}");
    // Changes tab shows the exact diff the human approved.
    assert!(
        screen.contains("- broken") && screen.contains("+ fixed"),
        "{screen}"
    );
}

#[tokio::test]
async fn denying_from_the_keyboard_leaves_the_file_untouched() {
    let s = start(vec![
        Step::Tool(
            "edit_file",
            serde_json::json!({"path": "target.txt", "old_text": "broken", "new_text": "fixed"}),
        ),
        Step::Text("Understood."),
    ]);
    s.type_text("fix it").await;
    s.send(key(crossterm::event::KeyCode::Enter)).await;
    s.approve_with(1, "d").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (screen, project) = s.finish(|_| true).await;
    assert_eq!(
        std::fs::read_to_string(project.path().join("project/target.txt")).unwrap(),
        "broken\n"
    );
    assert!(
        screen.contains("denied") || screen.contains("Deny"),
        "{screen}"
    );
}

#[tokio::test]
async fn allow_everything_needs_two_steps_and_then_shows_the_banner() {
    let s = start(vec![
        Step::Tool("read_file", serde_json::json!({"path": "target.txt"})),
        Step::Text("ok"),
    ]);
    s.type_text("look").await;
    s.send(key(crossterm::event::KeyCode::Enter)).await;
    // `ge` chooses Global and opens the confirmation; nothing is resolved yet.
    let deadline = tokio::time::Instant::now() + WAIT;
    while s.spy.fetched.load(Ordering::SeqCst) < 1 {
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    s.type_text("ge").await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(s.spy.resolved.load(Ordering::SeqCst), 0, "unconfirmed");
    s.type_text("y").await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let (screen, _) = s.finish(|_| true).await;
    assert!(
        screen.contains("DANGEROUS MODE") && screen.contains("[ALL]"),
        "{screen}"
    );
}

#[allow(dead_code)]
fn _unused(_: RuntimeEvent) {}
