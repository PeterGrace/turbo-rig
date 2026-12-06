//! Terminal restoration on every exit path, with a fake driver: no real terminal.
use std::{
    io,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, Mutex},
};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};
use tokio::sync::mpsc;
use turbo_rig::terminal::{TerminalDriver, TerminalGuard, run_session};
use turbo_rig_core::{
    AppError, AppFuture, CallId, RuntimeCommand,
    approval::ToolProposal,
    config::{CliOverrides, ConfigLoader, ConfigPaths, EnvOverrides},
};
use turbo_rig_tui::{RuntimePort, TuiApp};

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<&'static str>>>);
impl Log {
    fn ops(&self) -> Vec<&'static str> {
        self.0.lock().unwrap().clone()
    }
}

struct FakeDriver {
    log: Log,
    fail_enter: bool,
    fail_leave: bool,
}
impl FakeDriver {
    fn new(log: &Log) -> Self {
        Self {
            log: log.clone(),
            fail_enter: false,
            fail_leave: false,
        }
    }
}
impl TerminalDriver for FakeDriver {
    fn enter(&mut self) -> io::Result<()> {
        // A partial enter: raw mode succeeded before the failing step.
        self.log.0.lock().unwrap().push("enter");
        if self.fail_enter {
            Err(io::Error::other("enter failed"))
        } else {
            Ok(())
        }
    }
    fn leave(&mut self) -> io::Result<()> {
        self.log.0.lock().unwrap().push("leave");
        if self.fail_leave {
            Err(io::Error::other("leave failed"))
        } else {
            Ok(())
        }
    }
}

#[derive(Clone)]
struct Port(Log);
impl RuntimePort for Port {
    fn send(&self, _: RuntimeCommand) -> AppFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    fn proposal(&self, _: &CallId) -> AppFuture<'_, Option<ToolProposal>> {
        Box::pin(async { Ok(None) })
    }
    fn shutdown(&self) -> AppFuture<'_, ()> {
        let log = self.0.clone();
        Box::pin(async move {
            log.0.lock().unwrap().push("shutdown");
            Ok(())
        })
    }
}

fn app() -> TuiApp {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let global = dir.path().join("global");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(&global).unwrap();
    let paths = ConfigPaths::discover(Some(&project), Some(&global)).unwrap();
    let snapshot =
        ConfigLoader::load(&paths, &EnvOverrides::default(), &CliOverrides::default()).unwrap();
    TuiApp::new(snapshot)
}

fn quit() -> io::Result<Event> {
    Ok(Event::Key(KeyEvent {
        code: KeyCode::Char('q'),
        modifiers: KeyModifiers::CONTROL,
        kind: KeyEventKind::Press,
        state: KeyEventState::NONE,
    }))
}

fn input(items: Vec<io::Result<Event>>) -> impl futures::Stream<Item = io::Result<Event>> + Unpin {
    futures::stream::iter(items)
}

async fn session(
    driver: FakeDriver,
    log: &Log,
    items: Vec<io::Result<Event>>,
) -> Result<(), AppError> {
    let (_tx, events) = mpsc::channel(4);
    run_session(
        driver,
        Terminal::new(TestBackend::new(100, 30)).unwrap(),
        input(items),
        app(),
        Port(log.clone()),
        events,
    )
    .await
}

#[tokio::test]
async fn restores_after_a_normal_exit_once_the_runtime_has_stopped() {
    let log = Log::default();
    session(FakeDriver::new(&log), &log, vec![quit()])
        .await
        .unwrap();
    assert_eq!(
        log.ops(),
        vec!["enter", "shutdown", "leave"],
        "leave happens exactly once, last"
    );
}

#[tokio::test]
async fn restores_after_an_error() {
    let log = Log::default();
    let error = session(
        FakeDriver::new(&log),
        &log,
        vec![Err(io::Error::other("input broke"))],
    )
    .await
    .unwrap_err();
    assert!(matches!(error, AppError::Terminal(_)), "{error:?}");
    assert_eq!(log.ops().iter().filter(|o| **o == "leave").count(), 1);
    assert_eq!(log.ops().last(), Some(&"leave"));
}

#[tokio::test]
async fn a_failed_or_partial_enter_is_undone_and_the_loop_never_runs() {
    let log = Log::default();
    let mut driver = FakeDriver::new(&log);
    driver.fail_enter = true;
    let error = session(driver, &log, vec![quit()]).await.unwrap_err();
    assert!(matches!(error, AppError::Terminal(_)));
    assert_eq!(log.ops(), vec!["enter", "leave"]);
}

#[tokio::test]
async fn a_failed_restore_is_reported() {
    let log = Log::default();
    let mut driver = FakeDriver::new(&log);
    driver.fail_leave = true;
    let error = session(driver, &log, vec![quit()]).await.unwrap_err();
    assert!(matches!(error, AppError::Terminal(_)), "{error:?}");
}

#[test]
fn dropping_the_guard_restores_and_explicit_restore_is_idempotent() {
    let log = Log::default();
    drop(TerminalGuard::enter(FakeDriver::new(&log)).unwrap());
    assert_eq!(log.ops(), vec!["enter", "leave"]);
    let log = Log::default();
    let mut guard = TerminalGuard::enter(FakeDriver::new(&log)).unwrap();
    guard.restore().unwrap();
    guard.restore().unwrap();
    drop(guard);
    assert_eq!(log.ops(), vec!["enter", "leave"]);
}

#[test]
fn a_panic_unwinding_through_the_guard_restores_the_terminal() {
    let log = Log::default();
    let result = catch_unwind(AssertUnwindSafe(|| {
        let _guard = TerminalGuard::enter(FakeDriver::new(&log)).unwrap();
        panic!("boom");
    }));
    assert!(result.is_err());
    assert_eq!(log.ops(), vec!["enter", "leave"]);
}
