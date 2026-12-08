//! The settings editor: scoped saves that report what really happened, unsaved-change
//! protection, validation, chained saves and the effective values with their origins.
mod support;

use crossterm::event::{Event, KeyCode};
use support::*;
use turbo_rig_core::{
    ModelSelection, ProviderName, RuntimeCommand, RuntimeEvent, Scope, SettingsAction,
    SettingsError,
    config::{ConfigSnapshot, SettingsPatch},
};
use turbo_rig_tui::TuiApp;

fn sel(provider: &str, model: &str) -> ModelSelection {
    ModelSelection {
        provider: ProviderName(provider.into()),
        model: model.into(),
    }
}

fn open(app: &mut TuiApp) -> String {
    screen(app, 120, 30);
    app.handle(alt('t'));
    // Settings menu: Edit settings is first.
    app.handle(key(KeyCode::Enter));
    screen(app, 120, 30)
}

/// Replace the focused field's text.
fn set(app: &mut TuiApp, text: &str) {
    app.handle(ctrl('u'));
    type_str(app, text);
}

fn saved(cmds: &[RuntimeCommand]) -> (Scope, SettingsPatch, u64) {
    match cmds {
        [
            RuntimeCommand::SaveSettings {
                scope,
                patch,
                expected_generation,
            },
        ] => (*scope, patch.clone(), *expected_generation),
        other => panic!("expected one SaveSettings, got {other:?}"),
    }
}

fn result(app: &mut TuiApp, scope: Scope, outcome: Result<u64, SettingsError>) {
    app.update(RuntimeEvent::SettingsResult {
        action: SettingsAction::Save(scope),
        outcome,
    })
    .unwrap();
}

/// Choose Project in the "Save to" row (the row above the first focused one).
fn choose_project(app: &mut TuiApp) {
    app.handle(key(KeyCode::BackTab));
    app.handle(key(KeyCode::Right));
    app.handle(key(KeyCode::Tab));
}

/// A snapshot whose coding model is `model`, as the runtime would report after a save.
fn snapshot_selecting(model: &str) -> ConfigSnapshot {
    snapshot_with(
        &CONFIG.replace("model = \"alpha\"", &format!("model = \"{model}\"")),
        &[],
    )
}

fn notices(screen: &str) -> usize {
    screen.matches("Saved to").count()
}

#[test]
fn scoped_settings_save_reports_real_outcome() {
    let mut app = app();
    app.0
        .update(RuntimeEvent::ConfigReloaded { generation: 0 })
        .unwrap();
    let mut app = app.0;
    open(&mut app);
    choose_project(&mut app);
    set(&mut app, "local/beta");
    let configured_model = sel("local", "beta");
    let cmds = app.handle(key(KeyCode::Enter));
    let (saved_scope, patch, _) = saved(&cmds);
    assert_eq!(saved_scope, Scope::Project);
    assert_eq!(patch.selected_model.as_ref(), Some(&configured_model));
    // The runtime refuses (the project is not trusted): no success is shown anywhere, and
    // the effective model is still the old one.
    result(
        &mut app,
        Scope::Project,
        Err(SettingsError::ProjectUntrusted),
    );
    let failed = screen(&mut app, 120, 30);
    let success_notices_after_failed_save = notices(&failed);
    assert_eq!(success_notices_after_failed_save, 0, "{failed}");
    assert!(failed.contains("Not saved:"), "{failed}");
    assert!(failed.contains("Coding model: local/alpha"), "{failed}");
    // The retry succeeds; the runtime then reports the model in effect.
    let cmds = app.handle(key(KeyCode::Enter));
    assert_eq!(saved(&cmds).0, Scope::Project);
    result(&mut app, Scope::Project, Ok(0));
    app.set_snapshot(snapshot_selecting("beta"));
    let done = screen(&mut app, 120, 30);
    assert!(done.contains("Saved to Project."), "{done}");
    let effective_selected_model = app.snapshot().settings.selected_model.clone();
    assert_eq!(effective_selected_model, Some(configured_model));
    assert!(done.contains("Coding model: local/beta"), "{done}");
}

