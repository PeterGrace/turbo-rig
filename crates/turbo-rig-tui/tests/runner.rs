//! The async loop against a fake runtime: no terminal, no provider, no network.
mod support;

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};

use crossterm::event::{Event, KeyCode};
use ratatui::{Terminal, backend::TestBackend};
use support::*;
use tokio::sync::mpsc;
use turbo_rig_core::{
    AppError, AppFuture, CallId, RuntimeCommand, RuntimeEvent, TurnId,
    approval::{ApprovalAction, ToolProposal},
};
use turbo_rig_tui::{RuntimePort, run_loop};

const WAIT: Duration = Duration::from_secs(10);

type Proposals = Arc<Mutex<VecDeque<(CallId, Option<ToolProposal>)>>>;

#[derive(Clone, Default)]
struct FakePort {
    sent: Arc<Mutex<Vec<RuntimeCommand>>>,
    proposals: Proposals,
    shutdowns: Arc<Mutex<usize>>,
    /// Ordered commands never complete, like a runtime whose ordered lane is stalled.
    stall_ordered: bool,
    fail_proposal: bool,
    /// Configuration changes cannot be delivered; `attempts` counts them.
    fail_changes: bool,
    attempts: Arc<std::sync::atomic::AtomicUsize>,
    panic_proposal: bool,
    /// When set, ordered sends wait for a permit; `started` counts those that began.
    gate: Option<Arc<tokio::sync::Semaphore>>,
    started: Arc<std::sync::atomic::AtomicUsize>,
    /// How often the loop asked for the runtime's settings.
    settings_fetches: Arc<std::sync::atomic::AtomicUsize>,
}

impl FakePort {
    fn sent(&self) -> Vec<RuntimeCommand> {
        self.sent.lock().unwrap().clone()
    }
}

impl RuntimePort for FakePort {
    fn send(&self, command: RuntimeCommand) -> AppFuture<'_, ()> {
        Box::pin(async move {
            if self.fail_changes && matches!(command, RuntimeCommand::SaveSettings { .. }) {
                self.attempts
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                return Err(AppError::RuntimeUnavailable);
            }
            let ordered = !matches!(
                command,
                RuntimeCommand::Cancel | RuntimeCommand::ResolveApproval { .. }
            );
            if ordered {
                self.started
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if let Some(gate) = &self.gate {
                    gate.acquire().await.unwrap().forget();
                }
            }
            if ordered && self.stall_ordered {
                futures::future::pending::<()>().await;
            }
            self.sent.lock().unwrap().push(command);
            Ok(())
        })
    }
    fn settings(&self) -> AppFuture<'_, turbo_rig_core::config::ConfigSnapshot> {
        self.settings_fetches
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async { Err(AppError::RuntimeUnavailable) })
    }
    fn proposal(&self, call: &CallId) -> AppFuture<'_, Option<ToolProposal>> {
        let call = call.clone();
        Box::pin(async move {
            assert!(!self.panic_proposal, "proposal fetch panicked");
            if self.fail_proposal {
                return Err(AppError::RuntimeUnavailable);
            }
            let mut proposals = self.proposals.lock().unwrap();
            let at = proposals.iter().position(|(c, _)| *c == call);
            Ok(at.and_then(|i| proposals.remove(i)).and_then(|(_, p)| p))
        })
    }
    fn shutdown(&self) -> AppFuture<'_, ()> {
        Box::pin(async move {
            *self.shutdowns.lock().unwrap() += 1;
            Ok(())
        })
    }
}

type Input = mpsc::Sender<std::io::Result<Event>>;

fn input() -> (
    Input,
    impl futures::Stream<Item = std::io::Result<Event>> + Unpin,
) {
    let (tx, rx) = mpsc::channel(256);
    let stream = Box::pin(futures::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|e| (e, rx))
    }));
    (tx, stream)
}

fn terminal() -> Terminal<TestBackend> {
    Terminal::new(TestBackend::new(100, 30)).unwrap()
}

