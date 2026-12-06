//! Conversion of server results into bounded, sanitized tool outcomes.

use rmcp::model::{CallToolResult, ContentBlock};
use serde_json::{Value, json};

use crate::{approval::ToolOutcome, tools::sanitize::OutputSanitizer};

pub(super) fn clean(text: &str) -> String {
    let mut sanitizer = OutputSanitizer::default();
    let mut out = sanitizer.push(text.as_bytes());
    out.push_str(&sanitizer.finish());
    out
}

/// Cut at a character boundary at or below `max` bytes.
pub(super) fn cut(text: &mut String, max: usize) -> bool {
    if text.len() <= max {
        return false;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    true
}

fn kind(block: &ContentBlock) -> &'static str {
    match block {
        ContentBlock::Image(_) => "image",
        ContentBlock::Audio(_) => "audio",
        ContentBlock::Resource(_) => "embedded resource",
        ContentBlock::ResourceLink(_) => "resource link",
        _ => "unsupported",
    }
}

/// Text and structured content are kept (sanitized, bounded by `max_bytes` in total).
/// Content that cannot be shown as text is replaced by an explicit note, never dropped
/// silently or executed. A server-reported error is an `Error` outcome: its text is
/// untrusted and is not forwarded.
pub(super) fn outcome(result: &CallToolResult, max_bytes: usize) -> ToolOutcome {
    if result.is_error == Some(true) {
        return ToolOutcome::Error;
    }
    let mut budget = max_bytes;
    let mut truncated = false;
    let mut content = Vec::new();
    for block in &result.content {
        if let ContentBlock::Text(text) = block {
            let mut text = clean(&text.text);
            truncated |= cut(&mut text, budget);
            budget -= text.len();
            content.push(json!({"type": "text", "text": text}));
        } else {
            content.push(json!({
                "type": kind(block),
                "note": "content of this type is not shown to the model",
            }));
        }
        if truncated {
            break;
        }
    }
    let structured =
        result
            .structured_content
            .as_ref()
            .map(|value| match serde_json::to_string(value) {
                Ok(text) if text.len() <= budget => value.clone(),
                _ => {
                    truncated = true;
                    Value::String("structured content omitted: larger than the output limit".into())
                }
            });
    let mut out = json!({"content": content});
    if let Some(structured) = structured {
        out["structured_content"] = structured;
    }
    if truncated {
        out["truncated"] = Value::Bool(true);
    }
    ToolOutcome::Success(out)
}
