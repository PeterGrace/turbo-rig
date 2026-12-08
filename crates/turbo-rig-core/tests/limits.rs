use proptest::prelude::*;
use std::time::Duration;
use turbo_rig_core::Limits;

proptest! {
    #[test]
    fn zero_bounds_are_rejected(index in 0usize..12) {
        let mut limits = Limits::default();
        match index {
            0 => limits.provider_request = Duration::ZERO,
            1 => limits.mcp_request = Duration::ZERO,
            2 => limits.auto_request = Duration::ZERO,
            3 => limits.shell = Duration::ZERO,
            4 => limits.oauth_flow = Duration::ZERO,
            5 => limits.shutdown_grace = Duration::ZERO,
            6 => limits.tool_output_bytes = 0,
            7 => limits.file_read_bytes = 0,
            8 => limits.evaluator_input_bytes = 0,
            9 => limits.tool_calls_per_turn = 0,
            10 => limits.control_events = 0,
            11 => limits.session_window_bytes = 0,
            _ => unreachable!(),
        }
        prop_assert!(limits.validated().is_err());
    }
}

#[test]
fn zero_history_window_is_rejected() {
    let limits = Limits {
        session_window_bytes: 0,
        ..Limits::default()
    };
    assert!(limits.validated().is_err());
}

#[test]
fn default_bounds_are_valid() {
    assert!(Limits::default().validated().is_ok());
}
