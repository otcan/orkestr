use super::*;
use crate::execution::house_rules::deep_text;

#[test]
fn web_and_compatibility_inputs_share_the_policy_for_both_providers() {
    let context = context();
    let rules = rules();
    for raw in [
        "A direct question".to_owned(),
        "[Chat rules v0123456789ab: before answering, read /synthetic/rules.md (cat it) unless you already read this version in this session, and follow it.]\n\n[WhatsApp: synthetic]\n\nA direct question".to_owned(),
    ] {
        let decorated = deep_text(
            Some(&rules),
            &context.conversation_id.to_string(),
            &raw,
            true,
            false,
            false,
        );
        let input = render(&context, Role::Deep, &raw, decorated, Some(&rules));
        assert_policy_once(&input.text);
        assert!(input.text.ends_with(&raw));
        assert_eq!(input.codex()[0]["text"], input.claude());
    }
}

#[test]
fn compact_policy_preserves_tool_hints_before_falling_back_to_raw_input() {
    let context = context();
    let rules = rules();
    let decorate = |raw: &str| {
        deep_text(
            Some(&rules),
            &context.conversation_id.to_string(),
            raw,
            true,
            false,
            false,
        )
    };
    let (full, delivery) = with_text(&context, Role::Deep, "", decorate(""), Some(&rules));
    assert_eq!(delivery, Delivery::Snapshot);
    assert!(full.contains(thread_work::POLICY));

    // Choose a valid input for which full policy would require discarding
    // house rules, while compact policy preserves them and the same facts.
    let saving = (thread_work::POLICY.len() - thread_work::COMPACT.len()) / 2;
    let raw = "x".repeat(MAX_INPUT_BYTES - full.len() + saving);
    let (without_hints, _) = with_text(&context, Role::Deep, "", String::new(), Some(&rules));
    assert!(without_hints.len() + raw.len() <= MAX_INPUT_BYTES);
    let decorated = decorate(&raw);
    assert!(decorated.contains("reply_attach.py"));

    let (rendered, delivery) =
        with_text(&context, Role::Deep, &raw, decorated.clone(), Some(&rules));
    assert_eq!(delivery, Delivery::Snapshot);
    assert_policy_once(&rendered);
    assert!(rendered.contains(thread_work::COMPACT));
    assert!(rendered.ends_with(&decorated));
    assert!(rendered.len() <= MAX_INPUT_BYTES);
}
