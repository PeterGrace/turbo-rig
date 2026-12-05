/// Recoverable errors at the application boundary.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum AppError {
    /// A configured resource bound cannot be zero.
    #[error("limit {0} must be greater than zero")]
    InvalidLimit(&'static str),
}
