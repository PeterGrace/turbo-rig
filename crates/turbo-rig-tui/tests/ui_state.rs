//! Persistence of the inspector layout: `ui-state.toml` beside the settings. Every test uses
//! its own temporary directory; nothing touches the real home.
mod support;
use std::{os::unix::fs::MetadataExt, path::Path};

use crossterm::event::{KeyCode, KeyModifiers};
use support::*;
use turbo_rig_tui::{Dock, InspectorLayout, TuiApp, UI_STATE_FILE, UiStateStore};

fn custom() -> InspectorLayout {
    InspectorLayout {
        visible: false,
        dock: Dock::Bottom,
        right_fraction: 433,
        bottom_fraction: 701,
    }
}

fn app_with(dir: &Path) -> TuiApp {
    let (snap, _) = snapshot(CONFIG);
    TuiApp::new(snap).with_ui_state(UiStateStore::new(dir))
}

fn inode(dir: &Path) -> u64 {
    std::fs::metadata(dir.join(UI_STATE_FILE)).unwrap().ino()
}

#[test]
fn a_saved_layout_loads_back_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let store = UiStateStore::new(dir.path());
    store.save(&custom()).unwrap();
    let loaded = store.load();
    assert_eq!(loaded.layout, custom());
    assert_eq!(loaded.warning, None);
    let text = std::fs::read_to_string(dir.path().join(UI_STATE_FILE)).unwrap();
    assert!(text.contains("version = 1"), "{text}");
}

#[test]
fn a_missing_file_gives_the_defaults_without_a_warning_or_a_file() {
    let dir = tempfile::tempdir().unwrap();
    let loaded = UiStateStore::new(dir.path()).load();
    assert_eq!(loaded.layout, InspectorLayout::default());
    assert_eq!(loaded.warning, None);
    assert_eq!(
        (
            loaded.layout.visible,
            loaded.layout.dock,
            loaded.layout.right_fraction
        ),
        (true, Dock::Right, 600)
    );
    assert!(
        !dir.path().join(UI_STATE_FILE).exists(),
        "loading never writes"
    );
}

#[test]
fn a_bad_file_gives_the_defaults_and_a_warning() {
    let good = "[inspector]\nvisible = false\ndock = \"bottom\"\nright_fraction = 500\nbottom_fraction = 500\n";
    let cases: Vec<(&str, String)> = vec![
        ("not toml", "this is {{ not toml".into()),
        ("empty", String::new()),
        ("no version", good.into()),
        ("unknown version", format!("version = 2\n{good}")),
        ("version type", format!("version = \"1\"\n{good}")),
        (
            "wrong dock",
            format!("version = 1\n{}", good.replace("bottom", "left")),
        ),
        (
            "fraction zero",
            format!("version = 1\n{}", good.replace("500", "0")),
        ),
        (
            "fraction 1000",
            format!("version = 1\n{}", good.replace("500", "1000")),
        ),
        (
            "missing field",
            "version = 1\n[inspector]\nvisible = true\n".into(),
        ),
        (
            "too large",
            format!("version = 1\n# {}\n{good}", "x".repeat(20_000)),
        ),
    ];
    for (name, text) in cases {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(UI_STATE_FILE), &text).unwrap();
        let loaded = UiStateStore::new(dir.path()).load();
        assert_eq!(loaded.layout, InspectorLayout::default(), "{name}");
        let warning = loaded
            .warning
            .unwrap_or_else(|| panic!("{name}: no warning"));
        assert!(warning.contains("ui-state.toml"), "{name}: {warning}");
        if name == "unknown version" {
            assert!(warning.contains("version"), "{warning}");
        }
    }
    // A directory where the file should be is unreadable, and must not block either.
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(UI_STATE_FILE)).unwrap();
    assert!(UiStateStore::new(dir.path()).load().warning.is_some());
}

#[test]
fn startup_uses_the_saved_layout_and_a_bad_file_warns_but_never_blocks() {
    let dir = tempfile::tempdir().unwrap();
    UiStateStore::new(dir.path()).save(&custom()).unwrap();
    let mut app = app_with(dir.path());
    assert_eq!(app.inspector_layout(), custom());
    let s = screen(&mut app, 120, 30);
    assert!(
        !s.contains("Tool details") && !s.contains("ui-state"),
        "{s}"
    );

    let bad = tempfile::tempdir().unwrap();
    std::fs::write(bad.path().join(UI_STATE_FILE), "version = 9\n").unwrap();
    let mut app = app_with(bad.path());
    assert_eq!(app.inspector_layout(), InspectorLayout::default());
    let s = screen(&mut app, 140, 30);
    assert!(
        s.contains("unknown version") && s.contains("Tool details"),
        "{s}"
    );
    // Only the next committed change overwrites it, and that clears the warning.
    app.handle(key(KeyCode::Tab));
    screen(&mut app, 140, 30);
    assert_eq!(
        std::fs::read_to_string(bad.path().join(UI_STATE_FILE)).unwrap(),
        "version = 9\n"
    );
    app.handle(key(KeyCode::F(6)));
    let text = std::fs::read_to_string(bad.path().join(UI_STATE_FILE)).unwrap();
    assert!(
        text.contains("version = 1") && text.contains("visible = false"),
        "{text}"
    );
    assert!(!screen(&mut app, 140, 30).contains("unknown version"));
}

