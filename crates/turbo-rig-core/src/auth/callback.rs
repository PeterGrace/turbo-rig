//! Strict validation of the pasted redirect URL, before anything is sent to the issuer.

use secrecy::SecretString;
use url::Url;

use super::error::{OAuthError, OAuthErrorKind as K};

/// Longest pasted URL accepted.
pub(crate) const MAX_PASTE_BYTES: usize = 8 * 1024;
const MAX_CODE_BYTES: usize = 4096;

/// An authorization response that matched the flow.
pub(crate) struct Callback {
    /// The one-time authorization code.
    pub code: SecretString,
    /// The issuer the response named (RFC 9207), if any.
    pub issuer: Option<String>,
}

fn err(kind: K, message: &'static str) -> OAuthError {
    OAuthError::new(kind, message)
}

/// Validate `pasted` against the redirect URI and state of one flow.
///
/// Accepts exactly one absolute URL on the flow's redirect origin and path, with no userinfo or
/// fragment, and a query holding `state` and either `code` (plus an optional `iss`) or `error`,
/// each at most once. Anything else is rejected without echoing any of it.
pub(crate) fn validate(
    pasted: &str,
    redirect: &Url,
    expected_state: &str,
) -> Result<Callback, OAuthError> {
    let text = pasted.trim();
    if text.is_empty()
        || text.len() > MAX_PASTE_BYTES
        || text.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(err(
            K::MalformedCallback,
            "paste the complete redirect URL as one line",
        ));
    }
    let url = Url::parse(text)
        .map_err(|_| err(K::MalformedCallback, "the pasted text is not a valid URL"))?;
    if url.scheme() != redirect.scheme()
        || url.host() != redirect.host()
        || url.port_or_known_default() != redirect.port_or_known_default()
        || url.path() != redirect.path()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(err(
            K::RedirectMismatch,
            "the pasted URL is not this sign-in's redirect address",
        ));
    }
    if url.fragment().is_some() {
        return Err(err(
            K::UnexpectedParameter,
            "the redirect URL must not carry a fragment",
        ));
    }
    let (mut code, mut state, mut issuer, mut error) = (None, None, None, None);
    for (key, value) in url.query_pairs() {
        let slot = match key.as_ref() {
            "code" => &mut code,
            "state" => &mut state,
            "iss" => &mut issuer,
            "error" => &mut error,
            // Informational text from the server is not used, but it is a known field.
            "error_description" | "error_uri" => continue,
            _ => {
                return Err(err(
                    K::UnexpectedParameter,
                    "the redirect URL has a parameter this sign-in does not accept",
                ));
            }
        };
        if slot.replace(value.into_owned()).is_some() {
            return Err(err(
                K::DuplicateParameter,
                "the redirect URL repeats a parameter",
            ));
        }
    }
    // `error_description` and `error_uri` may legitimately appear once; repeats are rejected too.
    let repeated_info = ["error_description", "error_uri"]
        .into_iter()
        .any(|name| url.query_pairs().filter(|(k, _)| k == name).count() > 1);
    if repeated_info {
        return Err(err(
            K::DuplicateParameter,
            "the redirect URL repeats a parameter",
        ));
    }
    let state = state.ok_or(err(K::MissingState, "the redirect URL has no state"))?;
    if state != expected_state {
        return Err(err(
            K::StateMismatch,
            "the redirect URL belongs to a different sign-in",
        ));
    }
    if error.is_some() {
        if code.is_some() {
            return Err(err(
                K::UnexpectedParameter,
                "the redirect URL has both a code and an error",
            ));
        }
        return Err(err(
            K::Denied,
            "the authorization server denied the request",
        ));
    }
    let code = code
        .filter(|c| !c.is_empty())
        .ok_or(err(K::MissingCode, "the redirect URL has no code"))?;
    if code.len() > MAX_CODE_BYTES {
        return Err(err(
            K::MalformedCallback,
            "the authorization code is too long",
        ));
    }
    Ok(Callback {
        code: SecretString::from(code),
        issuer,
    })
}

