//! The model picker: grouped by provider, filtered as you type, with each provider's listing
//! status, and a failing provider never hiding another's models.
mod support;

use crossterm::event::{Event, KeyCode};
use support::*;
use turbo_rig_core::{
    ModelSelection, ProviderName, RuntimeCommand, RuntimeEvent,
    providers::{Capability, InventoryOrigin, InventoryStatus, ModelEntry, ModelInventory},
};
use turbo_rig_tui::TuiApp;

fn app2() -> TuiApp {
    TuiApp::new(snapshot_with(TWO_PROVIDERS, &[]))
}

fn entry(id: &str, tools: Capability) -> ModelEntry {
    ModelEntry {
        id: id.into(),
        completion: Capability::Supported,
        tools,
    }
}

fn inventory(
    provider: &str,
    entries: Vec<ModelEntry>,
    origin: InventoryOrigin,
    status: InventoryStatus,
) -> RuntimeEvent {
    RuntimeEvent::ModelInventory(ModelInventory {
        provider: ProviderName(provider.into()),
        entries,
        origin,
        status,
        refreshed_at: None,
    })
}

fn sel(provider: &str, model: &str) -> ModelSelection {
    ModelSelection {
        provider: ProviderName(provider.into()),
        model: model.into(),
    }
}

/// Open the picker the way a user does: F2, then F2 again inside the menu.
fn open(app: &mut TuiApp) -> Vec<RuntimeCommand> {
    screen(app, 120, 30);
    app.handle(key(KeyCode::F(2)));
    app.handle(key(KeyCode::F(2)))
}

#[test]
fn opening_asks_every_provider_to_refresh() {
    let mut app = app2();
    assert_eq!(
        open(&mut app),
        vec![
            RuntimeCommand::RefreshModels(ProviderName("local".into())),
            RuntimeCommand::RefreshModels(ProviderName("remote".into())),
        ]
    );
    let s = screen(&mut app, 120, 30);
    assert!(s.contains("Models") && s.contains("Filter:"), "{s}");
}

#[test]
fn models_are_grouped_labelled_and_a_failed_provider_keeps_the_others() {
    let mut app = app2();
    open(&mut app);
    app.update(inventory(
        "local",
        vec![
            entry("alpha", Capability::Supported),
            entry("gamma", Capability::Unknown),
        ],
        InventoryOrigin::Live,
        InventoryStatus::Ready,
    ))
    .unwrap();
    app.update(inventory(
        "remote",
        vec![entry("gpt-cached", Capability::Unsupported)],
        InventoryOrigin::Cached,
        InventoryStatus::RequestFailed,
    ))
    .unwrap();
    let s = screen(&mut app, 120, 30);
    // Each provider has its own header and status.
    assert!(s.contains("local (ollama): live, 2 models"), "{s}");
    assert!(
        s.contains("remote (openai): FAILED: request failed, showing the cached list"),
        "{s}"
    );
    // Live, cached and manual are told apart; capability gaps are warned about.
    assert!(s.contains("alpha") && s.contains("[live]"), "{s}");
    assert!(s.contains("gamma") && s.contains("tools: unknown"), "{s}");
    assert!(
        s.contains("gpt-cached") && s.contains("[cached]") && s.contains("NO tool support"),
        "{s}"
    );
    // A configured model the provider did not list stays selectable, marked manual.
    assert!(s.contains("beta") && s.contains("[manual]"), "{s}");
    assert!(s.contains("gpt-x"), "{s}");
}

#[test]
fn filtering_narrows_the_list_and_enter_selects_the_highlighted_model() {
    let mut app = app2();
    open(&mut app);
    app.update(inventory(
        "local",
        vec![
            entry("alpha", Capability::Supported),
            entry("gamma", Capability::Supported),
        ],
        InventoryOrigin::Live,
        InventoryStatus::Ready,
    ))
    .unwrap();
    type_str(&mut app, "gam");
    let s = screen(&mut app, 120, 30);
    assert!(s.contains("Filter: gam"), "{s}");
    assert!(
        s.contains("gamma") && !s.contains("alpha  [") && !s.contains("gpt-x"),
        "{s}"
    );
    assert_eq!(
        app.handle(key(KeyCode::Enter)),
        vec![RuntimeCommand::SelectModel(sel("local", "gamma"))]
    );
    // The picker closed.
    assert!(!screen(&mut app, 120, 30).contains("Filter:"));
}

