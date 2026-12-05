use secrecy::{ExposeSecret, SecretString};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn async_and_configuration_dependencies_are_available() {
    let value: toml::Value = toml::from_str("enabled = true").expect("parse fixture");
    assert_eq!(value["enabled"].as_bool(), Some(true));
    let token = CancellationToken::new();
    token.cancel();
    token.cancelled().await;
    let secret = SecretString::from("fixture");
    assert_eq!(secret.expose_secret(), "fixture");
    tracing::trace!("foundation contract");
}
