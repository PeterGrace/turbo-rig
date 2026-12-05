use crate::ModelSelection;

/// Commands accepted by the runtime; later tasks add their own typed payloads.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RuntimeCommand {
    /// Submit user text for a turn.
    Submit(String),
    /// Cancel the current turn.
    Cancel,
    /// Select a configured model.
    SelectModel(ModelSelection),
    /// Stop the runtime.
    Shutdown,
}

/// Events emitted by the runtime. Credentials must never be included.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RuntimeEvent {
    /// A recoverable, sanitized error message.
    Error(String),
}
