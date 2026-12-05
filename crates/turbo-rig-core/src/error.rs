/// Recoverable errors at the application boundary.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum AppError {
    /// A configured resource bound cannot be zero.
    #[error("limit {0} must be greater than zero")]
    InvalidLimit(&'static str),
    /// A configuration file or setting is invalid; values are deliberately omitted.
    #[error("invalid configuration in {0}; check its syntax and supported keys")]
    InvalidConfig(&'static str),
    /// A filesystem operation failed without exposing file contents.
    #[error("configuration filesystem operation failed: {0}")]
    ConfigIo(&'static str),
    /// The loaded configuration no longer matches disk.
    #[error("configuration changed on disk; reload before saving")]
    ConfigConflict,
    /// An explicit project trust approval is required.
    #[error("project configuration is not trusted; review and approve it before applying")]
    ProjectUntrusted,
}
