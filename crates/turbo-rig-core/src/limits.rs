use std::time::Duration;

use crate::AppError;

/// Configurable limits for operations and retained data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Provider request deadline.
    pub provider_request: Duration,
    /// MCP request deadline.
    pub mcp_request: Duration,
    /// Auto evaluator request deadline.
    pub auto_request: Duration,
    /// Shell command deadline.
    pub shell: Duration,
    /// OAuth flow deadline.
    pub oauth_flow: Duration,
    /// Grace period for shutdown.
    pub shutdown_grace: Duration,
    /// Maximum captured bytes per tool call.
    pub tool_output_bytes: usize,
    /// Maximum bytes read per file.
    pub file_read_bytes: usize,
    /// Maximum evaluator input bytes.
    pub evaluator_input_bytes: usize,
    /// Maximum tool calls in one turn.
    pub tool_calls_per_turn: usize,
    /// Capacity of the lossless control event channel.
    pub control_events: usize,
    /// Maximum bytes in a loaded session window.
    pub session_window_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            provider_request: Duration::from_secs(30),
            mcp_request: Duration::from_secs(30),
            auto_request: Duration::from_secs(15),
            shell: Duration::from_secs(120),
            oauth_flow: Duration::from_secs(600),
            shutdown_grace: Duration::from_secs(5),
            tool_output_bytes: 1024 * 1024,
            file_read_bytes: 256 * 1024,
            evaluator_input_bytes: 64 * 1024,
            tool_calls_per_turn: 64,
            control_events: 256,
            session_window_bytes: 4 * 1024 * 1024,
        }
    }
}

impl Limits {
    /// Validate all bounds, returning the original limits on success.
    ///
    /// # Errors
    /// Returns [`AppError::InvalidLimit`] when a bound is zero or output is below 128 bytes.
    pub fn validated(self) -> Result<Self, AppError> {
        for (name, zero) in [
            ("provider_request", self.provider_request.is_zero()),
            ("mcp_request", self.mcp_request.is_zero()),
            ("auto_request", self.auto_request.is_zero()),
            ("shell", self.shell.is_zero()),
            ("oauth_flow", self.oauth_flow.is_zero()),
            ("shutdown_grace", self.shutdown_grace.is_zero()),
            ("tool_output_bytes", self.tool_output_bytes < 128),
            ("file_read_bytes", self.file_read_bytes == 0),
            ("evaluator_input_bytes", self.evaluator_input_bytes == 0),
            ("tool_calls_per_turn", self.tool_calls_per_turn == 0),
            ("control_events", self.control_events == 0),
            ("session_window_bytes", self.session_window_bytes == 0),
        ] {
            if zero {
                return Err(AppError::InvalidLimit(name));
            }
        }
        Ok(self)
    }
}
