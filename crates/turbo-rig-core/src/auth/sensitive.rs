//! A URL that may carry an authorization code or the state that guards it.

use secrecy::{ExposeSecret, SecretString};

/// A URL whose text is secret: the consent URL (it names the state and PKCE challenge) or the
/// pasted redirect URL (it carries the authorization code).
///
/// `Debug` and `Display` are redacted and there is no serialization, so it cannot reach a log,
/// an event or a saved record by accident. Only the OAuth dialog calls [`SensitiveUrl::expose`].
#[derive(Clone)]
pub struct SensitiveUrl(SecretString);

impl SensitiveUrl {
    /// Wrap URL text.
    #[must_use]
    pub fn new(text: impl Into<String>) -> Self {
        Self(SecretString::from(text.into()))
    }

    /// The URL text. Call only where the user must see or paste it.
    #[must_use]
    pub fn expose(&self) -> &str {
        self.0.expose_secret()
    }
}

impl std::fmt::Debug for SensitiveUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SensitiveUrl(<redacted>)")
    }
}

impl std::fmt::Display for SensitiveUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted url>")
    }
}

impl PartialEq for SensitiveUrl {
    fn eq(&self, other: &Self) -> bool {
        self.expose() == other.expose()
    }
}
impl Eq for SensitiveUrl {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_and_display_never_show_the_text() {
        let url =
            SensitiveUrl::new("https://x.example.com/cb?code=sentinel-code&state=sentinel-state");
        for text in [
            format!("{url:?}"),
            format!("{url}"),
            format!("{:#?}", Some(&url)),
        ] {
            assert!(!text.contains("sentinel"), "{text}");
        }
        assert!(url.expose().contains("sentinel-code"));
    }
}