async fn until<T>(what: &str, mut probe: impl FnMut() -> Option<T>) -> T {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        if let Some(v) = probe() {
            return v;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// An always-allow decision saves a permission file outside the dialogs and is announced by
/// `ApprovalMode`; the loop must then fetch the runtime's settings so the Permissions dialog
/// shows the new grant and the current generation instead of refusing every change as stale.
#[tokio::test]
async fn an_approval_mode_announcement_refreshes_the_settings_snapshot() {
    let (app, _) = app();
    let port = FakePort::default();
    let (_input_tx, input_rx) = input();
    let (events_tx, events_rx) = mpsc::channel(8);
    let mut term = terminal();
    let task = tokio::spawn({
        let port = port.clone();
        async move { run_loop(&mut term, input_rx, app, port, events_rx).await }
    });
    events_tx
        .send(RuntimeEvent::ApprovalMode {
            mode: turbo_rig_core::config::ApprovalMode::Ask,
            dangerous: false,
        })
        .await
        .unwrap();
    until("a settings fetch", || {
        (port
            .settings_fetches
            .load(std::sync::atomic::Ordering::SeqCst)
            > 0)
        .then_some(())
    })
    .await;
    task.abort();
}

#[tokio::test]
async fn keeps_draining_events_and_cancel_stays_urgent_while_the_ordered_lane_is_stalled() {
    let (app, _) = app();
    let port = FakePort {
        stall_ordered: true,
        ..Default::default()
    };
    let (input_tx, input_rx) = input();
    // A tiny event queue: it only empties if the loop keeps reading.
    let (events_tx, events_rx) = mpsc::channel(2);
    let mut term = terminal();
    let task = tokio::spawn({
        let port = port.clone();
        async move { run_loop(&mut term, input_rx, app, port, events_rx).await }
    });
    // Submit text: its ordered send never completes.
    for c in "hello".chars() {
        input_tx.send(Ok(ch(c))).await.unwrap();
    }
    input_tx.send(Ok(key(KeyCode::Enter))).await.unwrap();
    input_tx.send(Ok(key(KeyCode::Enter))).await.unwrap();
    // Far more events than the queue holds must all be accepted in bounded time.
    events_tx
        .send(RuntimeEvent::TurnStarted(TurnId(1)))
        .await
        .unwrap();
    for i in 0..2_000 {
        tokio::time::timeout(
            WAIT,
            events_tx.send(RuntimeEvent::TextDelta {
                turn: TurnId(1),
                text: format!("{i} "),
            }),
        )
        .await
        .expect("the loop stopped draining runtime events")
        .unwrap();
    }
    // Escape's Cancel is delivered although the ordered lane is wedged.
    input_tx.send(Ok(key(KeyCode::Esc))).await.unwrap();
    until("cancel", || {
        port.sent().contains(&RuntimeCommand::Cancel).then_some(())
    })
    .await;
    assert!(
        !port
            .sent()
            .iter()
            .any(|c| matches!(c, RuntimeCommand::Submit(_))),
        "stalled by design"
    );
    input_tx.send(Ok(ctrl('q'))).await.unwrap();
    tokio::time::timeout(WAIT, task)
        .await
        .expect("loop exits")
        .unwrap()
        .unwrap();
    assert_eq!(*port.shutdowns.lock().unwrap(), 1);
}

#[tokio::test]
async fn approval_flow_fetches_the_proposal_then_resolves_through_the_keyboard() {
    let (app, root) = app();
    let port = FakePort::default();
    port.proposals.lock().unwrap().push_back((
        id("t1-c1"),
        Some(proposal(
            "t1-c1",
            "shell",
            serde_json::json!({"command":"ls"}),
            root,
            None,
        )),
    ));
    let (input_tx, input_rx) = input();
    let (events_tx, events_rx) = mpsc::channel(16);
    let mut term = terminal();
    let task = tokio::spawn({
        let port = port.clone();
        async move {
            let result = run_loop(&mut term, input_rx, app, port, events_rx).await;
            (result, term)
        }
    });
    events_tx
        .send(RuntimeEvent::TurnStarted(TurnId(1)))
        .await
        .unwrap();
    events_tx
        .send(RuntimeEvent::ToolProposed {
            turn: TurnId(1),
            call: id("t1-c1"),
            tool: "shell".into(),
        })
        .await
        .unwrap();
    events_tx
        .send(RuntimeEvent::ApprovalRequested(id("t1-c1")))
        .await
        .unwrap();
    // Until the proposal arrives the key is ignored (safe); keep pressing until it lands.
    until("resolution", || {
        input_tx.try_send(Ok(ch('o'))).ok();
        port.sent()
            .iter()
            .any(|c| {
                matches!(
                    c,
                    RuntimeCommand::ResolveApproval {
                        action: ApprovalAction::AllowOnce,
                        ..
                    }
                )
            })
            .then_some(())
    })
    .await;
    let resolutions = port
        .sent()
        .iter()
        .filter(|c| matches!(c, RuntimeCommand::ResolveApproval { .. }))
        .count();
    assert_eq!(
        resolutions, 1,
        "a held or repeated key resolves the call once"
    );
    input_tx.send(Ok(ctrl('q'))).await.unwrap();
    let (result, term) = tokio::time::timeout(WAIT, task).await.unwrap().unwrap();
    result.unwrap();
    let drawn: String = term
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(drawn.contains("Conversation"), "the loop drew frames");
}

#[tokio::test]
async fn an_unreadable_proposal_denies_the_call() {
    let (app, _) = app();
    let port = FakePort {
        fail_proposal: true,
        ..Default::default()
    };
    let (input_tx, input_rx) = input();
    let (events_tx, events_rx) = mpsc::channel(16);
    let mut term = terminal();
    let task = tokio::spawn({
        let port = port.clone();
        async move { run_loop(&mut term, input_rx, app, port, events_rx).await }
    });
    events_tx
        .send(RuntimeEvent::ApprovalRequested(id("t1-c9")))
        .await
        .unwrap();
    until("deny", || {
        port.sent()
            .contains(&RuntimeCommand::ResolveApproval {
                call: id("t1-c9"),
                action: ApprovalAction::Deny,
                confirmation: false,
            })
            .then_some(())
    })
    .await;
    input_tx.send(Ok(ctrl('c'))).await.unwrap();
    tokio::time::timeout(WAIT, task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn loop_ends_when_the_runtime_stops_and_reports_terminal_errors() {
    // Runtime gone: clean exit.
    let (first, _) = app();
    let port = FakePort::default();
    let (_keep, input_rx) = input();
    let (events_tx, events_rx) = mpsc::channel(4);
    let mut term = terminal();
    drop(events_tx);
    tokio::time::timeout(WAIT, run_loop(&mut term, input_rx, first, port, events_rx))
        .await
        .unwrap()
        .unwrap();
    // Input failure: an error, not a hang.
    let (app, _) = app();
    let (input_tx, input_rx) = input();
    let (_events_tx, events_rx) = mpsc::channel(4);
    let mut term = terminal();
    input_tx
        .send(Err(std::io::Error::other("boom")))
        .await
        .unwrap();
    let error = tokio::time::timeout(
        WAIT,
        run_loop(&mut term, input_rx, app, FakePort::default(), events_rx),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert!(matches!(error, AppError::Terminal(_)));
}

#[tokio::test]
async fn a_cancel_drops_submissions_still_buffered_before_it() {
    let (app, _) = app();
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let port = FakePort {
        gate: Some(gate.clone()),
        ..Default::default()
    };
    let (input_tx, input_rx) = input();
    let (events_tx, events_rx) = mpsc::channel(16);
    let mut term = terminal();
    let task = tokio::spawn({
        let port = port.clone();
        async move { run_loop(&mut term, input_rx, app, port, events_rx).await }
    });
    let submit = |text: &'static str| {
        let input_tx = input_tx.clone();
        async move {
            for c in text.chars() {
                input_tx.send(Ok(ch(c))).await.unwrap();
            }
            input_tx.send(Ok(key(KeyCode::Enter))).await.unwrap();
        }
    };
    // "one" is in flight (its send is blocked); "two" and "three" wait behind it.
    submit("one").await;
    until("first send started", || {
        (port.started.load(std::sync::atomic::Ordering::SeqCst) == 1).then_some(())
    })
    .await;
    submit("two").await;
    submit("three").await;
    input_tx.send(Ok(key(KeyCode::Esc))).await.unwrap();
    until("cancel", || {
        port.sent().contains(&RuntimeCommand::Cancel).then_some(())
    })
    .await;
    // Unblock the runtime, then send one more after the cancel as a barrier: the lane is FIFO,
    // so everything buffered earlier has been sent or dropped by the time it arrives.
    gate.add_permits(100);
    submit("four").await;
    until("barrier", || {
        port.sent()
            .contains(&RuntimeCommand::Submit("four".into()))
            .then_some(())
    })
    .await;
    let submitted: Vec<String> = port
        .sent()
        .into_iter()
        .filter_map(|c| match c {
            RuntimeCommand::Submit(t) => Some(t),
            _ => None,
        })
        .collect();
    assert_eq!(
        submitted,
        vec!["one", "four"],
        "pre-cancel submissions must not start a turn"
    );
    input_tx.send(Ok(ctrl('q'))).await.unwrap();
    tokio::time::timeout(WAIT, task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    drop(events_tx);
}

#[tokio::test]
async fn a_proposal_fetch_that_dies_is_reaped_and_denied_while_the_loop_runs() {
    let (app, _) = app();
    let port = FakePort {
        panic_proposal: true,
        ..Default::default()
    };
    let (input_tx, input_rx) = input();
    let (events_tx, events_rx) = mpsc::channel(16);
    let mut term = terminal();
    let task = tokio::spawn({
        let port = port.clone();
        async move { run_loop(&mut term, input_rx, app, port, events_rx).await }
    });
    events_tx
        .send(RuntimeEvent::ApprovalRequested(id("t1-c7")))
        .await
        .unwrap();
    until("deny of the dead fetch", || {
        port.sent()
            .contains(&RuntimeCommand::ResolveApproval {
                call: id("t1-c7"),
                action: ApprovalAction::Deny,
                confirmation: false,
            })
            .then_some(())
    })
    .await;
    input_tx.send(Ok(ctrl('q'))).await.unwrap();
    tokio::time::timeout(WAIT, task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn many_completed_proposal_fetches_do_not_stall_the_loop() {
    let (app, _) = app();
    let port = FakePort::default();
    let (input_tx, input_rx) = input();
    let (events_tx, events_rx) = mpsc::channel(16);
    let mut term = terminal();
    let task = tokio::spawn({
        let port = port.clone();
        async move { run_loop(&mut term, input_rx, app, port, events_rx).await }
    });
    for i in 0..500 {
        events_tx
            .send(RuntimeEvent::ApprovalRequested(id(&format!("t1-c{i}"))))
            .await
            .unwrap();
    }
    input_tx.send(Ok(ctrl('q'))).await.unwrap();
    tokio::time::timeout(WAIT, task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn an_undeliverable_save_releases_the_dialog_so_the_user_can_retry() {
    let (app, _) = app();
    let port = FakePort {
        fail_changes: true,
        ..Default::default()
    };
    let (input_tx, input_rx) = input();
    let (_events_tx, events_rx) = mpsc::channel(16);
    let mut term = terminal();
    let task = tokio::spawn({
        let port = port.clone();
        async move { run_loop(&mut term, input_rx, app, port, events_rx).await }
    });
    // Open Settings > Edit settings and change the coding model.
    input_tx.send(Ok(alt('t'))).await.unwrap();
    input_tx.send(Ok(key(KeyCode::Enter))).await.unwrap();
    for c in "local/beta".chars() {
        input_tx.send(Ok(ch(c))).await.unwrap();
    }
    let attempts = |n| {
        let port = port.clone();
        until("a delivery attempt", move || {
            (port.attempts.load(std::sync::atomic::Ordering::SeqCst) >= n).then_some(())
        })
    };
    input_tx.send(Ok(key(KeyCode::Enter))).await.unwrap();
    attempts(1).await;
    // The failed delivery must release the latch: a second Enter sends again.
    input_tx.send(Ok(key(KeyCode::Enter))).await.unwrap();
    attempts(2).await;
    input_tx.send(Ok(ctrl('q'))).await.unwrap();
    tokio::time::timeout(WAIT, task)
        .await
        .expect("loop exits")
        .unwrap()
        .unwrap();
}

/// A writer the test can read while the loop owns the terminal.
#[derive(Clone, Default)]
struct Shared(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Shared {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The copy key's OSC 52 sequence reaches the terminal through the backend's own writer.
#[tokio::test]
async fn the_copy_key_writes_osc52_through_the_backend_writer() {
    use turbo_rig_core::{
        FlowId, ServerId,
        auth::{AuthEvent, PendingSignIn, SensitiveUrl},
    };
    let (mut app, _) = app();
    app.auth_event(AuthEvent::SignInReady {
        server: ServerId("alpha".into()),
        pending: PendingSignIn {
            id: FlowId("f1".into()),
            authorization_url: SensitiveUrl::new("https://issuer.example.com/authorize?state=s1"),
            expires_at: std::time::SystemTime::now(),
            redirect_origin_summary: "http://127.0.0.1:47683".into(),
        },
    });
    let out = Shared::default();
    // A fixed viewport, so no tty is queried for the size (CI has none).
    let mut term = Terminal::with_options(
        ratatui::backend::CrosstermBackend::new(out.clone()),
        ratatui::TerminalOptions {
            viewport: ratatui::Viewport::Fixed(ratatui::layout::Rect::new(0, 0, 100, 30)),
        },
    )
    .unwrap();
    let (input_tx, input_rx) = input();
    let (_events_tx, events_rx) = mpsc::channel(8);
    let task = tokio::spawn(async move {
        run_loop(&mut term, input_rx, app, FakePort::default(), events_rx).await
    });
    input_tx.send(Ok(key(KeyCode::Char('c')))).await.unwrap();
    let want: &[u8] = b"\x1b]52;c;aHR0cHM6Ly9pc3N1ZXIuZXhhbXBsZS5jb20vYXV0aG9yaXplP3N0YXRlPXMx\x07";
    until("the OSC 52 bytes", || {
        out.0
            .lock()
            .unwrap()
            .windows(want.len())
            .any(|w| w == want)
            .then_some(())
    })
    .await;
    task.abort();
}

fn screen_text(term: &Terminal<TestBackend>) -> String {
    let buffer = term.backend().buffer();
    (0..buffer.area.height)
        .map(|y| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol().to_string())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Yield until the loop has received every sent event (the channel's capacity is back to full);
/// it applies an event in the same poll that receives it. A fixed yield count is not enough:
/// the loop's `select!` polls its branches in random order (#62).
async fn taken(events: &mpsc::Sender<RuntimeEvent>) {
    for _ in 0..10_000 {
        if events.capacity() == events.max_capacity() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("the loop never took the sent event");
}

/// Run the loop on a paused clock: a turn starts, three seconds pass, then optionally the turn
/// finishes and ten more pass. Returns the final screen.
async fn status_after(finish: bool) -> String {
    let (app, _) = app();
    let port = FakePort::default();
    let (_input_tx, input_rx) = input();
    let (events_tx, events_rx) = mpsc::channel(8);
    let mut term = Terminal::new(TestBackend::new(140, 30)).unwrap();
    let task = tokio::spawn(async move {
        let result = run_loop(&mut term, input_rx, app, port, events_rx).await;
        (result, term)
    });
    events_tx
        .send(RuntimeEvent::TurnStarted(TurnId(1)))
        .await
        .unwrap();
    // The clock must not move until the loop has taken the event: it stamps the turn's start.
    taken(&events_tx).await;
    for _ in 0..3 {
        tokio::time::advance(Duration::from_secs(1)).await;
    }
    if finish {
        events_tx
            .send(RuntimeEvent::TurnFinished {
                turn: TurnId(1),
                outcome: turbo_rig_core::TurnOutcome::Completed,
            })
            .await
            .unwrap();
        taken(&events_tx).await;
        tokio::time::advance(Duration::from_secs(10)).await;
    }
    // Ending the event stream ends the loop, which draws its final state.
    drop(events_tx);
    let (result, term) = task.await.unwrap();
    result.unwrap();
    screen_text(&term)
}

/// The loop's own timer advances the elapsed seconds with no events and no input, on a paused
/// clock (nothing sleeps).
#[tokio::test(start_paused = true)]
async fn the_loop_ticks_the_status_while_a_turn_runs() {
    let text = status_after(false).await;
    assert!(text.contains("Waiting for model… 3s"), "{text}");
}

/// After the turn ends the row is idle, and the clock moving on does not bring text back.
#[tokio::test(start_paused = true)]
async fn the_status_is_idle_after_the_turn_ends_even_as_time_passes() {
    let text = status_after(true).await;
    assert!(text.contains("| idle |"), "{text}");
    assert!(!text.contains("Waiting for model"), "{text}");
}
