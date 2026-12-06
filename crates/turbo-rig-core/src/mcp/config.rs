//! Validated, immutable description of one configured server.

use sha2::{Digest, Sha256};

use crate::{
    Fingerprint, ServerId,
    config::McpServer,
    mcp::{McpError, McpErrorKind},
};

/// How the connection authenticates. Credentials are never stored in a spec.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AuthMode {
    /// No authentication.
    None,
    /// A static bearer token from the environment variable the entry names.
    Bearer,
    /// Standard MCP OAuth, completed by a later task through [`super::CredentialSource`].
    OAuth,
}

/// Where the server runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Endpoint {
    Stdio { command: String, args: Vec<String> },
    Http { url: String },
}

/// OAuth settings of an HTTP server entry. None of these is a secret.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct OAuthSettings {
    pub client_id: Option<String>,
    pub redirect_uri: Option<String>,
    pub scopes: Vec<String>,
}

/// A validated server entry.
#[derive(Clone, Debug)]
pub(crate) struct ServerSpec {
    pub id: ServerId,
    pub endpoint: Endpoint,
    pub enabled: bool,
    pub auth: AuthMode,
    /// Name of the environment variable holding the credential, if any.
    pub credential: Option<String>,
    /// Present for HTTP entries; used only with [`AuthMode::OAuth`].
    pub oauth: OAuthSettings,
    /// Binds the endpoint or launch command, credential reference and identity.
    pub fingerprint: Fingerprint,
}

/// Longest server ID, so namespaced tool names stay within provider limits.
pub(crate) const MAX_SERVER_ID: usize = 32;

/// A server ID is a conservative model-name fragment: `[A-Za-z0-9_-]`, no `__`, and no
/// trailing `_` (so the first `__` after the prefix always ends the server part).
pub(crate) fn valid_server_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_SERVER_ID
        && !id.contains("__")
        && !id.ends_with('_')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn loopback(host: &url::Host<&str>) -> bool {
    match host {
        url::Host::Domain(d) => d.eq_ignore_ascii_case("localhost"),
        url::Host::Ipv4(ip) => ip.is_loopback(),
        url::Host::Ipv6(ip) => ip.is_loopback(),
    }
}

/// Accept HTTPS, or HTTP only to a loopback host; refuse embedded credentials and any
/// query or fragment (secrets and state do not belong in a configured URL).
pub(crate) fn valid_url(raw: &str) -> bool {
    let Ok(url) = url::Url::parse(raw) else {
        return false;
    };
    let host_ok = url.host().is_some_and(|h| match url.scheme() {
        "https" => true,
        "http" => loopback(&h),
        _ => false,
    });
    host_ok
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
}

fn fingerprint(parts: &[&str]) -> Fingerprint {
    let mut hash = Sha256::new();
    hash.update(b"turbo-rig mcp source v1");
    for part in parts {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    Fingerprint(format!("{:x}", hash.finalize()))
}

impl ServerSpec {
    /// Validate one configuration entry; the error is safe to show.
    pub(crate) fn parse(id: &ServerId, server: &McpServer) -> Result<Self, McpError> {
        let invalid = |why: &'static str| McpError::new(McpErrorKind::InvalidConfig, why);
        if !valid_server_id(&id.0) {
            return Err(invalid(
                "server name must be 1-32 of A-Z a-z 0-9 _ - without __ or trailing _",
            ));
        }
        let mut oauth = OAuthSettings::default();
        let (endpoint, enabled, auth, credential) = match server {
            McpServer::Stdio {
                command,
                args,
                enabled,
                auth,
                credential,
            } => {
                if command.trim().is_empty() || command.contains('\0') {
                    return Err(invalid("stdio command is empty"));
                }
                (
                    Endpoint::Stdio {
                        command: command.clone(),
                        args: args.clone(),
                    },
                    *enabled,
                    auth,
                    credential,
                )
            }
            McpServer::Http {
                url,
                enabled,
                auth,
                credential,
                client_id,
                redirect_uri,
                scopes,
            } => {
                if !valid_url(url) {
                    return Err(invalid(
                        "http url must be https (or loopback http) without credentials or query",
                    ));
                }
                if redirect_uri.as_deref().is_some_and(|r| !valid_url(r)) {
                    return Err(invalid(
                        "oauth redirect_uri must be https (or loopback http) without credentials or query",
                    ));
                }
                if client_id.as_deref().is_some_and(|c| {
                    c.is_empty() || c.len() > 512 || c.chars().any(char::is_control)
                }) || scopes.len() > 32
                    || scopes.iter().any(|s| {
                        s.is_empty()
                            || s.len() > 128
                            || s.chars().any(|c| c.is_control() || c.is_whitespace())
                    })
                {
                    return Err(invalid("oauth client_id or scopes are invalid"));
                }
                oauth = OAuthSettings {
                    client_id: client_id.clone(),
                    redirect_uri: redirect_uri.clone(),
                    scopes: scopes.clone(),
                };
                (
                    Endpoint::Http { url: url.clone() },
                    *enabled,
                    auth,
                    credential,
                )
            }
        };
        let auth = match auth.as_deref() {
            None | Some("none") => AuthMode::None,
            Some("bearer") => AuthMode::Bearer,
            Some("oauth") if matches!(endpoint, Endpoint::Http { .. }) => AuthMode::OAuth,
            Some(_) => return Err(invalid("auth must be none, bearer, or oauth (http only)")),
        };
        if auth == AuthMode::Bearer && credential.is_none() {
            return Err(invalid("bearer auth needs a credential reference"));
        }
        let cred = credential.as_deref().unwrap_or("");
        let fingerprint = match &endpoint {
            Endpoint::Stdio { command, args } => {
                let mut parts = vec!["stdio", id.0.as_str(), command.as_str(), cred];
                parts.extend(args.iter().map(String::as_str));
                fingerprint(&parts)
            }
            Endpoint::Http { url } => {
                let mut parts = vec!["http", id.0.as_str(), url.as_str(), cred];
                // The credential binding of an OAuth server includes who it signs in as, so a
                // changed client, redirect or scope set invalidates grants made for the old one.
                let mut scopes = oauth.scopes.clone();
                scopes.sort();
                if auth == AuthMode::OAuth {
                    parts.push("oauth");
                    parts.push(oauth.client_id.as_deref().unwrap_or(""));
                    parts.push(oauth.redirect_uri.as_deref().unwrap_or(""));
                    parts.extend(scopes.iter().map(String::as_str));
                }
                fingerprint(&parts)
            }
        };
        Ok(Self {
            id: id.clone(),
            endpoint,
            enabled,
            auth,
            credential: credential.clone(),
            oauth,
            fingerprint,
        })
    }
}
