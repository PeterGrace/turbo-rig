#[test]
fn reusable_workspace_crates_are_linkable() {
    assert!(turbo_rig_core::Limits::default().validated().is_ok());
}
