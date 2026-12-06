/// Recoverable errors at the application boundary.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum AppError {
    /// Proposal, registration, or call identity is invalid or stale.
    #[error("tool proposal is invalid, stale, or already resolved")]
    InvalidProposal,
    /// Approval state or its bounded control channel is unavailable.
    #[error("approval service unavailable; no tool was authorized")]
    ApprovalUnavailable,
    /// Dangerous bypass needs separate explicit confirmation.
    #[error("dangerous bypass requires explicit confirmation")]
    ConfirmationRequired,
    /// A configured resource bound cannot be zero.
    #[error("limit {0} must be greater than zero")]
    InvalidLimit(&'static str),
    /// A configuration file or setting is invalid; values are deliberately omitted.
    #[error("invalid configuration in {0}; check its syntax and supported keys")]
    InvalidConfig(&'static str),
    /// A filesystem operation failed without exposing file contents.
    #[error("configuration filesystem operation failed: {0}")]
    ConfigIo(&'static str),
    /// The selected provider or model is unavailable; details are deliberately omitted.
    #[error("provider or model unavailable; inspect provider status")]
    ProviderUnavailable,
    /// A terminal operation failed; details are deliberately omitted.
    #[error("terminal operation failed: {0}")]
    Terminal(&'static str),
    /// The loaded configuration no longer matches disk.
    #[error("configuration changed on disk; reload before saving")]
    ConfigConflict,
    /// Configuration input is not a regular file or uses a forbidden symlink.
    #[error("configuration input must be a regular file without symlinks")]
    ConfigInputType,
    /// Configuration input exceeds its allowed byte limit.
    #[error("configuration input exceeds its byte limit")]
    ConfigInputTooLarge,
    /// Replacement occurred but its durability or refreshed state could not be confirmed.
    #[error(
        "settings may have been saved but confirmation failed; reload and inspect the backup before retrying"
    )]
    ConfigSaveUncertain,
    /// An explicit project trust approval is required.
    #[error("project configuration is not trusted; review and approve it before applying")]
    ProjectUntrusted,
    /// The entry a change names does not exist (any more).
    #[error("the requested entry does not exist")]
    NotFound,
    /// The runtime has stopped or its bounded command queue stayed full.
    #[error("runtime is unavailable or its command queue is full")]
    RuntimeUnavailable,
    /// An MCP connection could not be established or used; the text is a fixed safe message.
    #[error("MCP connection unavailable: {0}")]
    McpUnavailable(&'static str),
    /// A sign-in step failed; the text is fixed and safe to show.
    #[error("sign-in failed: {0}")]
    OAuth(crate::auth::OAuthError),
    /// A session could not be saved, loaded or deleted; the text is fixed and safe to show.
    #[error("session: {0}")]
    Session(crate::sessions::SessionError),
}
