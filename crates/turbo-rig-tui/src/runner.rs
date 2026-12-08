//! Asynchronous select loop joining terminal input, runtime events and drawing.
//!
//! The loop never awaits a runtime command: sends go through two pump tasks that mirror the
//! runtime's urgent and ordered lanes, so a stalled ordered lane cannot delay a cancel or an
//! approval, and the loop keeps draining runtime events (the runtime refuses ordered commands
//! once its consumer stops reading).

use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use crossterm::event::Event;
use futures::{Stream, StreamExt};
use ratatui::{Terminal, backend::Backend};
use tokio::{
    sync::mpsc,
    task::{self, JoinSet},
    time::{Instant, MissedTickBehavior, interval, sleep, sleep_until},
};
use turbo_rig_core::{
    AppError, AppFuture, CallId, RuntimeCommand, RuntimeEvent, approval::ToolProposal,
    auth::AuthEvent, config::ConfigSnapshot, runtime::RuntimeHandle,
};

use crate::{app::TuiApp, clipboard::BackendOutput};

const FRAME: Duration = Duration::from_millis(33);
const SHUTDOWN_BOUND: Duration = Duration::from_secs(15);
const LANE: usize = 64;
const DRAIN_BATCH: usize = 256;

/// The runtime as the frontend sees it. Implemented by [`RuntimeHandle`]; tests supply fakes.
pub trait RuntimePort: Clone + Send + Sync + 'static {
    /// Send a command (may wait for queue space).
    fn send(&self, command: RuntimeCommand) -> AppFuture<'_, ()>;
    /// The exact pending proposal for an approval, or `None` once it is gone.
    fn proposal(&self, call: &CallId) -> AppFuture<'_, Option<ToolProposal>>;
    /// Stop the runtime.
    fn shutdown(&self) -> AppFuture<'_, ()>;
    /// The effective settings and project trust state as the runtime holds them.
    fn settings(&self) -> AppFuture<'_, ConfigSnapshot> {
        Box::pin(async { Err(AppError::RuntimeUnavailable) })
    }
    /// The auth-only event channel (consent URLs and sign-in results), once; `None` when the
    /// port has none.
    fn take_auth_events(&self) -> Option<mpsc::Receiver<AuthEvent>> {
        None
    }
}

impl RuntimePort for RuntimeHandle {
    fn send(&self, command: RuntimeCommand) -> AppFuture<'_, ()> {
        RuntimeHandle::send(self, command)
    }
    fn proposal(&self, call: &CallId) -> AppFuture<'_, Option<ToolProposal>> {
        RuntimeHandle::proposal(self, call)
    }
    fn shutdown(&self) -> AppFuture<'_, ()> {
        RuntimeHandle::shutdown(self)
    }
    fn settings(&self) -> AppFuture<'_, ConfigSnapshot> {
        RuntimeHandle::settings(self)
    }
    fn take_auth_events(&self) -> Option<mpsc::Receiver<AuthEvent>> {
        RuntimeHandle::take_auth_events(self)
    }
}

enum Internal {
    Proposal(CallId, Box<Result<Option<ToolProposal>, AppError>>),
    Settings(Box<Result<ConfigSnapshot, AppError>>),
    /// A command could not be delivered; the flag says whether it was a configuration change.
    SendFailed(bool),
}

/// A command with the cancel generation it was typed in.
type Stamped = (u64, RuntimeCommand);

/// Sends commands to the runtime in order. With `generation`, a `Submit` typed before the latest
/// Cancel is dropped: the runtime numbers a command only when its `send` is first polled, so one
/// still buffered here would otherwise be numbered after the Cancel and start a new turn.
async fn pump<P: RuntimePort>(
    port: P,
    mut commands: mpsc::Receiver<Stamped>,
    notes: mpsc::Sender<Internal>,
    generation: Option<Arc<AtomicU64>>,
) {
    while let Some((stamp, command)) = commands.recv().await {
        if let Some(generation) = &generation
            && matches!(command, RuntimeCommand::Submit(_))
            && stamp != generation.load(Ordering::SeqCst)
        {
            continue;
        }
        let change = TuiApp::is_change(&command);
        if port.send(command).await.is_err() {
            if change {
                // The only completion signal for a change that never reached the runtime, so
                // it is never dropped: wait for room (the loop always drains notes).
                let _ = notes.send(Internal::SendFailed(true)).await;
            } else {
                let _ = notes.try_send(Internal::SendFailed(false));
            }
        }
    }
}