#[test]
fn effective_values_show_where_each_comes_from() {
    let mut app = TuiApp::new(snapshot_with(
        &format!("{CONFIG}\n[limits]\nshell_seconds = 90\n"),
        &[],
    ));
    let s = open(&mut app);
    assert!(s.contains("Coding model: local/alpha (global file)"), "{s}");
    assert!(
        s.contains("Auto model:  (default)") || s.contains("Auto model: "),
        "{s}"
    );
    assert!(s.contains("Shell timeout (s): 90 (global file)"), "{s}");
    assert!(
        s.contains("Provider timeout (s):") && s.contains("(default)"),
        "{s}"
    );
}

#[test]
fn only_changed_rows_are_sent() {
    let mut app = TuiApp::new(snapshot_with(CONFIG, &[]));
    open(&mut app);
    // Nothing changed: nothing sent, and the user is told.
    assert!(app.handle(key(KeyCode::Enter)).is_empty());
    assert!(screen(&mut app, 120, 30).contains("Nothing has changed."));
    // Change the theme only.
    for _ in 0..3 {
        app.handle(key(KeyCode::Tab));
    }
    type_str(&mut app, "dark");
    let (scope, patch, generation) = saved(&app.handle(key(KeyCode::Enter)));
    assert_eq!((scope, generation), (Scope::Global, 0));
    assert_eq!(
        patch,
        SettingsPatch {
            ui: Some(turbo_rig_core::config::UiSettings {
                theme: Some("dark".into()),
                ..Default::default()
            }),
            ..SettingsPatch::default()
        }
    );
}

#[test]
fn invalid_values_are_refused_with_a_reason_and_nothing_is_sent() {
    let mut app = TuiApp::new(snapshot_with(CONFIG, &[]));
    open(&mut app);
    for (value, reason) in [
        ("alpha", "provider/model"),
        ("nope/alpha", "is not configured"),
        ("local/", "provider/model"),
    ] {
        set(&mut app, value);
        assert!(app.handle(key(KeyCode::Enter)).is_empty(), "{value}");
        let s = screen(&mut app, 120, 30);
        assert!(s.contains(reason), "{value}: {s}");
    }
    // A timeout must be a whole number of seconds in range.
    set(&mut app, "local/alpha");
    for _ in 0..4 {
        app.handle(key(KeyCode::Tab));
    }
    for bad in ["0", "abc", "999999"] {
        set(&mut app, bad);
        assert!(app.handle(key(KeyCode::Enter)).is_empty(), "{bad}");
        assert!(screen(&mut app, 120, 30).contains("whole number"), "{bad}");
    }
}

#[test]
fn unsaved_changes_ask_before_being_discarded() {
    let mut app = TuiApp::new(snapshot_with(CONFIG, &[]));
    open(&mut app);
    // A clean dialog closes at once.
    app.handle(key(KeyCode::Esc));
    assert!(!screen(&mut app, 120, 30).contains("Effective now"));
    open(&mut app);
    set(&mut app, "local/beta");
    let s = screen(&mut app, 120, 30);
    assert!(
        s.contains("Settings *") && s.contains("Unsaved changes"),
        "{s}"
    );
    // First Esc warns; another key keeps editing; the next Esc twice discards.
    app.handle(key(KeyCode::Esc));
    let s = screen(&mut app, 120, 30);
    assert!(s.contains("Press Esc again to discard"), "{s}");
    app.handle(ch('x'));
    assert!(screen(&mut app, 120, 30).contains("Effective now"));
    app.handle(key(KeyCode::Esc));
    app.handle(key(KeyCode::Esc));
    assert!(!screen(&mut app, 120, 30).contains("Effective now"));
    // Reopening starts from the effective values again.
    let s = open(&mut app);
    assert!(s.contains("local/alpha_"), "{s}");
}