#[test]
fn only_committed_changes_write_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_with(dir.path());
    let file = dir.path().join(UI_STATE_FILE);
    screen(&mut app, 120, 30);
    assert!(!file.exists(), "starting writes nothing");

    // Toggle is a commit.
    app.handle(key(KeyCode::F(6)));
    assert!(file.exists());
    app.handle(key(KeyCode::F(6)));
    let mut last = inode(dir.path());
    let written = |last: &mut u64| {
        let now = inode(dir.path());
        let changed = now != *last;
        *last = now;
        changed
    };

    // Keyboard resize: arrows are not commits, Esc undoes, Enter commits.
    app.handle(keym(KeyCode::F(5), KeyModifiers::CONTROL));
    app.handle(keym(KeyCode::Left, KeyModifiers::SHIFT));
    assert!(!written(&mut last), "no write while moving");
    app.handle(key(KeyCode::Esc));
    assert!(!written(&mut last), "Esc is not a commit");
    app.handle(keym(KeyCode::F(5), KeyModifiers::CONTROL));
    app.handle(key(KeyCode::Enter));
    assert!(
        !written(&mut last),
        "keeping an unchanged size writes nothing"
    );
    app.handle(keym(KeyCode::F(5), KeyModifiers::CONTROL));
    app.handle(keym(KeyCode::Left, KeyModifiers::SHIFT));
    app.handle(key(KeyCode::Enter));
    assert!(written(&mut last), "Enter commits");

    // Mouse: nothing during the drag, one write at release.
    screen(&mut app, 120, 30);
    app.handle(click(66, 5));
    app.handle(drag(60, 5));
    app.handle(drag(55, 5));
    assert!(!written(&mut last), "no write on each drag step");
    app.handle(release(55, 5));
    assert!(written(&mut last), "release commits");

    // Dock and reset commit too, and what was written is what a fresh start reads.
    app.handle(alt('w'));
    app.handle(ch('b'));
    assert!(written(&mut last));
    app.handle(alt('w'));
    app.handle(ch('e'));
    assert!(
        !written(&mut last),
        "a reset to the value already saved writes nothing"
    );
    let again = UiStateStore::new(dir.path()).load();
    assert_eq!(again.layout, app.inspector_layout());
    assert_eq!(again.layout.dock, Dock::Bottom);
    assert_eq!(
        again.layout.right_fraction, 467,
        "the dragged right split was saved"
    );
}

#[test]
fn a_failed_save_is_reported_in_the_status_row_and_changes_nothing_else() {
    let dir = tempfile::tempdir().unwrap();
    // The "directory" is a regular file, so it can never be created.
    let blocker = dir.path().join("blocked");
    std::fs::write(&blocker, "x").unwrap();
    let mut app = app_with(&blocker);
    screen(&mut app, 140, 30);
    app.handle(key(KeyCode::F(6)));
    let s = screen(&mut app, 140, 30);
    assert!(
        s.contains("layout not saved") && !s.contains("Tool details"),
        "{s}"
    );
    assert!(
        !app.inspector_layout().visible,
        "the change still applies for this run"
    );
}

fn saved(dir: &Path) -> InspectorLayout {
    UiStateStore::new(dir).load().layout
}

/// A cell on the divider, as the app draws it at `w` x `h`.
fn grab(app: &mut TuiApp, w: u16, h: u16) -> (u16, u16) {
    screen(app, w, h);
    app.divider_cell().expect("split")
}

#[test]
fn f6_during_a_drag_hides_and_saves_hidden_and_a_later_release_is_harmless() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_with(dir.path());
    let (x, y) = grab(&mut app, 120, 30);
    app.handle(click(x, y));
    app.handle(drag(x - 20, y));
    assert!(app.is_adjusting());
    app.handle(key(KeyCode::F(6)));
    let s = screen(&mut app, 120, 30);
    assert!(!s.contains("Tool details") && !s.contains("Changes"), "{s}");
    assert!(!app.inspector_layout().visible);
    assert!(!app.is_adjusting());
    assert_eq!(saved(dir.path()), app.inspector_layout());
    assert_eq!(app.inspector_layout().right_fraction, 600, "drag undone");
    app.handle(release(x - 20, y));
    assert!(!app.inspector_layout().visible);
    assert_eq!(saved(dir.path()), app.inspector_layout());
}

