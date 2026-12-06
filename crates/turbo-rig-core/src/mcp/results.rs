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

/// Room kept for the envelope and the bounded truncation or omission marker.
const RESERVE: usize = 128;

/// Sanitize every string (keys included) in a JSON value.
fn clean_value(value: &Value) -> Value {
    match value {
        Value::String(text) => Value::String(clean(text)),
        Value::Array(items) => Value::Array(items.iter().map(clean_value).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, value)| (clean(key), clean_value(value)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Text and structured content are kept (sanitized). The serialized result, envelope and
/// notes included, stays within `max_bytes` plus a fixed 128-byte marker allowance:
/// processing stops once the budget is spent and `truncated` says so. Content that cannot be
/// shown as text is replaced by an explicit note, never dropped silently or executed. A
/// server-reported error is an `Error` outcome: its text is untrusted and is not forwarded.
pub(super) fn outcome(result: &CallToolResult, max_bytes: usize) -> ToolOutcome {
    if result.is_error == Some(true) {
        return ToolOutcome::Error;
    }
    let mut budget = max_bytes.saturating_sub(RESERVE);
    let mut truncated = false;
    let mut content = Vec::new();
    for block in &result.content {
        let item = if let ContentBlock::Text(text) = block {
            json!({"type": "text", "text": clean(&text.text)})
        } else {
            json!({
                "type": kind(block),
                "note": "content of this type is not shown to the model",
            })
        };
        let cost = item.to_string().len() + 1;
        if cost <= budget {
            budget -= cost;
            content.push(item);
            continue;
        }
        truncated = true;
        if let ContentBlock::Text(text) = block {
            // Escaping can grow a character six-fold; cut first, then re-measure.
            let mut text = clean(&text.text);
            cut(&mut text, budget.saturating_sub(32) / 6);
            let item = json!({"type": "text", "text": text});
            let cost = item.to_string().len() + 1;
            if !text.is_empty() && cost <= budget {
                budget -= cost;
                content.push(item);
            }
        }
        break;
    }
    let structured = result.structured_content.as_ref().map(|value| {
        let value = clean_value(value);
        match serde_json::to_string(&value) {
            Ok(text) if text.len() <= budget => value,
            _ => {
                truncated = true;
                Value::String("structured content omitted: larger than the output limit".into())
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn size(outcome: &ToolOutcome) -> usize {
        match outcome {
            ToolOutcome::Success(value) => value.to_string().len(),
            other => panic!("expected success, got {other:?}"),
        }
    }

    const LIMIT: usize = 1024;

    #[test]
    fn many_unsupported_blocks_stay_within_the_limit() {
        let blocks = (0..20_000)
            .map(|_| ContentBlock::image("aGk=", "image/png"))
            .collect();
        let out = outcome(&CallToolResult::success(blocks), LIMIT);
        assert!(size(&out) <= LIMIT, "{}", size(&out));
        assert!(out_json(&out)["truncated"] == Value::Bool(true));
    }

    #[test]
    fn many_empty_text_blocks_stay_within_the_limit() {
        let blocks = (0..20_000).map(|_| ContentBlock::text("")).collect();
        let out = outcome(&CallToolResult::success(blocks), LIMIT);
        assert!(size(&out) <= LIMIT, "{}", size(&out));
    }

    #[test]
    fn escaped_text_is_budgeted_after_escaping() {
        let quotes = "\"".repeat(LIMIT);
        let out = outcome(
            &CallToolResult::success(vec![ContentBlock::text(quotes)]),
            LIMIT,
        );
        assert!(size(&out) <= LIMIT, "{}", size(&out));
    }

    #[test]
    fn structured_content_is_sanitized_and_bounded() {
        let value = json!({"k\u{1b}ey": ["a\u{1b}[31mred", {"n": "x\u{7}"}]});
        let ToolOutcome::Success(out) = outcome(&CallToolResult::structured(value), 4096) else {
            panic!("expected success")
        };
        assert_eq!(
            out["structured_content"],
            json!({"ky": ["ared", {"n": "x"}]})
        );
        let huge = json!({"k": "x".repeat(10_000)});
        let out = outcome(&CallToolResult::structured(huge), LIMIT);
        assert!(size(&out) <= LIMIT);
    }

    fn out_json(out: &ToolOutcome) -> Value {
        match out {
            ToolOutcome::Success(value) => value.clone(),
            _ => unreachable!(),
        }
    }
}