struct Lanes {
    urgent: mpsc::Sender<Stamped>,
    ordered: mpsc::Sender<Stamped>,
    cancels: Arc<AtomicU64>,
}

/// Outstanding proposal fetches, reaped as they finish so completed tasks never accumulate.
#[derive(Default)]
struct Fetches {
    set: JoinSet<()>,
    calls: HashMap<task::Id, CallId>,
}

impl Fetches {
    fn spawn<P: RuntimePort>(&mut self, port: &P, notes: &mpsc::Sender<Internal>, call: CallId) {
        let (port, notes, task_call) = (port.clone(), notes.clone(), call.clone());
        let handle = self.set.spawn(async move {
            let proposal = port.proposal(&task_call).await;
            let _ = notes
                .send(Internal::Proposal(task_call, Box::new(proposal)))
                .await;
        });
        self.calls.insert(handle.id(), call);
    }

    /// Fetch the runtime's settings after a change; the result arrives as `Internal::Settings`.
    fn settings<P: RuntimePort>(&mut self, port: &P, notes: &mpsc::Sender<Internal>) {
        if self.set.len() > 8 {
            return;
        }
        let (port, notes) = (port.clone(), notes.clone());
        self.set.spawn(async move {
            let snapshot = port.settings().await;
            let _ = notes.send(Internal::Settings(Box::new(snapshot))).await;
        });
    }

    /// The call whose fetch task died before reporting (a panic), if the join was such a failure.
    fn reaped(&mut self, joined: Result<(task::Id, ()), task::JoinError>) -> Option<CallId> {
        match joined {
            Ok((id, ())) => {
                self.calls.remove(&id);
                None
            }
            Err(error) => self.calls.remove(&error.id()),
        }
    }
}

impl Lanes {
    fn dispatch(&self, app: &mut TuiApp, commands: Vec<RuntimeCommand>) {
        for command in commands {
            let lane = match command {
                // Exit is performed by the loop itself, through `RuntimePort::shutdown`.
                RuntimeCommand::Shutdown => continue,
                RuntimeCommand::Cancel => {
                    // Submissions still buffered before this point must not outlive it.
                    self.cancels.fetch_add(1, Ordering::SeqCst);
                    &self.urgent
                }
                RuntimeCommand::ResolveApproval { .. }
                | RuntimeCommand::RefreshModels(_)
                | RuntimeCommand::BeginSignIn(_)
                | RuntimeCommand::CompleteSignIn { .. }
                | RuntimeCommand::CancelSignIn(_)
                | RuntimeCommand::SignOut(_) => &self.urgent,
                _ => &self.ordered,
            };
            let stamp = self.cancels.load(Ordering::SeqCst);
            let change = TuiApp::is_change(&command);
            if lane.try_send((stamp, command)).is_err() {
                if change {
                    app.change_not_delivered();
                }
                let _ = app.update(RuntimeEvent::Error(
                    "Command not sent: the runtime queue is full.".into(),
                ));
            }
        }
    }
}