#[test]
fn the_auto_model_and_prompt_are_independent_of_the_coding_model() {
    let mut app = TuiApp::new(snapshot_with(CONFIG, &[]));
    open(&mut app);
    app.handle(key(KeyCode::Tab)); // Auto model
    set(&mut app, "local/beta");
    let (_, patch, _) = saved(&app.handle(key(KeyCode::Enter)));
    assert_eq!(patch.auto_model, Some(sel("local", "beta")));
    assert_eq!(patch.selected_model, None, "the coding model is untouched");
    assert_eq!(patch.auto_prompt, None);
    // No SelectModel is issued: the session's model does not change.
    assert_eq!(
        app.selected_model().map(|m| m.model.as_str()),
        Some("alpha")
    );
}

#[test]
fn prompt_and_settings_save_in_order_and_a_failure_stops_the_second() {
    let mut app = TuiApp::new(snapshot_with(CONFIG, &[]));
    open(&mut app);
    set(&mut app, "local/beta");
    app.handle(key(KeyCode::Tab));
    app.handle(key(KeyCode::Tab)); // Auto prompt
    type_str(&mut app, "Be strict.");
    let first = app.handle(key(KeyCode::Enter));
    // Only the settings file goes first; the prompt waits for its success.
    let (_, patch, _) = saved(&first);
    assert!(patch.selected_model.is_some() && patch.auto_prompt.is_none());
    assert!(app.take_commands().is_empty());
    result(&mut app, Scope::Global, Ok(4));
    let second = app.take_commands();
    let (_, patch, generation) = saved(&second);
    assert_eq!(patch.auto_prompt.as_deref(), Some("Be strict."));
    assert_eq!(
        generation, 4,
        "the next step names the generation just produced"
    );
    result(&mut app, Scope::Global, Ok(5));
    assert!(screen(&mut app, 120, 30).contains("Saved to Global."));

    // A failed first step means the second is never sent.
    let mut app = TuiApp::new(snapshot_with(CONFIG, &[]));
    open(&mut app);
    set(&mut app, "local/beta");
    app.handle(key(KeyCode::Tab));
    app.handle(key(KeyCode::Tab));
    type_str(&mut app, "Be strict.");
    app.handle(key(KeyCode::Enter));
    result(&mut app, Scope::Global, Err(SettingsError::Conflict));
    assert!(app.take_commands().is_empty());
    let s = screen(&mut app, 120, 30);
    assert!(s.contains("Not saved:") && !s.contains("Saved to"), "{s}");
    // The abandoned prompt save stays abandoned when a later, unrelated save succeeds.
    result(&mut app, Scope::Global, Ok(1));
    assert!(
        app.take_commands().is_empty(),
        "a stale second step was released"
    );
}

#[test]
fn a_project_save_of_prompt_and_settings_together_is_refused() {
    let mut app = TuiApp::new(snapshot_with(CONFIG, &[]));
    open(&mut app);
    choose_project(&mut app);
    set(&mut app, "local/beta");
    app.handle(key(KeyCode::Tab));
    app.handle(key(KeyCode::Tab));
    type_str(&mut app, "Be strict.");
    assert!(app.handle(key(KeyCode::Enter)).is_empty());
    assert!(screen(&mut app, 120, 30).contains("separately"));
}

#[test]
fn the_editor_is_closed_for_a_running_turn_result_and_ignores_input_when_hidden() {
    let mut app = TuiApp::new(snapshot_with(CONFIG, &[]));
    open(&mut app);
    set(&mut app, "local/beta");
    app.handle(Event::Resize(50, 15));
    assert!(app.handle(key(KeyCode::Enter)).is_empty());
    app.handle(Event::Resize(120, 30));
    // The runtime refuses while a turn runs; the edits survive for a retry.
    saved(&app.handle(key(KeyCode::Enter)));
    result(&mut app, Scope::Global, Err(SettingsError::Busy));
    let s = screen(&mut app, 120, 30);
    assert!(s.contains("Not saved:") && s.contains("local/beta_"), "{s}");
}

