//! Issue 44: persistent grants from the approval dialog in a project whose settings were
//! never approved. The dialog's own default scope must work, and a refused scope must say
//! why instead of calling the approval stale. Runs the shipped runtime and interface loop.
#[path = "support/harness.rs"]
mod harness;
#[path = "support/ollama.rs"]
mod ollama;

use harness::*;
use ollama::{FakeOllama, Reply};
use serde_json::json;
use turbo_rig_core::{RuntimeEvent, auth::MemoryBackend};

const CODER: &str = "coder-1";

/// An untrusted project (no approved files at all) with one scripted shell call.
async fn start(marker: &str) -> (Harness, Dirs, FakeOllama) {
    let ollama = FakeOllama::start(&[CODER]);
    let dirs = Dirs::new();
    dirs.write_global(
        "config.toml",
        &format!(
            "[providers.local]\nbackend = 'ollama/native'\nendpoint = '{}'\n\
             [selected_model]\nprovider = 'local'\nmodel = '{CODER}'\n",
            ollama.url()
        ),
    );
    ollama.script(
        CODER,
        [
            Reply::Tools(vec![(
                "shell".into(),
                json!({"command": format!("touch {marker}"), "cwd": "."}),
            )]),
            Reply::Text("done".into()),
        ],
    );
    let h = Harness::start(Launch {
        dirs: &dirs,
        credentials: MemoryBackend::new(),
        resume: None,
        size: (120, 40),
        oauth_options: turbo_rig_core::auth::OAuthOptions::default(),
    })
    .await;
    h.event_count("session active", 1, |e| {
        matches!(e, RuntimeEvent::SessionActive(_))
    })
    .await;
    (h, dirs, ollama)
}

fn errors(h: &Harness) -> Vec<String> {
    h.events()
        .into_iter()
        .filter_map(|e| match e {
            RuntimeEvent::Error(m) => Some(m),
            _ => None,
        })
        .collect()
}

fn global_permissions(dirs: &Dirs) -> String {
    std::fs::read_to_string(dirs.global.join("permissions.toml")).unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn always_allow_tool_with_the_default_scope_saves_globally() {
    let (h, dirs, _ollama) = start("ran").await;
    h.submit("go").await;
    h.answer_approval(1, "t").await;
    h.turns_finished(1).await;
    assert!(dirs.project.join("ran").exists(), "the call proceeded");
    assert!(errors(&h).is_empty(), "{:?}", errors(&h));
    assert!(!h.screen().contains("stale"), "{}", h.compact());
    assert!(global_permissions(&dirs).contains("shell"));
    assert!(
        !dirs.project.join(".turbo-rig/permissions.toml").exists(),
        "a project never approves itself"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn allow_everything_with_the_default_scope_saves_globally() {
    let (h, dirs, _ollama) = start("ran").await;
    h.submit("go").await;
    h.answer_approval(1, "e").await;
    h.screen_has("Confirm").await;
    h.type_text("y").await;
    h.turns_finished(1).await;
    assert!(dirs.project.join("ran").exists(), "the call proceeded");
    assert!(errors(&h).is_empty(), "{:?}", errors(&h));
    assert!(global_permissions(&dirs).contains("dangerous = true"));
    assert!(!dirs.project.join(".turbo-rig").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn project_scope_in_an_untrusted_project_says_why_and_keeps_the_call_pending() {
    let (h, dirs, _ollama) = start("ran").await;
    h.submit("go").await;
    h.answer_approval(1, "pt").await;
    h.until("the refusal", |h| !errors(h).is_empty()).await;
    let message = errors(&h).remove(0);
    assert!(
        message.contains("approved project settings") && message.contains("Global"),
        "{message}"
    );
    assert!(!message.contains("stale"), "{message}");
    assert!(
        !dirs.project.join("ran").exists(),
        "the call is still waiting"
    );
    assert!(h.screen().contains("Allow once"), "the dialog stays open");
    assert!(!dirs.project.join(".turbo-rig/permissions.toml").exists());
    // Allow once still resolves it.
    h.type_text("o").await;
    h.turns_finished(1).await;
    assert!(dirs.project.join("ran").exists());
}
