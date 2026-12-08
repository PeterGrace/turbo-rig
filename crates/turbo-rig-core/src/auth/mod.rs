//! Generic MCP OAuth: PKCE sign-in completed by pasting the browser's redirect URL, credentials
//! kept in the OS store (or visibly in memory only), and refresh serialised across processes.

mod callback;
mod credentials;
mod error;
mod lock;
mod oauth;
mod sensitive;
mod state;
mod tokens;

pub use credentials::{
    BackendUnavailable, CredentialBinding, CredentialVault, KeyringBackend, MemoryBackend,
    SecretBackend, StoreMode,
};
pub use error::{OAuthError, OAuthErrorKind};
pub use oauth::{AuthEvent, DEFAULT_REDIRECT_URI, OAuthOptions, OAuthService, PendingSignIn};
pub use sensitive::SensitiveUrl;
