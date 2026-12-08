//! Shared fixtures: TestBackend rendering, key helpers and fake proposals. No terminal,
//! credentials, or network.
#![allow(dead_code)]

use std::path::PathBuf;

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use ratatui::{Terminal, backend::TestBackend};
use turbo_rig_core::{
    CallId, Fingerprint, RuntimeCommand, RuntimeEvent, TurnId,
    approval::{SourceKind, ToolIdentity, ToolProposal},
    config::{CliOverrides, ConfigLoader, ConfigPaths, ConfigSnapshot, EnvOverrides, TrustStore},
};
use turbo_rig_tui::TuiApp;

pub fn snapshot(config: &str) -> (ConfigSnapshot, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let global = dir.path().join("global");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(&global).unwrap();
    std::fs::write(global.join("config.toml"), config).unwrap();
    let paths = ConfigPaths::discover(Some(&project), Some(&global)).unwrap();
    let snap =
        ConfigLoader::load(&paths, &EnvOverrides::default(), &CliOverrides::default()).unwrap();
    (snap, paths.project_root)
}

/// A snapshot with extra files in the project's `.turbo-rig` directory, as `(name, text)`.
pub fn snapshot_with(config: &str, project_files: &[(&str, &str)]) -> ConfigSnapshot {
    snapshot_full(config, &[], project_files)
}

/// A snapshot with extra global files (such as `mcp.json`) and project files.
pub fn snapshot_full(
    config: &str,
    global_files: &[(&str, &str)],
    project_files: &[(&str, &str)],
) -> ConfigSnapshot {
    snapshot_all(config, global_files, project_files, EnvOverrides::default())
}

/// As [`snapshot_full`], with environment overrides.
pub fn snapshot_all(
    config: &str,
    global_files: &[(&str, &str)],
    project_files: &[(&str, &str)],
    env: EnvOverrides,
) -> ConfigSnapshot {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let global = dir.path().join("global");
    std::fs::create_dir_all(project.join(".turbo-rig")).unwrap();
    std::fs::create_dir_all(&global).unwrap();
    std::fs::write(global.join("config.toml"), config).unwrap();
    for (name, text) in global_files {
        std::fs::write(global.join(name), text).unwrap();
    }
    for (name, text) in project_files {
        std::fs::write(project.join(".turbo-rig").join(name), text).unwrap();
    }
    let paths = ConfigPaths::discover(Some(&project), Some(&global)).unwrap();
    ConfigLoader::load(&paths, &env, &CliOverrides::default()).unwrap()
}

/// A snapshot whose project files are approved, so they are in effect.
pub fn snapshot_trusted(config: &str, project_files: &[(&str, &str)]) -> ConfigSnapshot {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let global = dir.path().join("global");
    std::fs::create_dir_all(project.join(".turbo-rig")).unwrap();
    std::fs::create_dir_all(&global).unwrap();
    std::fs::write(global.join("config.toml"), config).unwrap();
    for (name, text) in project_files {
        std::fs::write(project.join(".turbo-rig").join(name), text).unwrap();
    }
    let paths = ConfigPaths::discover(Some(&project), Some(&global)).unwrap();
    let (env, cli) = (EnvOverrides::default(), CliOverrides::default());
    let first = ConfigLoader::load(&paths, &env, &cli).unwrap();
    TrustStore::new(&paths)
        .approve(&paths.project_id, &first.project_digest)
        .unwrap();
    ConfigLoader::load(&paths, &env, &cli).unwrap()
}

pub const TWO_PROVIDERS: &str = r#"
approval_mode = "ask"
[providers.local]
backend = "ollama"
endpoint = "http://localhost:11434"
models = ["alpha", "beta"]
[providers.remote]
backend = "openai"
endpoint = "https://example.com"
models = ["gpt-x"]
[selected_model]
provider = "local"
model = "alpha"
"#;

pub const CONFIG: &str = r#"
approval_mode = "ask"
[providers.local]
backend = "ollama"
endpoint = "http://localhost:11434"
models = ["alpha", "beta"]
[selected_model]
provider = "local"
model = "alpha"
"#;

pub fn app() -> (TuiApp, PathBuf) {
    let (snap, root) = snapshot(CONFIG);
    (TuiApp::new(snap), root)
}

