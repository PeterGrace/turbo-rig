use ratatui::{Terminal, backend::TestBackend};

#[test]
fn pinned_frontend_stack_builds_a_terminal() {
    let terminal = Terminal::new(TestBackend::new(80, 24));
    assert!(terminal.is_ok());
    let _event: Option<crossterm::event::Event> = None;
    let _theme = ratatui_turbovision::Theme::default();
}
