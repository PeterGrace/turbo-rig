//! Deterministic model-facing names with a reverse mapping to the stable identity.

use super::config::valid_server_id;
use crate::ServerId;

/// Longest tool name accepted by common providers.
pub const MAX_MODEL_NAME: usize = 64;
const PREFIX: &str = "mcp__";

/// `mcp__<server>__<tool>`. Server IDs cannot contain `__`, so the first separator after
/// the prefix is unambiguous and the mapping is injective. Returns `None` rather than
/// truncating when the tool name has unsupported characters or the result is too long.
#[must_use]
pub fn model_name(server: &ServerId, tool: &str) -> Option<String> {
    let tool_ok = !tool.is_empty()
        && tool
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    let name = format!("{PREFIX}{}__{tool}", server.0);
    (valid_server_id(&server.0) && tool_ok && name.len() <= MAX_MODEL_NAME).then_some(name)
}

/// The inverse of [`model_name`].
#[must_use]
pub fn parse_model_name(name: &str) -> Option<(ServerId, String)> {
    let rest = name.strip_prefix(PREFIX)?;
    let (server, tool) = rest.split_once("__")?;
    let server = ServerId(server.to_owned());
    (model_name(&server, tool).as_deref() == Some(name)).then(|| (server, tool.to_owned()))
}
