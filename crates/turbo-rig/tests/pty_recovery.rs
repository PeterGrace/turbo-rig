//! The real `turbo-rig` executable on a pseudo-terminal: terminal restoration, resize, paste
//! and failure recovery. Every wait is bounded and every owned process is checked.
//!
//! Faults the executable cannot be made to hit from outside (a full runtime event queue, a
//! disk-full session save, a failing terminal write) are covered where they can be injected:
//! `turbo-rig-tui/tests/runner.rs`, `turbo-rig-core/tests/sessions*.rs` (fault hook) and
//! `tests/terminal_lifecycle.rs`. Here the external equivalents run instead: an unwritable
//! state directory, a closed terminal, and a hang-up after a remote write.
#![cfg(target_os = "linux")]

#[path = "../../turbo-rig-core/tests/support/mcp.rs"]
mod mcp_support;
#[path = "support/ollama.rs"]
mod ollama;
#[path = "support/pty.rs"]
mod pty;

use std::process::Command;

use ollama::{FakeOllama, Reply};
use pty::{Pty, Setup, alive, wait_file, wait_gone};
use serde_json::json;

const CODER: &str = "coder-1";
const CTRL_Q: &[u8] = b"\x11";
const BG_AND_SLEEP: &str = "sleep 300 & echo $! > .bg.pid; sleep 300";

fn config(ollama: &FakeOllama, limits: &str) -> String {
    format!(
        "[providers.local]\nbackend = 'ollama/native'\nendpoint = '{}'\n\
         [selected_model]\nprovider = 'local'\nmodel = '{CODER}'\n[limits]\n{limits}\n",
        ollama.url()
    )
}

fn position(raw: &[u8], needle: &[u8]) -> Option<usize> {
    raw.windows(needle.len()).rposition(|w| w == needle)
}

/// The terminal is back as it was: alternate screen left, paste and mouse reporting off,
/// cursor shown, and the line discipline cooked again.
fn assert_restored(pty: &Pty) {
    let raw = pty.raw();
    let entered =
        position(&raw, b"\x1b[?1049h").expect("the interface entered the alternate screen");
    for (on, off, what) in [
        (&b"\x1b[?1049h"[..], &b"\x1b[?1049l"[..], "alternate screen"),
        (b"\x1b[?2004h", b"\x1b[?2004l", "bracketed paste"),
        (b"\x1b[?1000h", b"\x1b[?1000l", "mouse reporting"),
    ] {
        let on_at = position(&raw, on).unwrap_or_else(|| panic!("{what} was never enabled"));
        let off_at = position(&raw, off).unwrap_or_else(|| panic!("{what} was not restored"));
        assert!(
            off_at > on_at,
            "{what} was not restored after its last enable"
        );
    }
    assert!(
        position(&raw, b"\x1b[?25h").is_some_and(|at| at > entered),
        "cursor not shown again"
    );
    assert!(pty.is_cooked(), "line discipline not restored");
}

fn ready(pty: &Pty) {
    pty.wait_text("F1");
}

fn quit(pty: &mut Pty) {
    pty.send(CTRL_Q);
    let status = pty.wait_exit();
    assert!(status.success(), "ordinary exit failed: {status:?}");
    assert_restored(pty);
}

/// Answer the next approval dialog with "allow once".
fn allow_once(pty: &mut Pty) {
    pty.wait_text("Allow once");
    pty.send(b"o");
}

