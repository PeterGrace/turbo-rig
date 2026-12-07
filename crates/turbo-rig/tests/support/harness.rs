//! The shipped runtime and interface loop, wired as `main` wires them, with a screen the test
//! can read while the loop runs and a copy of every runtime and auth event. Only the OS
//! credential store is replaced (an in-memory one), and the terminal is a `TestBackend`.
#![allow(dead_code)]

use std::{
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers, MouseEvent,
};
use ratatui::{
    Terminal,
    backend::{Backend, ClearType, TestBackend, WindowSize},
    buffer::Cell,
    layout::{Position, Size},
};
use tokio::sync::mpsc;
use turbo_rig_core::{
    AppError, AppFuture, CallId, RuntimeCommand, RuntimeEvent, SessionId,
    approval::ToolProposal,
    auth::{AuthEvent, MemoryBackend, OAuthOptions, OAuthService},
    config::{CliOverrides, ConfigLoader, ConfigPaths, ConfigSnapshot, EnvOverrides},
    runtime::{Runtime, RuntimeConfig, RuntimeHandle, RuntimeOptions},
};
use turbo_rig_tui::{RuntimePort, TuiApp, run_loop};

pub const WAIT: Duration = Duration::from_secs(25);

// ---- keys ----

fn key_event(code: KeyCode, modifiers: KeyModifiers) -> Event {
    Event::Key(KeyEvent {
        code,
        modifiers,
        kind: KeyEventKind::Press,
        state: KeyEventState::NONE,
    })
}
pub fn ch(c: char) -> Event {
    key_event(KeyCode::Char(c), KeyModifiers::NONE)
}
pub fn key(code: KeyCode) -> Event {
    key_event(code, KeyModifiers::NONE)
}
pub fn ctrl(c: char) -> Event {
    key_event(KeyCode::Char(c), KeyModifiers::CONTROL)
}
pub fn alt(c: char) -> Event {
    key_event(KeyCode::Char(c), KeyModifiers::ALT)
}
pub fn paste(text: &str) -> Event {
    Event::Paste(text.to_owned())
}
pub fn mouse(event: MouseEvent) -> Event {
    Event::Mouse(event)
}

// ---- a TestBackend the test can read while the loop owns the terminal ----

#[derive(Clone)]
pub struct SharedBackend(pub Arc<Mutex<TestBackend>>);

impl turbo_rig_tui::BackendOutput for SharedBackend {
    fn write_raw(&mut self, _: &[u8]) -> std::io::Result<()> {
        Ok(())
    }
}

impl Backend for SharedBackend {
    type Error = std::convert::Infallible;
    fn draw<'a, I>(&mut self, content: I) -> Result<(), Self::Error>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        self.0.lock().unwrap().draw(content)
    }
    fn hide_cursor(&mut self) -> Result<(), Self::Error> {
        self.0.lock().unwrap().hide_cursor()
    }
    fn show_cursor(&mut self) -> Result<(), Self::Error> {
        self.0.lock().unwrap().show_cursor()
    }
    fn get_cursor_position(&mut self) -> Result<Position, Self::Error> {
        self.0.lock().unwrap().get_cursor_position()
    }
    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> Result<(), Self::Error> {
        self.0.lock().unwrap().set_cursor_position(position)
    }
    fn clear(&mut self) -> Result<(), Self::Error> {
        self.0.lock().unwrap().clear()
    }
    fn clear_region(&mut self, clear_type: ClearType) -> Result<(), Self::Error> {
        self.0.lock().unwrap().clear_region(clear_type)
    }
    fn size(&self) -> Result<Size, Self::Error> {
        self.0.lock().unwrap().size()
    }
    fn window_size(&mut self) -> Result<WindowSize, Self::Error> {
        self.0.lock().unwrap().window_size()
    }
    fn flush(&mut self) -> Result<(), Self::Error> {
        self.0.lock().unwrap().flush()
    }
}