/// Run the interface until the user exits, the runtime stops, or the terminal fails.
///
/// # Errors
/// Returns an error when drawing or reading terminal input fails.
pub async fn run_loop<B, S, P>(
    terminal: &mut Terminal<B>,
    mut input: S,
    mut app: TuiApp,
    port: P,
    mut events: mpsc::Receiver<RuntimeEvent>,
) -> Result<(), AppError>
where
    B: Backend + BackendOutput,
    S: Stream<Item = std::io::Result<Event>> + Unpin,
    P: RuntimePort,
{
    let mut tasks = JoinSet::new();
    let (urgent, urgent_rx) = mpsc::channel(LANE);
    let (ordered, ordered_rx) = mpsc::channel(LANE);
    let (notes_tx, mut notes) = mpsc::channel::<Internal>(LANE);
    let cancels = Arc::new(AtomicU64::new(0));
    tasks.spawn(pump(port.clone(), urgent_rx, notes_tx.clone(), None));
    tasks.spawn(pump(
        port.clone(),
        ordered_rx,
        notes_tx.clone(),
        Some(cancels.clone()),
    ));
    let lanes = Lanes {
        urgent,
        ordered,
        cancels,
    };
    let mut fetches = Fetches::default();
    let mut auth = port.take_auth_events();
    let mut tick = interval(FRAME);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    // The app's clock is an offset from here, so a paused tokio clock drives it in tests.
    let start = Instant::now();
    let mut dirty = true;
    let mut result = Ok(());
    loop {
        // Armed only while a turn is active (or a submission waits): idle means no timer.
        let wake = app.next_wakeup().map(|offset| start + offset);
        tokio::select! {
            () = wait_until(wake) => {
                // Redraw only when the status text actually changed.
                dirty |= app.set_now(start.elapsed());
            }
            event = events.recv() => {
                // Even when the stream ended: the final frame must show the clock's latest text.
                dirty |= app.set_now(start.elapsed());
                let Some(event) = event else { break };
                apply_runtime(&mut app, event, &port, &notes_tx, &mut fetches);
                for _ in 0..DRAIN_BATCH {
                    match events.try_recv() {
                        Ok(event) => apply_runtime(&mut app, event, &port, &notes_tx, &mut fetches),
                        Err(_) => break,
                    }
                }
                dirty = true;
            }
            Some(event) = next_auth(&mut auth) => {
                app.set_now(start.elapsed());
                app.auth_event(event);
                dirty = true;
            }
            Some(joined) = fetches.set.join_next_with_id(), if !fetches.set.is_empty() => {
                app.set_now(start.elapsed());
                // A fetch that died without reporting must not leave the dialog loading forever.
                if let Some(call) = fetches.reaped(joined) {
                    app.proposal_unavailable(&call);
                }
                dirty = true;
            }
            note = notes.recv() => {
                app.set_now(start.elapsed());
                match note {
                    Some(Internal::Proposal(call, result)) => match *result {
                        Ok(proposal) => app.set_proposal(&call, proposal.as_ref()),
                        Err(_) => app.proposal_unavailable(&call),
                    },
                    Some(Internal::Settings(result)) => {
                        if let Ok(snapshot) = *result {
                            app.set_snapshot(snapshot);
                        }
                    }
                    Some(Internal::SendFailed(change)) => {
                        if change {
                            app.change_not_delivered();
                        }
                        let _ = app.update(RuntimeEvent::Error(
                            "A command could not be delivered; the runtime may have stopped.".into(),
                        ));
                    }
                    None => {}
                }
                dirty = true;
            }
            terminal_event = input.next() => {
                app.set_now(start.elapsed());
                match terminal_event {
                    Some(Ok(event)) => {
                        let commands = app.handle(event);
                        lanes.dispatch(&mut app, commands);
                        dirty = true;
                    }
                    Some(Err(_)) => {
                        result = Err(AppError::Terminal("reading input"));
                        break;
                    }
                    None => break,
                }
            }
            // Only while something changed: an idle interface wakes for nothing.
            _ = tick.tick(), if dirty => {
                if terminal.draw(|frame| app.render(frame)).is_err() {
                    result = Err(AppError::Terminal("drawing"));
                    break;
                }
                dirty = false;
            }
        }
        let commands = app.take_commands();
        lanes.dispatch(&mut app, commands);
        // Terminal-clipboard escapes go out before the next frame, through the backend's writer.
        let output = app.take_terminal_output();
        if !output.is_empty() {
            let _ = terminal.backend_mut().write_raw(&output);
        }
        if app.should_quit() {
            break;
        }
    }
    drop(lanes);
    if dirty {
        // Show the final state (also what a test backend inspects afterwards).
        let _ = terminal.draw(|frame| app.render(frame));
    }
    // Stop the runtime while still draining its events, so a full queue cannot hold it open.
    let drain = async { while events.recv().await.is_some() {} };
    tokio::select! {
        _ = port.shutdown() => {}
        () = drain => {}
        () = sleep(SHUTDOWN_BOUND) => {}
    }
    tasks.abort_all();
    fetches.set.abort_all();
    result
}