#[test]
fn an_undelivered_change_releases_the_dialog_and_drops_the_chain() {
    let mut app = TuiApp::new(snapshot_with(CONFIG, &[]));
    open(&mut app);
    // Edit the prompt and the model: a two-step save (settings, then the prompt).
    set(&mut app, "local/beta");
    app.handle(key(KeyCode::Tab));
    app.handle(key(KeyCode::Tab));
    type_str(&mut app, "Be strict.");
    let first = app.handle(key(KeyCode::Enter));
    assert_eq!(first.len(), 1, "the second step waits: {first:?}");
    // The command never reached the runtime.
    app.change_not_delivered();
    let shown = screen(&mut app, 120, 30);
    assert!(shown.contains("Not saved:"), "{shown}");
    assert!(shown.contains("could not be sent"), "{shown}");
    assert!(shown.contains("Be strict."), "edits are kept: {shown}");
    assert!(
        app.take_commands().is_empty(),
        "the second step was abandoned"
    );
    // Retrying is possible.
    let retry = app.handle(ctrl('s'));
    assert_eq!(retry.len(), 1, "{retry:?}");
}

#[test]
fn a_delayed_older_snapshot_does_not_roll_back_state_or_generation() {
    let mut app = TuiApp::new(snapshot_with(CONFIG, &[]));
    result(&mut app, Scope::Global, Ok(2));
    let mut old = snapshot_with(CONFIG, &[]);
    old.generation = 1;
    app.set_snapshot(old);
    open(&mut app);
    set(&mut app, "local/beta");
    let (_, _, generation) = saved(&app.handle(key(KeyCode::Enter)));
    assert_eq!(generation, 2, "the newer generation was kept");
    // A snapshot of the same or a newer generation is adopted.
    let mut newer = snapshot_selecting("beta");
    newer.generation = 3;
    app.set_snapshot(newer);
    assert_eq!(
        app.snapshot().settings.selected_model,
        Some(sel("local", "beta"))
    );
}

/// Two saved grants show generation 2; the reload after them installs 3 (the runtime keeps one
/// increasing clock), so a settings reply fetched before the reload and delivered after it is
/// older than the generation the reload announced and must not replace the reloaded state.
#[test]
fn an_older_settings_reply_delivered_after_a_reload_is_ignored() {
    let mut app = TuiApp::new(snapshot_with(CONFIG, &[]));
    let mut shown = snapshot_with(CONFIG, &[]);
    shown.generation = 2;
    app.set_snapshot(shown.clone());
    let _ = app.update(RuntimeEvent::ConfigReloaded { generation: 3 });
    let mut reloaded = snapshot_selecting("beta");
    reloaded.generation = 3;
    app.set_snapshot(reloaded);
    app.set_snapshot(shown);
    assert_eq!(
        app.snapshot().settings.selected_model,
        Some(sel("local", "beta")),
        "the delayed generation-2 reply did not overwrite the reloaded settings"
    );
    open(&mut app);
    set(&mut app, "local/alpha");
    let (_, _, generation) = saved(&app.handle(key(KeyCode::Enter)));
    assert_eq!(generation, 3, "the next save names the reloaded generation");
}

#[test]
fn clearing_the_theme_is_refused_because_the_save_cannot_remove_it() {
    let config = format!("{CONFIG}\n[ui]\ntheme = \"dark\"\n");
    let mut app = TuiApp::new(snapshot_with(&config, &[]));
    open(&mut app);
    // Theme is the fifth row: Save to, Coding, Auto model, Auto prompt, Theme.
    for _ in 0..3 {
        app.handle(key(KeyCode::Tab));
    }
    set(&mut app, "");
    assert!(app.handle(key(KeyCode::Enter)).is_empty());
    let s = screen(&mut app, 120, 30);
    assert!(s.contains("Theme cannot be cleared"), "{s}");
}
