//! Only a closed managed-context pair gets an extra frame allowance. Removing
//! its observation must reconstruct a frame within the original 64 KiB gate.
//! This checks bytes, never authority, and keeps all other frame bounds intact.
use serde_json::Value;

const LEGACY_MAX: usize = 65_536;
const CONTEXT_MAX: usize = orkestr_v2_contracts::ledger::AGENT_WORK_CONTEXT_FRAME_MAX;

/// A custom operator/process bound remains exact. Only the standard legacy
/// bound receives the validated observation allowance.
pub(crate) fn frame_fits_with_limit(bytes: &[u8], limit: usize) -> bool {
    bytes.len() <= limit || (limit == LEGACY_MAX && frame_fits(bytes))
}

fn payload(value: &mut Value) -> Option<(&mut Value, bool)> {
    let method = value.get("method").and_then(Value::as_str);
    let expected = match method {
        Some("CommitExecution") => Some(false),
        Some("SteerExecution") => Some(true),
        Some("turn/start" | "turn/steer") | None => None,
        Some(_) => return None,
    };
    let native = if let Some(steer) = expected {
        let native = value.pointer_mut("/params/frame")?;
        if steer {
            if native.get("method").and_then(Value::as_str) != Some("turn/steer") {
                return None;
            }
        } else if native.get("method").and_then(Value::as_str) != Some("turn/start")
            && native.get("type").and_then(Value::as_str) != Some("user")
        {
            return None;
        }
        native
    } else {
        value
    };
    if matches!(
        native.get("method").and_then(Value::as_str),
        Some("turn/start" | "turn/steer")
    ) {
        return Some((native.pointer_mut("/params/input")?, true));
    }
    if native.get("type").and_then(Value::as_str) == Some("user")
        && native.pointer("/message/role").and_then(Value::as_str) == Some("user")
    {
        return Some((native.pointer_mut("/message/content")?, false));
    }
    None
}

pub(crate) fn frame_fits(bytes: &[u8]) -> bool {
    if bytes.len() <= LEGACY_MAX {
        return true;
    }
    if bytes.len() > CONTEXT_MAX {
        return false;
    }
    let Ok(mut legacy) = serde_json::from_slice::<Value>(bytes) else {
        return false;
    };
    let Some((content, codex)) = payload(&mut legacy) else {
        return false;
    };
    let Some(items) = content.as_array() else {
        return false;
    };
    if super::broker_frames::work_context::pair(items, codex).is_err() {
        return false;
    }
    let owner = items[1].clone();
    *content = if codex {
        Value::Array(vec![owner])
    } else {
        owner["text"].clone()
    };
    serde_json::to_vec(&legacy).is_ok_and(|bytes| bytes.len() <= LEGACY_MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn frame(codex: bool, input: &str, context: Option<&str>) -> Value {
        let native = if codex {
            let item = |text| json!({"type":"text", "text":text, "text_elements":[]});
            let input = match context {
                Some(note) => vec![item(note), item(input)],
                None => vec![item(input)],
            };
            json!({"id":4,"method":"turn/start","params":{
                "threadId":"11111111-1111-4111-8111-111111111111",
                "clientUserMessageId":"22222222-2222-4222-8222-222222222222","input":input}})
        } else {
            let content = match context {
                Some(note) => json!([{"type":"text","text":note},{"type":"text","text":input}]),
                None => json!(input),
            };
            json!({"type":"user","uuid":"22222222-2222-4222-8222-222222222222",
                "session_id":"11111111-1111-4111-8111-111111111111",
                "parent_tool_use_id":null,"message":{"role":"user","content":content}})
        };
        json!({"id":2,"method":"CommitExecution","params":{
            "owned_handle":"h".repeat(64),"frame":native}})
    }

    #[test]
    fn previously_valid_near_limit_input_survives_its_context_envelope() {
        let raw = format!("{}{}", "\"".repeat(32_218), "x".repeat(550));
        let note = format!(
            "[Orkestr current work v1. Observation.]{}",
            "x".repeat(7_000)
        );
        for codex in [false, true] {
            let legacy = frame(codex, &raw, None).to_string();
            assert!(legacy.len() <= LEGACY_MAX);
            let current = frame(codex, &raw, Some(&note)).to_string();
            assert!(current.len() > LEGACY_MAX);
            assert!(frame_fits(current.as_bytes()));
            assert!(frame_fits_with_limit(current.as_bytes(), LEGACY_MAX));
            assert!(!frame_fits_with_limit(current.as_bytes(), LEGACY_MAX - 1));
            let mut denied = frame(codex, &raw, Some(&note));
            denied["method"] = json!("BrokerMetadata");
            assert!(!frame_fits(denied.to_string().as_bytes()));
        }
    }

    #[test]
    fn context_never_widens_legacy_body_or_absolute_frame_budget() {
        let note = "[Orkestr current work v1. Observation.]";
        for codex in [false, true] {
            let input = "\"".repeat(32_768);
            assert!(!frame_fits(
                frame(codex, &input, None).to_string().as_bytes()
            ));
            assert!(!frame_fits(
                frame(codex, &input, Some(note)).to_string().as_bytes()
            ));
        }
        assert!(!frame_fits(&vec![b' '; CONTEXT_MAX + 1]));
    }
}
