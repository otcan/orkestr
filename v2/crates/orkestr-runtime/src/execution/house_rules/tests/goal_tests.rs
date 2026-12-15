use super::*;

#[test]
fn only_enrolled_opted_in_deep_turns_get_the_goal_note() {
    let rules = with_ledger();
    for (enrolled, enabled) in [(true, true), (true, false), (false, true), (false, false)] {
        let text = deep_text(
            Some(&rules),
            CONVERSATION,
            "hello",
            enrolled,
            enabled,
            false,
        );
        assert_eq!(text.contains("Goals are enabled."), enrolled && enabled);
    }
    let parallel = "[Parallel read-only turn. Another Deep turn is running.]\n\nhello";
    assert_eq!(
        deep_text(Some(&rules), CONVERSATION, parallel, true, true, false),
        parallel
    );
}

#[test]
fn the_goal_note_is_inside_the_ledger_note_before_the_turn() {
    let rules = with_ledger();
    let input = format!("{CHAT_RULES_LINE}\n\nhello");
    let ledger = ledger_note(&rules, CONVERSATION).unwrap();
    let prefix = ledger.strip_suffix(']').unwrap();
    let turn = deep_text(Some(&rules), CONVERSATION, &input, true, true, false);
    assert_eq!(turn, format!("{prefix}{GOAL_NOTE}]\n\n{input}"));
    let (note, _) = turn.split_once("\n\n").unwrap();
    for instruction in [
        "BIG-PICTURE outcome this thread exists to achieve over the coming months",
        "not a near-term milestone or fix",
        "Its title names the outcome",
        "The owner sets the done condition",
        "progress is where it stands today",
        "next step is the current milestone",
        "update the existing Goal 1",
        "goal-event for a verified run or tool outcome",
        "goal-propose only to propose an objective change",
        "Goal decisions appear in the web Task Center",
        "For continuous work, report the outcome or what the task is waiting for",
    ] {
        assert!(note.contains(instruction), "{instruction}: {note}");
    }
}

#[test]
fn goal_change_notice_stays_with_ledger_instructions_on_system_turns() {
    let rules = with_ledger();
    let marker = "[Automatic continuation by the system, not an owner message]";
    let input = format!("{marker} T-1\n\n{CHAT_RULES_LINE}");
    let notice = orkestr_v2_contracts::ledger::GOAL_CHANGE_NOTE;
    let turn = deep_text(Some(&rules), CONVERSATION, &input, true, true, true);
    let (instructions, received) = turn.split_once("\n\n").unwrap();
    assert_eq!(received, input);
    assert!(instructions.ends_with(&format!("{GOAL_NOTE}\n  {notice}]")));
    let off = deep_text(Some(&rules), CONVERSATION, &input, true, false, true);
    assert!(!off.contains(notice));
}

#[test]
fn the_goal_note_respects_the_provider_bound() {
    let rules = with_ledger();
    let ledger = ledger_note(&rules, CONVERSATION).unwrap();
    let input = format!("{CHAT_RULES_LINE}\n\n");
    let turn = format!(
        "{input}{}",
        "x".repeat(PROVIDER_INPUT_MAX - ledger.len() - GOAL_NOTE.len() - 2 - input.len())
    );
    let fitted = deep_text(Some(&rules), CONVERSATION, &turn, true, true, false);
    assert!(fitted.contains(GOAL_NOTE));
    assert_eq!(fitted.len(), PROVIDER_INPUT_MAX);
    let turn = format!("{turn}x");
    assert_eq!(
        deep_text(Some(&rules), CONVERSATION, &turn, true, true, false),
        format!("{ledger}\n\n{turn}")
    );
}
