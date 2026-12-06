//! Shared contracts for the turbo-rig runtime.

pub mod approval;
pub mod auth;
pub mod config;
pub mod mcp;
pub mod providers;
pub mod runtime;
pub mod sessions;
pub mod tools;

mod error;
mod events;
mod limits;
mod types;

pub use error::AppError;
pub use events::{
    RevokeTarget, RuntimeCommand, RuntimeEvent, SettingsAction, SettingsError, ToolStatus,
    TurnOutcome,
};
pub use limits::Limits;
pub use runtime::Events;
pub use types::{
    CallId, Fingerprint, FlowId, ModelSelection, ProjectId, ProviderName, Scope, ServerId,
    SessionId, TurnId,
};

/// An object-safe, sendable future returning a core result.
pub type AppFuture<'a, T> = futures::future::BoxFuture<'a, Result<T, AppError>>;
