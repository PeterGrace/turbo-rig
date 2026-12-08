//! Fixed, safe sign-in errors. Nothing here carries server text, a URL, or a credential.

/// What went wrong, for a caller or test that needs to tell failures apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum OAuthErrorKind {
    /// The server is not an OAuth HTTP server, or its entry is unusable.
    InvalidConfig,
    /// The server or an advertised URL is not HTTPS (and not loopback).
    Insecure,
    /// OAuth discovery failed, was redirected, or named a disallowed address.
    Discovery,
    /// The authorization server cannot register a client or lacks a required feature.
    Unsupported,
    /// Client registration or the consent URL could not be built.
    Registration,
    /// The flow is unknown, already used, or was cancelled.
    UnknownFlow,
    /// The flow's time to complete ran out.
    Expired,
    /// Too many rejected pastes for one flow.
    TooManyAttempts,
    /// Too many sign-ins are pending.
    TooManyFlows,
    /// The pasted text is not one redirect URL.
    MalformedCallback,
    /// The pasted URL does not match the redirect this flow used.
    RedirectMismatch,
    /// The pasted URL has no `state`.
    MissingState,
    /// The pasted `state` is not this flow's.
    StateMismatch,
    /// The pasted URL has no `code`.
    MissingCode,
    /// A parameter appears more than once.
    DuplicateParameter,
    /// A parameter this flow does not accept.
    UnexpectedParameter,
    /// The response names a different issuer.
    IssuerMismatch,
    /// The user or the server denied the request.
    Denied,
    /// The token exchange was refused or failed.
    Exchange,
    /// Credentials could not be stored or cleared.
    Store,
    /// A deadline passed.
    Timeout,
    /// The operation was cancelled.
    Cancelled,
}

/// A safe error: a kind and a fixed message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OAuthError {
    kind: OAuthErrorKind,
    message: &'static str,
}

impl OAuthError {
    #[must_use]
    pub const fn new(kind: OAuthErrorKind, message: &'static str) -> Self {
        Self { kind, message }
    }
    /// The failure class.
    #[must_use]
    pub fn kind(&self) -> OAuthErrorKind {
        self.kind
    }
    /// Fixed, non-sensitive explanation.
    #[must_use]
    pub fn message(&self) -> &'static str {
        self.message
    }
}

impl std::fmt::Display for OAuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message)
    }
}

impl std::error::Error for OAuthError {}