impl SharedBackend {
    pub fn screen(&self) -> String {
        let backend = self.0.lock().unwrap();
        let buffer = backend.buffer();
        (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
    /// The screen without blank rows or trailing blanks, for readable failure output.
    pub fn compact(&self) -> String {
        self.screen()
            .lines()
            .map(str::trim_end)
            .filter(|l| {
                !l.trim_matches(|c: char| c == '│' || c == '║' || c.is_whitespace())
                    .is_empty()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
    pub fn resize(&self, width: u16, height: u16) {
        self.0.lock().unwrap().resize(width, height);
    }
}

// ---- the port: the real runtime handle, observed ----

#[derive(Clone, Default)]
pub struct Seen {
    pub events: Arc<Mutex<Vec<RuntimeEvent>>>,
    pub auth: Arc<Mutex<Vec<AuthEvent>>>,
    pub commands: Arc<Mutex<Vec<String>>>,
    pub proposals: Arc<Mutex<usize>>,
}

#[derive(Clone)]
pub struct Spy {
    pub inner: RuntimeHandle,
    pub seen: Seen,
}

impl RuntimePort for Spy {
    fn send(&self, command: RuntimeCommand) -> AppFuture<'_, ()> {
        // Names only: a command can carry a pasted secret.
        let name = format!("{command:?}");
        let name = name.split(['(', ' ', '{']).next().unwrap_or("").to_owned();
        self.seen.commands.lock().unwrap().push(name);
        self.inner.send(command)
    }
    fn proposal(&self, call: &CallId) -> AppFuture<'_, Option<ToolProposal>> {
        let call = call.clone();
        Box::pin(async move {
            let result = self.inner.proposal(&call).await;
            *self.seen.proposals.lock().unwrap() += 1;
            result
        })
    }
    fn shutdown(&self) -> AppFuture<'_, ()> {
        self.inner.shutdown()
    }
    fn settings(&self) -> AppFuture<'_, ConfigSnapshot> {
        self.inner.settings()
    }
    fn take_auth_events(&self) -> Option<mpsc::Receiver<AuthEvent>> {
        let mut upstream = self.inner.take_auth_events()?;
        let (tx, rx) = mpsc::channel(16);
        let log = self.seen.auth.clone();
        tokio::spawn(async move {
            while let Some(event) = upstream.recv().await {
                log.lock().unwrap().push(event.clone());
                if tx.send(event).await.is_err() {
                    break;
                }
            }
        });
        Some(rx)
    }
}

// ---- the whole thing ----

pub struct Dirs {
    pub root: tempfile::TempDir,
    pub project: PathBuf,
    pub global: PathBuf,
    pub state: PathBuf,
}

impl Dirs {
    pub fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        let global = root.path().join("global");
        let state = root.path().join("state");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&global).unwrap();
        Self {
            root,
            project,
            global,
            state,
        }
    }
    pub fn write_global(&self, name: &str, text: &str) {
        std::fs::write(self.global.join(name), text).unwrap();
    }
    pub fn write_project(&self, name: &str, text: &str) {
        let dir = self.project.join(".turbo-rig");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(name), text).unwrap();
    }
}

/// Copy the fixture coding repository into `to`.
pub fn copy_fixture(to: &Path) {
    let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/coding-repo");
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        std::fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
    }
}

pub struct Harness {
    pub spy: Spy,
    pub backend: SharedBackend,
    input: mpsc::Sender<io::Result<Event>>,
    task: tokio::task::JoinHandle<Result<(), AppError>>,
    pub oauth: OAuthService,
    pub credentials: MemoryBackend,
}

pub struct Launch<'a> {
    pub dirs: &'a Dirs,
    pub credentials: MemoryBackend,
    pub resume: Option<String>,
    pub size: (u16, u16),
    pub oauth_options: OAuthOptions,
}