#[test]
fn a_dock_change_or_reset_during_a_drag_ends_it_first_and_agrees_with_the_file() {
    for entry in ['b', 'e'] {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_with(dir.path());
        let (x, y) = grab(&mut app, 120, 30);
        app.handle(click(x, y));
        app.handle(drag(x - 20, y));
        app.handle(alt('w'));
        app.handle(ch(entry));
        assert!(!app.is_adjusting());
        app.handle(release(x - 20, y));
        assert_eq!(saved(dir.path()), app.inspector_layout(), "entry {entry}");
        assert!(app.inspector_layout().visible);
        assert_eq!(app.inspector_layout().right_fraction, 600);
    }
}

#[test]
fn f6_or_a_dock_change_in_resize_mode_leaves_memory_and_file_in_agreement() {
    for follow in [KeyCode::F(6), KeyCode::Char('b')] {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_with(dir.path());
        screen(&mut app, 120, 30);
        app.handle(keym(KeyCode::F(5), KeyModifiers::CONTROL));
        app.handle(key(KeyCode::Left));
        assert!(app.is_adjusting());
        app.handle(key(follow));
        app.handle(key(KeyCode::Esc));
        screen(&mut app, 120, 30);
        assert!(!app.is_adjusting());
        assert_eq!(saved(dir.path()), app.inspector_layout(), "{follow:?}");
    }
}

mod agreement {
    use super::*;
    use proptest::prelude::*;

    #[derive(Clone, Copy, Debug)]
    enum Op {
        F6,
        Dock(char),
        Reset,
        Press,
        Move(i16),
        Release,
        CtrlF5,
        Arrow(bool),
        Enter,
        Esc,
        Resize(u16, u16),
    }

    fn op() -> impl Strategy<Value = Op> {
        prop_oneof![
            Just(Op::F6),
            prop_oneof![Just('r'), Just('b')].prop_map(Op::Dock),
            Just(Op::Reset),
            Just(Op::Press),
            (-30i16..30).prop_map(Op::Move),
            Just(Op::Release),
            Just(Op::CtrlF5),
            any::<bool>().prop_map(Op::Arrow),
            Just(Op::Enter),
            Just(Op::Esc),
            (60u16..160, 16u16..40).prop_map(|(w, h)| Op::Resize(w, h)),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]
        #[test]
        fn the_saved_state_equals_the_preference_whenever_nothing_is_being_adjusted(
            ops in proptest::collection::vec(op(), 1..30),
        ) {
            let dir = tempfile::tempdir().unwrap();
            let mut app = app_with(dir.path());
            let (mut w, mut h) = (120, 30);
            screen(&mut app, w, h);
            let mut at = (0, 0);
            for op in ops {
                match op {
                    Op::F6 => { app.handle(key(KeyCode::F(6))); }
                    Op::Dock(c) => { app.handle(alt('w')); app.handle(ch(c)); }
                    Op::Reset => { app.handle(alt('w')); app.handle(ch('e')); }
                    Op::Press => {
                        if let Some((x, y)) = app.divider_cell() {
                            at = (x, y);
                            app.handle(click(x, y));
                        }
                    }
                    Op::Move(d) => {
                        let x = at.0.saturating_add_signed(d);
                        app.handle(drag(x, at.1.saturating_add_signed(d)));
                    }
                    Op::Release => { app.handle(release(at.0, at.1)); }
                    Op::CtrlF5 => { app.handle(keym(KeyCode::F(5), KeyModifiers::CONTROL)); }
                    Op::Arrow(left) => {
                        app.handle(key(if left { KeyCode::Left } else { KeyCode::Up }));
                    }
                    Op::Enter => { app.handle(key(KeyCode::Enter)); }
                    Op::Esc => { app.handle(key(KeyCode::Esc)); }
                    Op::Resize(nw, nh) => {
                        (w, h) = (nw, nh);
                        app.handle(crossterm::event::Event::Resize(w, h));
                    }
                }
                screen(&mut app, w, h);
                if !app.is_adjusting() {
                    prop_assert_eq!(
                        UiStateStore::new(dir.path()).load().layout,
                        app.inspector_layout(),
                        "after {:?}", op
                    );
                }
            }
        }
    }
}
