//! A closed native text-block pair: bounded Core observation, exact user input.
//! The surrounding consumed capability and lineage still issue all authority.
use super::Error;
use serde_json::Value;

fn text(value: &Value, codex: bool) -> Result<&str, Error> {
    let item = value.as_object().ok_or(Error::InvalidFrame)?;
    if item.len() != if codex { 3 } else { 2 }
        || item.get("type").and_then(Value::as_str) != Some("text")
        || (codex
            && item
                .get("text_elements")
                .and_then(Value::as_array)
                .is_none_or(|items| !items.is_empty()))
    {
        return Err(Error::InvalidFrame);
    }
    item.get("text")
        .and_then(Value::as_str)
        .ok_or(Error::InvalidFrame)
}

pub(in crate::containment) fn pair(items: &[Value], codex: bool) -> Result<(), Error> {
    if items.len() != 2 {
        return Err(Error::InvalidFrame);
    }
    let context = text(&items[0], codex)?;
    let input = text(&items[1], codex)?;
    if !context.starts_with("[Orkestr current work v1.")
        || context.len() > 8_192
        || context.contains('\0')
        || input.is_empty()
        // Core already bounds owner input. The consumed body can also carry
        // preexisting slot/history notes; its reconstructed legacy frame is
        // separately limited to 64 KiB by input_budget.
        || input.len() > 65_536
        || input.contains('\0')
    {
        return Err(Error::InvalidFrame);
    }
    Ok(())
}

pub(super) fn codex_input(items: &[Value]) -> Result<(), Error> {
    if let [item] = items {
        // Preserve the established single-input shape and validation.
        text(item, true).map(|_| ())
    } else {
        pair(items, true)
    }
}

pub(super) fn claude_content(content: &Value) -> Result<(), Error> {
    if let Some(text) = content.as_str() {
        if text.is_empty() || text.len() > 32_768 {
            return Err(Error::InvalidFrame);
        }
        return Ok(());
    }
    pair(content.as_array().ok_or(Error::InvalidFrame)?, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn maximum_owner_input_and_context_have_independent_closed_budgets() {
        for codex in [false, true] {
            let mut blocks = json!([
                {"type":"text", "text":"[Orkestr current work v1. Scoped observation.]"},
                {"type":"text", "text":"x".repeat(32_768)},
            ]);
            if codex {
                for block in blocks.as_array_mut().unwrap() {
                    block["text_elements"] = json!([]);
                }
            }
            assert!(pair(blocks.as_array().unwrap(), codex).is_ok());
            for index in [0, 1] {
                let mut bad = blocks.clone();
                bad[index]["text"] = json!("x".repeat(if index == 0 { 8_193 } else { 65_537 }));
                assert!(pair(bad.as_array().unwrap(), codex).is_err());
            }
            let mut bad = blocks.clone();
            bad[0]["role"] = json!("system");
            assert!(pair(bad.as_array().unwrap(), codex).is_err());
            blocks.as_array_mut().unwrap().reverse();
            assert!(pair(blocks.as_array().unwrap(), codex).is_err());
        }
    }

    #[test]
    fn full_fast_input_with_role_note_uses_both_native_validators() {
        let context = format!(
            "[Orkestr current work v1. Read-only observation.]\n{}",
            crate::execution::FAST_TURN_NOTE
        );
        let mut blocks = json!([
            {"type":"text", "text":context},
            {"type":"text", "text":"x".repeat(32_768)},
        ]);
        assert!(claude_content(&blocks).is_ok());
        for block in blocks.as_array_mut().unwrap() {
            block["text_elements"] = json!([]);
        }
        assert!(codex_input(blocks.as_array().unwrap()).is_ok());
    }
}