#[test]
fn resize_paste_and_control_input_are_handled_and_exit_restores_the_terminal() {
    let ollama = FakeOllama::start(&[CODER]);
    ollama.script(CODER, [Reply::Text("REPLYONE".into())]);
    let setup = Setup::new(&config(&ollama, ""));
    let mut pty = setup.launch(&[]);
    ready(&pty);

    // A resize makes the interface redraw at the new size.
    let before = pty.raw().len();
    pty.resize(84, 26);
    let deadline = std::time::Instant::now() + pty::WAIT;
    while pty.raw().len() == before {
        assert!(
            std::time::Instant::now() < deadline,
            "no redraw after the resize"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    // A bracketed paste carrying a bell and a colour escape: neither reaches the model.
    pty.send(b"\x1b[200~PASTEDWORD\x07\x1b[31mRED\x1b[201~");
    pty.send(b"\r");
    let request = ollama.wait_chats(CODER, 1).remove(0).text();
    assert!(request.contains("PASTEDWORD"), "{request:?}");
    assert!(
        !request.contains('\u{7}') && !request.contains('\u{1b}'),
        "{request:?}"
    );
    pty.wait_text("REPLYONE");
    quit(&mut pty);
}

#[test]
fn a_failed_start_never_touches_the_terminal() {
    let ollama = FakeOllama::start(&[CODER]);
    let setup = Setup::new("this is = not [valid toml");
    let mut pty = setup.launch(&[]);
    let status = pty.wait_exit();
    assert!(!status.success());
    assert!(
        position(&pty.raw(), b"\x1b[?1049h").is_none(),
        "the alternate screen was entered for a failed start"
    );
    assert!(setup.stderr().contains("turbo-rig:"), "{}", setup.stderr());
    assert!(pty.is_cooked());
    drop(ollama);
}

#[test]
fn a_model_error_leaves_the_interface_usable_and_exit_restores() {
    let ollama = FakeOllama::start(&[CODER]);
    ollama.script(CODER, [Reply::Drop, Reply::Text("RECOVERED".into())]);
    let setup = Setup::new(&config(&ollama, ""));
    let mut pty = setup.launch(&[]);
    ready(&pty);
    pty.type_line("first");
    pty.wait_text("failed");
    pty.type_line("second");
    pty.wait_text("RECOVERED");
    assert_eq!(
        ollama.chats(CODER).len(),
        2,
        "the failed request was not repeated"
    );
    quit(&mut pty);
}

#[test]
fn a_command_timeout_kills_the_owned_process_and_the_turn_goes_on() {
    let ollama = FakeOllama::start(&[CODER]);
    ollama.script(
        CODER,
        [
            Reply::Tools(vec![(
                "shell".into(),
                json!({"command": BG_AND_SLEEP, "cwd": ".", "timeout_ms": 1000}),
            )]),
            Reply::Text("AFTERTIMEOUT".into()),
        ],
    );
    let setup = Setup::new(&config(&ollama, "shell_seconds = 30"));
    let mut pty = setup.launch(&[]);
    ready(&pty);
    pty.type_line("run it");
    allow_once(&mut pty);
    pty.wait_text("AFTERTIMEOUT");
    let result = ollama.chats(CODER)[1].text().to_lowercase();
    assert!(
        result.contains("timed_out"),
        "the model was told the command timed out: {result}"
    );
    wait_gone(&wait_file(&setup.project.join(".bg.pid")));
    quit(&mut pty);
}

#[test]
fn cancel_stops_a_streaming_reply_and_the_next_prompt_works() {
    let ollama = FakeOllama::start(&[CODER]);
    ollama.script(
        CODER,
        [
            Reply::PartialThenHold("STREAMING".into()),
            Reply::Text("AFTERCANCEL".into()),
        ],
    );
    let setup = Setup::new(&config(&ollama, ""));
    let mut pty = setup.launch(&[]);
    ready(&pty);
    pty.type_line("go");
    pty.wait_text("STREAMING");
    pty.send(b"\x1b");
    pty.wait_text("cancel");
    pty.type_line("again");
    pty.wait_text("AFTERCANCEL");
    quit(&mut pty);
}

#[test]
fn an_unwritable_state_directory_does_not_stop_the_work() {
    let ollama = FakeOllama::start(&[CODER]);
    ollama.script(CODER, [Reply::Text("SAVEDNOT".into())]);
    let setup = Setup::new(&config(&ollama, ""));
    // The state root is a file: every session save fails.
    std::fs::write(&setup.state, "not a directory").unwrap();
    let mut pty = setup.launch(&[]);
    ready(&pty);
    pty.type_line("hello");
    pty.wait_text("SAVEDNOT");
    quit(&mut pty);
}

#[test]
fn quitting_while_a_command_runs_leaves_no_owned_process() {
    let ollama = FakeOllama::start(&[CODER]);
    ollama.script(
        CODER,
        [Reply::Tools(vec![(
            "shell".into(),
            json!({"command": BG_AND_SLEEP, "cwd": "."}),
        )])],
    );
    let setup = Setup::new(&config(&ollama, ""));
    let mut pty = setup.launch(&[]);
    ready(&pty);
    pty.type_line("run it");
    allow_once(&mut pty);
    let pid = wait_file(&setup.project.join(".bg.pid"));
    assert!(alive(&pid));
    quit(&mut pty);
    wait_gone(&pid);
}

#[test]
fn a_closed_terminal_ends_the_process_and_its_owned_children() {
    let ollama = FakeOllama::start(&[CODER]);
    ollama.script(
        CODER,
        [Reply::Tools(vec![(
            "shell".into(),
            json!({"command": BG_AND_SLEEP, "cwd": "."}),
        )])],
    );
    let setup = Setup::new(&config(&ollama, ""));
    let mut pty = setup.launch(&[]);
    ready(&pty);
    pty.type_line("run it");
    allow_once(&mut pty);
    let pid = wait_file(&setup.project.join(".bg.pid"));
    assert!(alive(&pid));
    pty.hang_up();
    pty.wait_exit();
    wait_gone(&pid);
}

/// A state word redrawn only in part reads whole on the screen, though never in the stream:
/// the row is drawn `[connecting]`, then only the differing cells (`ed] `) are redrawn.
#[test]
fn the_screen_reads_a_partly_redrawn_word_whole() {
    let mut bytes = b"\x1b[?1049h\x1b[2J\x1b[3;5H docs [connecting] (global)".to_vec();
    bytes.extend_from_slice(b"\x1b[3;19Hed] (global)  ");
    assert!(!pty::visible(&bytes).contains("connected"));
    let screen = pty::screen(&bytes, 40, 5);
    assert_eq!(screen[2].trim_end(), "     docs [connected] (global)");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hang_up_after_a_remote_write_never_repeats_it_on_resume() {
    let fake = mcp_support::Fake::new(&[&["read", "write", "hold_write"]]);
    let server = mcp_support::HttpServer::start(fake.clone()).await;
    let ollama = FakeOllama::start(&[CODER]);
    ollama.script(
        CODER,
        [Reply::Tools(vec![(
            "mcp__docs__hold_write".into(),
            json!({"value": "w"}),
        )])],
    );
    let setup = Setup::new(&config(&ollama, ""));
    std::fs::write(
        setup.global.join("mcp.json"),
        json!({"mcpServers": {"docs": mcp_support::http_entry(&server.url)}}).to_string(),
    )
    .unwrap();
    let mut pty = setup.launch(&[]);
    ready(&pty);
    // Open the manager and wait for the server's row to read connected on the screen as a
    // terminal shows it. Matching the drawn byte stream instead raced: a dialog opened
    // while the server was still connecting draws `[connecting]` whole, and the later
    // change redraws only the cells that differ (`ed] (global)`), so no contiguous
    // `connected` ever arrives. F3 is pressed again only while the dialog is absent (the
    // first press can come before the interface reads keys). Waits are asynchronous so the
    // fake server is served while the machine is busy.
    let deadline = std::time::Instant::now() + pty::WAIT;
    let mut retry = std::time::Instant::now();
    loop {
        let screen = pty.screen();
        let open = screen.iter().any(|row| row.contains("MCP servers"));
        if open
            && screen
                .iter()
                .any(|row| row.contains(" docs ") && row.contains("[connected]"))
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the MCP manager never showed the server connected:\n{}",
            screen.join("\n")
        );
        if !open && std::time::Instant::now() >= retry {
            pty.send(b"\x1bOR");
            retry = std::time::Instant::now() + std::time::Duration::from_secs(3);
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    // Close it with a lone Esc, sent as its own read as a real keypress would be, and wait
    // until the dialog is gone so the request typed next cannot reach it.
    pty.send(b"\x1b");
    let deadline = std::time::Instant::now() + pty::WAIT;
    while pty.screen().iter().any(|row| row.contains("MCP servers")) {
        assert!(
            std::time::Instant::now() < deadline,
            "the MCP manager did not close:\n{}",
            pty.screen().join("\n")
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    pty.type_line("update the docs");
    allow_once(&mut pty);
    let deadline = std::time::Instant::now() + pty::WAIT;
    while fake.writes() == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "the write never reached the server"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    pty.hang_up();
    pty.wait_exit();
    fake.release.notify_waiters();
    assert_eq!(fake.writes(), 1);

    // The saved session is listed, and resuming it makes no model call and no write.
    let project = setup.project.display().to_string();
    let global = setup.global.display().to_string();
    let mut list = Command::new(env!("CARGO_BIN_EXE_turbo-rig"));
    list.args([
        "--project",
        &project,
        "--config-dir",
        &global,
        "--list-sessions",
    ])
    .env_clear()
    .envs(setup.env());
    let listing = String::from_utf8(list.output().unwrap().stdout).unwrap();
    let id = listing.split('\t').next().unwrap().trim().to_owned();
    assert!(
        !id.is_empty(),
        "a session was saved before the hang-up: {listing:?}"
    );
    let chats = ollama.chats(CODER).len();
    let mut resumed = setup.launch(&["--resume", &id]);
    ready(&resumed);
    resumed.wait_text("esum");
    quit(&mut resumed);
    assert_eq!(fake.writes(), 1, "resume replayed the interrupted write");
    assert_eq!(ollama.chats(CODER).len(), chats, "resume made a model call");
}
