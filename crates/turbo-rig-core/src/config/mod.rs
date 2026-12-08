//! Scoped settings, provenance, project trust, and conflict-checked persistence.

mod merge;
mod paths;
mod schema;
mod store;
mod trust;

pub use merge::{CliOverrides, ConfigLoader, ConfigSnapshot, EnvOverrides, Origin, Origins};
pub use paths::ConfigPaths;
pub use schema::{
    ApprovalMode, Grant, LimitsPatch, McpServer, Permissions, Provider, Settings, SettingsPatch,
    UiSettings,
};
pub use store::ConfigStore;
pub use trust::TrustStore;