pub fn screen(app: &mut TuiApp, w: u16, h: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    let buffer = terminal.backend().buffer().clone();
    (0..h)
        .map(|y| {
            (0..w)
                .map(|x| buffer[(x, y)].symbol().to_string())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Render and return the raw buffer, for style checks.
pub fn render_buffer(app: &mut TuiApp, w: u16, h: u16) -> ratatui::buffer::Buffer {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    terminal.backend().buffer().clone()
}

/// Render and also return the terminal cursor, if the frame placed one.
pub fn screen_cursor(app: &mut TuiApp, w: u16, h: u16) -> (String, Option<(u16, u16)>) {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    let backend = terminal.backend();
    let cursor = backend
        .cursor_visible()
        .then(|| (backend.cursor_position().x, backend.cursor_position().y));
    let buffer = backend.buffer().clone();
    let s = (0..h)
        .map(|y| {
            (0..w)
                .map(|x| buffer[(x, y)].symbol().to_string())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    (s, cursor)
}

pub fn key(code: KeyCode) -> Event {
    keym(code, KeyModifiers::NONE)
}

pub fn keym(code: KeyCode, modifiers: KeyModifiers) -> Event {
    Event::Key(KeyEvent {
        code,
        modifiers,
        kind: KeyEventKind::Press,
        state: KeyEventState::NONE,
    })
}

pub fn repeat(code: KeyCode) -> Event {
    Event::Key(KeyEvent {
        code,
        modifiers: KeyModifiers::NONE,
        kind: KeyEventKind::Repeat,
        state: KeyEventState::NONE,
    })
}

pub fn ch(c: char) -> Event {
    key(KeyCode::Char(c))
}

pub fn alt(c: char) -> Event {
    keym(KeyCode::Char(c), KeyModifiers::ALT)
}

pub fn ctrl(c: char) -> Event {
    keym(KeyCode::Char(c), KeyModifiers::CONTROL)
}

pub fn type_str(app: &mut TuiApp, s: &str) -> Vec<RuntimeCommand> {
    s.chars().flat_map(|c| app.handle(ch(c))).collect()
}

pub fn click(x: u16, y: u16) -> Event {
    Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: x,
        row: y,
        modifiers: KeyModifiers::NONE,
    })
}

pub fn drag(x: u16, y: u16) -> Event {
    Event::Mouse(MouseEvent {
        kind: MouseEventKind::Drag(MouseButton::Left),
        column: x,
        row: y,
        modifiers: KeyModifiers::NONE,
    })
}

pub fn release(x: u16, y: u16) -> Event {
    Event::Mouse(MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column: x,
        row: y,
        modifiers: KeyModifiers::NONE,
    })
}

pub fn wheel(x: u16, y: u16, up: bool) -> Event {
    Event::Mouse(MouseEvent {
        kind: if up {
            MouseEventKind::ScrollUp
        } else {
            MouseEventKind::ScrollDown
        },
        column: x,
        row: y,
        modifiers: KeyModifiers::NONE,
    })
}

/// Locate the first occurrence of `needle` on screen as (column, row).
pub fn find(screen: &str, needle: &str) -> Option<(u16, u16)> {
    screen.lines().enumerate().find_map(|(y, line)| {
        line.find(needle).map(|byte| {
            let x = line[..byte].chars().count();
            (u16::try_from(x).unwrap(), u16::try_from(y).unwrap())
        })
    })
}

pub fn id(s: &str) -> CallId {
    CallId(s.to_string())
}

pub fn proposal(
    call: &str,
    tool: &str,
    args: serde_json::Value,
    cwd: PathBuf,
    preview: Option<&str>,
) -> ToolProposal {
    ToolProposal {
        id: id(call),
        identity: ToolIdentity {
            source_kind: SourceKind::Builtin,
            source_id: "builtin".into(),
            name: tool.into(),
            source_fingerprint: Fingerprint("s".into()),
            schema_fingerprint: Fingerprint("t".into()),
        },
        arguments: args,
        cwd,
        config_generation: 0,
        preview: preview.map(str::to_string),
    }
}

/// Start a turn that proposes `tool` and asks for approval, with its proposal loaded.
pub fn open_approval(
    app: &mut TuiApp,
    root: &std::path::Path,
    call: &str,
    tool: &str,
    preview: Option<&str>,
) {
    app.update(RuntimeEvent::TurnStarted(TurnId(1))).unwrap();
    app.update(RuntimeEvent::ToolProposed {
        turn: TurnId(1),
        call: id(call),
        tool: tool.into(),
    })
    .unwrap();
    app.update(RuntimeEvent::ApprovalRequested(id(call)))
        .unwrap();
    let p = proposal(
        call,
        tool,
        serde_json::json!({"command": "echo hi"}),
        root.to_path_buf(),
        preview,
    );
    app.set_proposal(&id(call), Some(&p));
}