/// Sleep until `deadline`, or forever when there is none.
async fn wait_until(deadline: Option<Instant>) {
    match deadline {
        Some(at) => sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// The next auth event, or never when the port has no auth channel or it closed.
async fn next_auth(auth: &mut Option<mpsc::Receiver<AuthEvent>>) -> Option<AuthEvent> {
    match auth {
        Some(rx) => match rx.recv().await {
            Some(event) => Some(event),
            None => {
                *auth = None;
                std::future::pending().await
            }
        },
        None => std::future::pending().await,
    }
}

fn apply_runtime<P: RuntimePort>(
    app: &mut TuiApp,
    event: RuntimeEvent,
    port: &P,
    notes: &mpsc::Sender<Internal>,
    fetches: &mut Fetches,
) {
    if let RuntimeEvent::ApprovalRequested(call) = &event {
        fetches.spawn(port, notes, call.clone());
    }
    // `ApprovalMode` follows every persistent decision (an always-allow grant is a settings
    // save made outside the dialogs), so the Permissions dialog must not keep the old grants
    // and generation.
    if matches!(
        event,
        RuntimeEvent::ConfigReloaded { .. }
            | RuntimeEvent::SettingsResult { .. }
            | RuntimeEvent::ApprovalMode { .. }
    ) {
        fetches.settings(port, notes);
    }
    let _ = app.update(event);
}

#[cfg(test)]
mod tests {
    use super::*;
    use turbo_rig_core::{Scope, config::SettingsPatch};

    /// A runtime that is gone: every send fails, and says it was tried.
    #[derive(Clone)]
    struct Gone(Arc<tokio::sync::Notify>);

    impl RuntimePort for Gone {
        fn send(&self, _: RuntimeCommand) -> AppFuture<'_, ()> {
            Box::pin(async {
                self.0.notify_one();
                Err(AppError::RuntimeUnavailable)
            })
        }
        fn proposal(&self, _: &CallId) -> AppFuture<'_, Option<ToolProposal>> {
            Box::pin(async { Err(AppError::RuntimeUnavailable) })
        }
        fn shutdown(&self) -> AppFuture<'_, ()> {
            Box::pin(async { Ok(()) })
        }
    }

    #[tokio::test]
    async fn an_undelivered_change_is_reported_even_when_the_notes_queue_is_full() {
        let (notes_tx, mut notes) = mpsc::channel::<Internal>(1);
        // The queue is full (a proposal reply nobody has read yet).
        notes_tx
            .try_send(Internal::SendFailed(false))
            .unwrap_or_else(|_| panic!("fill"));
        let (commands, commands_rx) = mpsc::channel::<Stamped>(4);
        let tried = Arc::new(tokio::sync::Notify::new());
        let pump = tokio::spawn(pump(Gone(tried.clone()), commands_rx, notes_tx, None));
        commands
            .send((
                0,
                RuntimeCommand::SaveSettings {
                    scope: Scope::Global,
                    patch: SettingsPatch::default(),
                    expected_generation: 0,
                },
            ))
            .await
            .unwrap_or_else(|_| panic!("send"));
        drop(commands);
        let bound = Duration::from_secs(10);
        // On this single-threaded runtime the pump reports the failure in the same poll as the
        // failed send, so by the time this resumes it has done so against the full queue.
        tokio::time::timeout(bound, tried.notified()).await.unwrap();
        let first = tokio::time::timeout(bound, notes.recv()).await.unwrap();
        assert!(
            matches!(first, Some(Internal::SendFailed(false))),
            "the filler"
        );
        // Dropped with `try_send`, the pump would end and the channel close (`None`) here.
        let second = tokio::time::timeout(bound, notes.recv()).await.unwrap();
        assert!(
            matches!(second, Some(Internal::SendFailed(true))),
            "the change's failure must arrive"
        );
        tokio::time::timeout(bound, pump).await.unwrap().unwrap();
    }
}
