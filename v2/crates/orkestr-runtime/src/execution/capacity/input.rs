//! Preserve the complete user block on a quiet retry. A continuation after
//! side effects replaces every block, so it cannot replay original input.
use super::{continuation_note, retry_note, Blocker};
use serde_json::{json, Value};

pub(super) fn rewrite(
    input: &mut Value,
    from: &str,
    to: &str,
    stalled: bool,
    continuation: bool,
) -> Result<(), Blocker> {
    let items = input.as_array_mut().ok_or(Blocker::Protocol)?;
    if !matches!(items.len(), 1 | 2) {
        return Err(Blocker::Protocol);
    }
    if continuation {
        *items =
            vec![json!({"type":"text", "text":continuation_note(from, to), "text_elements":[]})];
        return Ok(());
    }
    let separate = items.len() == 2;
    let text = items[0].get_mut("text").ok_or(Blocker::Protocol)?;
    let original = text.as_str().ok_or(Blocker::Protocol)?;
    let note = retry_note(from, to, stalled);
    let next = if separate {
        // The separate observation reserved 1 KiB for this note. Its marker
        // stays first and the 32 KiB original input is unchanged in item 1.
        let next = format!("{original}\n\n{note}");
        if !original.starts_with("[Orkestr current work v1.") || next.len() > 8_192 {
            return Err(Blocker::Protocol);
        }
        next
    } else {
        format!("{note}\n\n{original}")
    };
    *text = json!(next);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input() -> Value {
        json!([
            {"type":"text", "text":"[Orkestr current work v1. Recorded state.]", "text_elements":[]},
            {"type":"text", "text":"x".repeat(32_768), "text_elements":[]},
        ])
    }

    #[test]
    fn quiet_retry_preserves_full_owner_input_and_context_marker() {
        let mut blocks = input();
        let owner = blocks[1].clone();
        rewrite(
            &mut blocks,
            "synthetic-primary",
            "synthetic-fallback",
            false,
            false,
        )
        .unwrap();
        assert_eq!(blocks[1], owner);
        let context = blocks[0]["text"].as_str().unwrap();
        assert!(context.starts_with("[Orkestr current work v1."));
        assert!(context.contains("Orkestr retry on synthetic-fallback"));
    }

    #[test]
    fn continuation_after_effects_replaces_every_original_block() {
        let mut blocks = input();
        rewrite(
            &mut blocks,
            "synthetic-primary",
            "synthetic-fallback",
            false,
            true,
        )
        .unwrap();
        assert_eq!(blocks.as_array().unwrap().len(), 1);
        assert_eq!(
            blocks[0]["text"],
            continuation_note("synthetic-primary", "synthetic-fallback")
        );
        assert!(!blocks.to_string().contains(&"x".repeat(100)));
    }
}