impl Harness {
    /// Start as `main` does: discover paths, load settings, start the runtime, run the loop.
    pub async fn start(launch: Launch<'_>) -> Self {
        let dirs = launch.dirs;
        let paths = ConfigPaths::discover(Some(&dirs.project), Some(&dirs.global)).unwrap();
        let env = EnvOverrides::default();
        let cli = CliOverrides::default();
        let snapshot = ConfigLoader::load(&paths, &env, &cli).unwrap();
        let oauth = {
            use turbo_rig_core::auth::CredentialVault;
            let vault = Arc::new(CredentialVault::new(
                Arc::new(launch.credentials.clone()),
                launch.oauth_options.store_deadline,
            ));
            OAuthService::new(vault, dirs.global.join("locks"), launch.oauth_options)
        };
        let sessions = turbo_rig::sessions::store_outside(&dirs.state, &dirs.project)
            .expect("state directory outside the project");
        let (events_tx, mut events_rx) = mpsc::channel(snapshot.settings.limits.control_events);
        let handle = Runtime::start_with_options(
            RuntimeConfig {
                paths,
                env,
                cli,
                snapshot: snapshot.clone(),
            },
            events_tx,
            RuntimeOptions {
                approval_deadline: Duration::from_secs(120),
                oauth: Some(oauth.clone()),
                sessions: Some(sessions),
                ..RuntimeOptions::default()
            },
        )
        .unwrap();
        if let Some(id) = launch.resume {
            handle
                .send(RuntimeCommand::ResumeSession(SessionId(id)))
                .await
                .unwrap();
        }
        let seen = Seen::default();
        let (to_loop, loop_events) = mpsc::channel(snapshot.settings.limits.control_events);
        let log = seen.events.clone();
        tokio::spawn(async move {
            while let Some(event) = events_rx.recv().await {
                log.lock().unwrap().push(event.clone());
                if to_loop.send(event).await.is_err() {
                    break;
                }
            }
        });
        let spy = Spy {
            inner: handle,
            seen,
        };
        let backend = SharedBackend(Arc::new(Mutex::new(TestBackend::new(
            launch.size.0,
            launch.size.1,
        ))));
        let (input, rx) = mpsc::channel(256);
        let stream = Box::pin(futures::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|e| (e, rx))
        }));
        let mut terminal = Terminal::new(backend.clone()).unwrap();
        let app = TuiApp::new(snapshot);
        let task = tokio::spawn({
            let spy = spy.clone();
            async move { run_loop(&mut terminal, stream, app, spy, loop_events).await }
        });
        Self {
            spy,
            backend,
            input,
            task,
            oauth,
            credentials: launch.credentials,
        }
    }

    pub async fn send(&self, event: Event) {
        self.input.send(Ok(event)).await.unwrap();
    }
    pub async fn type_text(&self, text: &str) {
        for c in text.chars() {
            self.send(ch(c)).await;
        }
    }
    pub async fn press(&self, code: KeyCode) {
        self.send(key(code)).await;
    }
    /// Type a prompt and submit it.
    pub async fn submit(&self, text: &str) {
        self.type_text(text).await;
        self.press(KeyCode::Enter).await;
    }

    pub fn screen(&self) -> String {
        self.backend.screen()
    }
    pub fn compact(&self) -> String {
        self.backend.compact()
    }
    pub fn events(&self) -> Vec<RuntimeEvent> {
        self.spy.seen.events.lock().unwrap().clone()
    }
    pub fn commands(&self) -> Vec<String> {
        self.spy.seen.commands.lock().unwrap().clone()
    }

    /// Poll `done` until it holds or the bound expires; `what` names the wait in the failure.
    pub async fn until(&self, what: &str, mut done: impl FnMut(&Self) -> bool) {
        let deadline = Instant::now() + WAIT;
        while !done(self) {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}\n{}",
                self.compact()
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
    /// Wait until the dialog titled `title` is not on screen. For a dialog that closes itself
    /// on the key just sent (the model picker on Enter): never wait for its title first, since
    /// the redraw that removes it can come before the screen is sampled.
    pub async fn dialog_closed(&self, title: &str) {
        self.until(&format!("dialog {title:?} to close"), |h| {
            !h.screen().contains(&format!(" {title} ═"))
        })
        .await;
    }
    /// Close the dialog titled `title` with Esc and wait until it is gone. Only for a dialog
    /// that stays open until Esc; see [`Self::dialog_closed`] for one that closes itself.
    pub async fn close_dialog(&self, title: &str) {
        self.screen_has(title).await;
        self.press(KeyCode::Esc).await;
        self.dialog_closed(title).await;
    }
    pub async fn screen_has(&self, text: &str) {
        self.until(&format!("screen text {text:?}"), |h| {
            h.screen().contains(text)
        })
        .await;
    }
    pub async fn event_count(
        &self,
        what: &str,
        count: usize,
        pred: impl Fn(&RuntimeEvent) -> bool,
    ) {
        self.until(what, |h| {
            h.events().iter().filter(|e| pred(e)).count() >= count
        })
        .await;
    }
    pub async fn turns_finished(&self, count: usize) {
        self.event_count("turn finished", count, |e| {
            matches!(e, RuntimeEvent::TurnFinished { .. })
        })
        .await;
    }
    /// Wait for the next approval dialog (`n`th request) and answer it with `keys`.
    pub async fn answer_approval(&self, n: usize, keys: &str) {
        self.event_count("approval request", n, |e| {
            matches!(e, RuntimeEvent::ApprovalRequested(_))
        })
        .await;
        self.until("the proposal to be fetched", |h| {
            *h.spy.seen.proposals.lock().unwrap() >= n
        })
        .await;
        // The dialog is drawn from the fetched proposal; wait for it before pressing.
        self.screen_has("Allow once").await;
        self.type_text(keys).await;
    }

    /// Exit with Ctrl+Q and wait for the loop to end. After `shutdown_runtime` the loop can
    /// already have ended (its event stream closed) and dropped its input; that is the end
    /// this waits for, so a refused key is not a failure.
    pub async fn quit(self) -> Result<(), AppError> {
        let _ = self.input.send(Ok(ctrl('q'))).await;
        tokio::time::timeout(WAIT, self.task)
            .await
            .expect("the loop ended")
            .expect("the loop did not panic")
    }
    pub fn finished(&self) -> bool {
        self.task.is_finished()
    }
    pub async fn shutdown_runtime(&self) {
        let _ = self.spy.inner.shutdown().await;
    }
}
