//! Asynchronous select loop joining terminal input, runtime events and drawing.
//!
//! The loop never awaits a runtime command: sends go through two pump tasks that mirror the
//! runtime's urgent and ordered lanes, so a stalled ordered lane cannot delay a cancel or an
//! approval, and the loop keeps draining runtime events (the runtime refuses ordered commands
//! once its consumer stops reading).

use std::time::Duration;

use crossterm::event::Event;
use futures::{Stream, StreamExt};
use ratatui::{Terminal, backend::Backend};
use tokio::{
    sync::mpsc,
    task::JoinSet,
    time::{MissedTickBehavior, interval, sleep},
};
use turbo_rig_core::{
    AppError, AppFuture, CallId, RuntimeCommand, RuntimeEvent, approval::ToolProposal,
    runtime::RuntimeHandle,
};

use crate::app::TuiApp;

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
}

enum Internal {
    Proposal(CallId, Box<Result<Option<ToolProposal>, AppError>>),
    SendFailed,
}

async fn pump<P: RuntimePort>(
    port: P,
    mut commands: mpsc::Receiver<RuntimeCommand>,
    notes: mpsc::Sender<Internal>,
) {
    while let Some(command) = commands.recv().await {
        if port.send(command).await.is_err() {
            let _ = notes.try_send(Internal::SendFailed);
        }
    }
}

struct Lanes {
    urgent: mpsc::Sender<RuntimeCommand>,
    ordered: mpsc::Sender<RuntimeCommand>,
}

impl Lanes {
    fn dispatch(&self, app: &mut TuiApp, commands: Vec<RuntimeCommand>) {
        for command in commands {
            let lane = match command {
                // Exit is performed by the loop itself, through `RuntimePort::shutdown`.
                RuntimeCommand::Shutdown => continue,
                RuntimeCommand::Cancel | RuntimeCommand::ResolveApproval { .. } => &self.urgent,
                _ => &self.ordered,
            };
            if lane.try_send(command).is_err() {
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
    B: Backend,
    S: Stream<Item = std::io::Result<Event>> + Unpin,
    P: RuntimePort,
{
    let mut tasks = JoinSet::new();
    let (urgent, urgent_rx) = mpsc::channel(LANE);
    let (ordered, ordered_rx) = mpsc::channel(LANE);
    let (notes_tx, mut notes) = mpsc::channel::<Internal>(LANE);
    tasks.spawn(pump(port.clone(), urgent_rx, notes_tx.clone()));
    tasks.spawn(pump(port.clone(), ordered_rx, notes_tx.clone()));
    let lanes = Lanes { urgent, ordered };
    let mut tick = interval(FRAME);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut dirty = true;
    let mut result = Ok(());
    loop {
        tokio::select! {
            event = events.recv() => {
                let Some(event) = event else { break };
                apply_runtime(&mut app, event, &port, &notes_tx, &mut tasks);
                for _ in 0..DRAIN_BATCH {
                    match events.try_recv() {
                        Ok(event) => apply_runtime(&mut app, event, &port, &notes_tx, &mut tasks),
                        Err(_) => break,
                    }
                }
                dirty = true;
            }
            note = notes.recv() => {
                match note {
                    Some(Internal::Proposal(call, result)) => match *result {
                        Ok(proposal) => app.set_proposal(&call, proposal.as_ref()),
                        Err(_) => app.proposal_unavailable(&call),
                    },
                    Some(Internal::SendFailed) => {
                        let _ = app.update(RuntimeEvent::Error(
                            "A command could not be delivered; the runtime may have stopped.".into(),
                        ));
                    }
                    None => {}
                }
                dirty = true;
            }
            terminal_event = input.next() => {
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
            _ = tick.tick() => {
                if dirty {
                    if terminal.draw(|frame| app.render(frame)).is_err() {
                        result = Err(AppError::Terminal("drawing"));
                        break;
                    }
                    dirty = false;
                }
            }
        }
        let commands = app.take_commands();
        lanes.dispatch(&mut app, commands);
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
    result
}

fn apply_runtime<P: RuntimePort>(
    app: &mut TuiApp,
    event: RuntimeEvent,
    port: &P,
    notes: &mpsc::Sender<Internal>,
    tasks: &mut JoinSet<()>,
) {
    if let RuntimeEvent::ApprovalRequested(call) = &event {
        let (port, notes, call) = (port.clone(), notes.clone(), call.clone());
        tasks.spawn(async move {
            let proposal = port.proposal(&call).await;
            let _ = notes
                .send(Internal::Proposal(call, Box::new(proposal)))
                .await;
        });
    }
    let _ = app.update(event);
}
