//! Terminal lifecycle: a guard that restores the terminal on every exit path, and the entry
//! point that runs the interface on the real terminal.

use std::{
    io::{self, Stdout, Write},
    sync::Arc,
};

use crossterm::{
    cursor::Show,
    event::{
        DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event, EventStream,
    },
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use futures::Stream;
use ratatui::{Terminal, backend::Backend, backend::CrosstermBackend};
use tokio::sync::mpsc::Receiver;
use turbo_rig_core::{AppError, RuntimeEvent, config::ConfigSnapshot, runtime::RuntimeHandle};
use turbo_rig_tui::{BackendOutput, RuntimePort, TuiApp, UiStateStore, run_loop};

use crate::clipboard::NativeClipboard;

/// Enters and leaves the interactive terminal mode. Leaving must be safe to call after a
/// partial or failed enter.
pub trait TerminalDriver {
    /// Switch to the alternate screen with raw input, mouse and bracketed paste.
    ///
    /// # Errors
    /// Returns the first failing step.
    fn enter(&mut self) -> io::Result<()>;
    /// Undo every step of `enter`, attempting all of them, and report the first failure.
    ///
    /// # Errors
    /// Returns the first failing step.
    fn leave(&mut self) -> io::Result<()>;
}

/// Restores the terminal when dropped, on normal exit, error, or panic unwind.
pub struct TerminalGuard<D: TerminalDriver> {
    driver: D,
    active: bool,
}

impl<D: TerminalDriver> TerminalGuard<D> {
    /// Enter interactive mode. A failed enter still undoes whatever was applied.
    ///
    /// # Errors
    /// Returns the enter failure.
    pub fn enter(mut driver: D) -> io::Result<Self> {
        if let Err(error) = driver.enter() {
            let _ = driver.leave();
            return Err(error);
        }
        Ok(Self {
            driver,
            active: true,
        })
    }

    /// Restore now. Idempotent; the guard's drop then does nothing.
    ///
    /// # Errors
    /// Returns the first restoration failure.
    pub fn restore(&mut self) -> io::Result<()> {
        if !self.active {
            return Ok(());
        }
        self.active = false;
        self.driver.leave()
    }
}

impl<D: TerminalDriver> Drop for TerminalGuard<D> {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

/// The real terminal, through crossterm.
#[derive(Debug, Default)]
pub struct CrosstermDriver;

impl TerminalDriver for CrosstermDriver {
    fn enter(&mut self) -> io::Result<()> {
        enable_raw_mode()?;
        let mut out = io::stdout();
        execute!(
            out,
            EnterAlternateScreen,
            EnableMouseCapture,
            EnableBracketedPaste
        )
    }

    fn leave(&mut self) -> io::Result<()> {
        let mut out: Stdout = io::stdout();
        let steps = [
            execute!(out, DisableBracketedPaste),
            execute!(out, DisableMouseCapture),
            execute!(out, LeaveAlternateScreen, Show),
            disable_raw_mode(),
        ];
        let _ = out.flush();
        steps.into_iter().collect()
    }
}

/// Run the interface inside a terminal guard and restore the terminal afterwards, whether the
/// loop ends normally, fails, or panics.
///
/// # Errors
/// Returns the loop's error, or a terminal error if entering or restoring fails.
pub async fn run_session<D, B, S, P>(
    driver: D,
    mut terminal: Terminal<B>,
    input: S,
    app: TuiApp,
    port: P,
    events: Receiver<RuntimeEvent>,
) -> Result<(), AppError>
where
    D: TerminalDriver,
    B: Backend + BackendOutput,
    S: Stream<Item = io::Result<Event>> + Unpin,
    P: RuntimePort,
{
    let mut guard = TerminalGuard::enter(driver)
        .map_err(|_| AppError::Terminal("entering interactive mode"))?;
    let result = match terminal.clear() {
        Ok(()) => run_loop(&mut terminal, input, app, port, events).await,
        Err(_) => Err(AppError::Terminal("clearing the screen")),
    };
    let restored = guard
        .restore()
        .map_err(|_| AppError::Terminal("restoring the terminal"));
    result.and(restored)
}

/// Restore the terminal before a panic message prints, so it stays readable.
fn install_panic_hook() {
    let previous = Arc::new(std::panic::take_hook());
    std::panic::set_hook(Box::new(move |info| {
        let _ = CrosstermDriver.leave();
        previous(info);
    }));
}

/// Run the interface on the real terminal until the user exits.
///
/// # Errors
/// Returns an error when the terminal cannot be entered, read, drawn or restored.
pub async fn run_tui(
    snapshot: ConfigSnapshot,
    handle: RuntimeHandle,
    events: Receiver<RuntimeEvent>,
    ui_state: UiStateStore,
) -> Result<(), AppError> {
    let terminal = Terminal::new(CrosstermBackend::new(io::stdout()))
        .map_err(|_| AppError::Terminal("opening the terminal"))?;
    install_panic_hook();
    run_session(
        CrosstermDriver,
        terminal,
        EventStream::new(),
        TuiApp::new(snapshot)
            .with_clipboard(Box::new(NativeClipboard::default()))
            .with_ui_state(ui_state),
        handle,
        events,
    )
    .await
}