#[test]
fn arrows_and_clicks_choose_and_ctrl_r_refreshes() {
    let mut app = app2();
    open(&mut app);
    app.handle(key(KeyCode::Down));
    assert_eq!(
        app.handle(key(KeyCode::Enter)),
        vec![RuntimeCommand::SelectModel(sel("local", "beta"))]
    );
    open(&mut app);
    let s = screen(&mut app, 120, 30);
    let (x, y) = find(&s, "gpt-x").unwrap();
    assert_eq!(
        app.handle(click(x + 1, y)),
        Vec::<RuntimeCommand>::new(),
        "a click selects the row; Enter uses it"
    );
    assert_eq!(
        app.handle(key(KeyCode::Enter)),
        vec![RuntimeCommand::SelectModel(sel("remote", "gpt-x"))]
    );
    open(&mut app);
    assert_eq!(app.handle(ctrl('r')).len(), 2);
}

#[test]
fn unavailable_and_unlisted_providers_say_so_without_inventing_models() {
    let mut app = app2();
    open(&mut app);
    app.update(inventory(
        "remote",
        vec![],
        InventoryOrigin::Live,
        InventoryStatus::MissingCredential,
    ))
    .unwrap();
    let s = screen(&mut app, 120, 30);
    assert!(
        s.contains("remote (openai): FAILED: credential variable is not set"),
        "{s}"
    );
    assert!(
        s.contains("local (ollama): not listed yet; 2 configured"),
        "{s}"
    );
    // The manual entry is still offered.
    assert!(s.contains("gpt-x") && s.contains("[manual]"), "{s}");
}

#[test]
fn model_names_cannot_inject_menu_markup_or_terminal_codes() {
    let mut app = app2();
    open(&mut app);
    app.update(inventory(
        "local",
        vec![entry("a~b\u{1b}[31mred", Capability::Supported)],
        InventoryOrigin::Live,
        InventoryStatus::Ready,
    ))
    .unwrap();
    let s = screen(&mut app, 120, 30);
    assert!(!s.contains('\u{1b}'), "{s}");
    assert!(s.contains("a\u{223C}b"), "{s}");
}

#[test]
fn the_picker_ignores_input_while_hidden_below_the_minimum_size() {
    let mut app = app2();
    open(&mut app);
    app.handle(Event::Resize(50, 15));
    assert!(app.handle(key(KeyCode::Enter)).is_empty());
    assert!(app.handle(ch('z')).is_empty());
    app.handle(Event::Resize(120, 30));
    let s = screen(&mut app, 120, 30);
    assert!(
        s.contains("Filter: _"),
        "typing while hidden changed the filter:\n{s}"
    );
}

#[test]
fn a_configured_model_the_provider_says_cannot_complete_is_not_offered() {
    let mut app = app2();
    open(&mut app);
    // `beta` is configured for `local` and listed by it as unable to complete.
    app.update(inventory(
        "local",
        vec![
            entry("alpha", Capability::Supported),
            ModelEntry {
                id: "beta".into(),
                completion: Capability::Unsupported,
                tools: Capability::Supported,
            },
        ],
        InventoryOrigin::Live,
        InventoryStatus::Ready,
    ))
    .unwrap();
    let s = screen(&mut app, 120, 30);
    assert!(s.contains("alpha"), "{s}");
    assert!(
        !s.contains("beta"),
        "neither listed nor re-added as manual:\n{s}"
    );
    // Nor can it be selected by filtering for it.
    type_str(&mut app, "beta");
    assert!(app.handle(key(KeyCode::Enter)).is_empty());
    assert!(app.take_commands().is_empty());
}