#[cfg(test)]
mod tests {
    use secrecy::ExposeSecret;

    use super::*;

    fn redirect() -> Url {
        Url::parse("http://127.0.0.1:47683/callback").unwrap()
    }
    fn kind(pasted: &str) -> K {
        match validate(pasted, &redirect(), "st") {
            Ok(_) => panic!("accepted {pasted}"),
            Err(e) => e.kind(),
        }
    }

    #[test]
    fn accepts_the_exact_redirect_with_one_code_and_state() {
        let ok = validate(
            "  http://127.0.0.1:47683/callback?code=abc&state=st&iss=https%3A%2F%2Fi.example.com  ",
            &redirect(),
            "st",
        );
        let Ok(Callback { code, issuer }) = ok else {
            panic!("rejected a good callback")
        };
        assert_eq!(code.expose_secret(), "abc");
        assert_eq!(issuer.as_deref(), Some("https://i.example.com"));
    }

    #[test]
    fn rejects_a_state_that_is_missing_or_not_this_flows() {
        assert_eq!(
            kind("http://127.0.0.1:47683/callback?code=c"),
            K::MissingState
        );
        assert_eq!(
            kind("http://127.0.0.1:47683/callback?code=c&state=other"),
            K::StateMismatch
        );
    }

    #[test]
    fn rejects_a_redirect_that_differs_in_scheme_host_port_or_path() {
        for url in [
            "https://127.0.0.1:47683/callback?code=c&state=st",
            "http://localhost:47683/callback?code=c&state=st",
            "http://127.0.0.1:47684/callback?code=c&state=st",
            "http://127.0.0.1:47683/other?code=c&state=st",
            "http://127.0.0.1:47683/callback/?code=c&state=st",
            "http://user@127.0.0.1:47683/callback?code=c&state=st",
        ] {
            assert_eq!(kind(url), K::RedirectMismatch, "{url}");
        }
    }

    #[test]
    fn rejects_duplicate_extra_and_fragment_parameters() {
        assert_eq!(
            kind("http://127.0.0.1:47683/callback?code=a&code=b&state=st"),
            K::DuplicateParameter
        );
        assert_eq!(
            kind("http://127.0.0.1:47683/callback?code=a&state=st&state=st"),
            K::DuplicateParameter
        );
        assert_eq!(
            kind("http://127.0.0.1:47683/callback?code=a&state=st&iss=a&iss=b"),
            K::DuplicateParameter
        );
        assert_eq!(
            kind("http://127.0.0.1:47683/callback?code=a&state=st&extra=1"),
            K::UnexpectedParameter
        );
        assert_eq!(
            kind("http://127.0.0.1:47683/callback?code=a&state=st#frag"),
            K::UnexpectedParameter
        );
    }

    #[test]
    fn rejects_missing_code_denial_and_non_urls() {
        assert_eq!(
            kind("http://127.0.0.1:47683/callback?state=st"),
            K::MissingCode
        );
        assert_eq!(
            kind("http://127.0.0.1:47683/callback?code=&state=st"),
            K::MissingCode
        );
        assert_eq!(
            kind("http://127.0.0.1:47683/callback?error=access_denied&state=st"),
            K::Denied
        );
        assert_eq!(
            kind("http://127.0.0.1:47683/callback?error=x&code=c&state=st"),
            K::UnexpectedParameter
        );
        for bad in [
            "",
            "not a url",
            "http://127.0.0.1:47683/callback?code=a&state=st\nsecond",
        ] {
            assert_eq!(kind(bad), K::MalformedCallback, "{bad:?}");
        }
    }

    #[test]
    fn errors_never_echo_the_pasted_text() {
        let e = validate(
            "http://127.0.0.1:47683/callback?code=sentinel-code&state=sentinel-state",
            &redirect(),
            "st",
        );
        let Err(e) = e else { panic!("accepted") };
        let text = format!("{e} {e:?}");
        assert!(!text.contains("sentinel"), "{text}");
    }
}
