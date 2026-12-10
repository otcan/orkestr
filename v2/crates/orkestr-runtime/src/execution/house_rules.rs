//! House rules for a Deep turn that came without chat rules (ORK-794).
//!
//! Chat rules reach a conversation only through its WhatsApp binding: the
//! adapter starts each intake with a `[Chat rules v...: read <file>]` line. A
//! conversation created in the web app has no binding, so its Deep turns never
//! learned how to hand the owner a file and answered with links to host paths
//! that nobody can open. A Deep turn without that line now starts with this
//! note: no links to host paths, and this conversation's reply attachment
//! command (`v2/tools/reply_attach.py`). The note also names the scoped timer
//! tool so web conversations can discover supported schedules and check access.
//! A turn that carries chat rules is
//! unchanged (its rules file has its own section), and so are Fast and Worker
//! turns and read-only parallel Deep slots. The note is added only while the
//! whole turn still fits the providers' 32 KiB input bound; a turn too large
//! for it is sent without it.
//!
//! ORK-804: the note (and a new chat's generated files section) also names
//! this conversation's local folder command (`v2/tools/local_files.py`): run
//! it in the agent's own shell, never through Root. Since ORK-810 a write
//! applies on its own while the folder is connected (no "Allow write", no
//! ten-minute wait, no asking before many files). A Deep
//! turn of a WhatsApp-bound conversation that was typed in the web app gets
//! the chat rules line from Core (`store-sqlite` `fast_rules::earlier_line`),
//! so it reads the chat's rules like a WhatsApp-typed turn.
//!
//! ORK-887: the task ledger note is separate. A configured ledger tool alone
//! reaches no conversation. Only a Deep turn of a conversation that Core finds
//! enrolled in the ledger, in the dispatch transaction, gets the note, with or
//! without chat rules. A new chat's generated rules never carry it, so
//! unenrolling removes it from the next turn.
use std::sync::OnceLock;

/// Largest turn input both provider brokers accept (bytes).
pub const PROVIDER_INPUT_MAX: usize = 32_768;
/// The adapter's chat rules line (`v2/compat/v1_runtime/instructions.py`).
const CHAT_RULES: &str = "[Chat rules v";
/// A read-only parallel Deep slot (`parallel_deep_turns::SLOT_NOTE`): it
/// defers every action to the main turn, so it gets no attach command.
const READ_ONLY_SLOT: &str = "[Parallel read-only turn.";

/// The installed reply attachment tool and how it reaches this server. The
/// server validates these (plain absolute paths, a loopback URL) before it
/// sets them; they go into a shell command the agent runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeepHouseRules {
    pub reply_attach_tool: String,
    pub agent_timer_tool: String,
    pub v2_url: String,
    /// The agent's view of the grant directory.
    pub grant_dir: String,
    /// The installed local folder tool (ORK-804). Its grant,
    /// `<grant_dir>/<conversation>.local-files.grant`, sits beside the agent
    /// grant. `None` leaves the local folder bullets out.
    pub local_files_tool: Option<String>,
    /// The installed task ledger tool (`v2/tools/ledger.py`, ORK-887). It
    /// uses the agent grant. It reaches only Deep turns of conversations
    /// enrolled in the ledger at dispatch ([`deep_text`]), with or without
    /// chat rules, and never the file rules of a new chat. `None` (the
    /// default) leaves the ledger note out everywhere.
    pub ledger_tool: Option<String>,
}

static CONFIGURED: OnceLock<DeepHouseRules> = OnceLock::new();

/// Trusted startup only; later calls are ignored. Without it Deep turns are
/// sent unchanged.
pub fn set(rules: DeepHouseRules) {
    let _ = CONFIGURED.set(rules);
}

pub(crate) fn configured() -> Option<&'static DeepHouseRules> {
    CONFIGURED.get()
}

/// The file rules of one conversation, as a bullet list. The Deep note wraps
/// them; a new chat's generated rules file carries them as a section.
pub fn files_rules(rules: &DeepHouseRules, conversation: &str) -> String {
    let DeepHouseRules {
        reply_attach_tool,
        agent_timer_tool: _,
        v2_url,
        grant_dir,
        local_files_tool,
        // Never here: only an enrolled conversation's Deep turn learns it.
        ledger_tool: _,
    } = rules;
    let local_files = local_files_tool
        .as_deref()
        .map(|tool| local_files_rules(tool, v2_url, grant_dir, conversation))
        .unwrap_or_default();
    format!(
        "- Never answer with a Markdown link, a sandbox: link or a path to a file on this host: the owner can open none of them, in the web app or on WhatsApp.
- To give the owner a file, put it inside your working directory and attach it yourself during this turn (never through a Root request, sudo or another user: the grant works only for you):
  ORKESTR_V2_AGENT_TIMER_GRANT_DIR={grant_dir} PYTHONDONTWRITEBYTECODE=1 python3 -I -S -B {reply_attach_tool} --v2-url {v2_url} --conversation {conversation} --workspace \"$PWD\" attach \"<file>\"
  End your reply with the [orkestr-attachment ...] lines it prints, unchanged, each on its own line, and name the files in your text without their paths.
- If it refuses, tell the owner its code in one line. Do not retry in a loop and do not file a repair or Root request.{local_files}"
    )
}

/// The task ledger note (ORK-887) of a Deep turn of an enrolled
/// conversation; None without a configured tool.
fn ledger_note(rules: &DeepHouseRules, conversation: &str) -> Option<String> {
    let tool = rules.ledger_tool.as_deref()?;
    Some(format!(
        "[Task ledger for this turn (conversation {conversation} is enrolled): durable tasks of this conversation and the questions the owner must answer. Read its rules once in a turn before using it:
  ORKESTR_V2_AGENT_TIMER_GRANT_DIR={grant_dir} PYTHONDONTWRITEBYTECODE=1 python3 -I -S -B {tool} --v2-url {v2_url} --conversation {conversation} instructions
  A request you open reaches the owner only through your reply: put its R-n reference and the question in your reply. Never record an answer or approval the owner did not give.
  An input that starts with [Automatic continuation by the system, not an owner message] is not the owner's: it has only this chat's standing timer authority and approves nothing. Third-party sends or outreach, money, production changes, credentials and deletions still need an owner approval request for the exact action.]",
        grant_dir = rules.grant_dir,
        v2_url = rules.v2_url,
    ))
}

/// The local folder bullets (ORK-804, ORK-810), appended to the file rules.
/// The same text is the section `v2/tools/local_files_rules_update.py`
/// writes into existing chat rules files.
fn local_files_rules(tool: &str, v2_url: &str, grant_dir: &str, conversation: &str) -> String {
    format!(
        "
- Files on the owner's computer: only the ones he asks about, in the folder he connected for this conversation in the Orkestr web app (\"Connect folder\", Chrome or Edge). Run the local folder tool yourself in your own shell during this turn, never through a Root request, host.exec, sudo or another user (its grant works only for you):
  ORKESTR_V2_LOCAL_FILES_GRANT_DIR={grant_dir} PYTHONDONTWRITEBYTECODE=1 python3 -I -S -B {tool} --v2-url {v2_url} --conversation {conversation} <list [\"<dir>\"] | read \"<path>\" | hash \"<path>\" ... | package \"<path>\" ... | write \"<path>\" --from-file <file>>
  Paths are relative to his folder. While his folder is connected a write applies on its own, with no approval step, and he sees it in his Folder activity; at most 1 MiB per file, and several writes are applied in order. Keep the command running and read its output until it ends. A write is done only when the tool printed \"Wrote\"; anything else (`expired`, `permission_denied`, ...) means nothing was written. Exit 5 means no folder is connected: ask him to open this conversation in Chrome on his computer and press \"Connect folder\"."
    )
}

fn note(rules: &DeepHouseRules, conversation: &str) -> String {
    format!(
        "[House rules for this turn (conversation {conversation}):
{files}
- For reminders or recurring checks in this conversation, read the timer tool's instructions before judging which schedules are supported:
  ORKESTR_V2_AGENT_TIMER_GRANT_DIR={grant_dir} PYTHONDONTWRITEBYTECODE=1 python3 -I -S -B {timer_tool} --v2-url {v2_url} --conversation {conversation} instructions
  Use `list` in place of `instructions` to check timer access. Treat a refusal as scoped to this conversation or operation. If the requested schedule is unsupported, explain the limit and ask before choosing another schedule. Report a timer as set only after the tool confirms it.]",
        files = files_rules(rules, conversation),
        grant_dir = rules.grant_dir,
        timer_tool = rules.agent_timer_tool,
        v2_url = rules.v2_url,
    )
}

/// Whether the turn already carries the adapter's chat rules line: first, or
/// after the handoff context, parallel or grouping notes Core puts before it.
fn carries_chat_rules(text: &str) -> bool {
    text.starts_with(CHAT_RULES) || text.contains(&format!("\n{CHAT_RULES}"))
}

const GOAL_NOTE: &str = "
  Goals are enabled. Keep the BIG-PICTURE goal for the coming months with goal-update. Goal 1 is the main outcome this thread exists to achieve. Give it a clear done condition, record where it stands today as progress, and put the current concrete milestone in next step. Before your final reply, use snapshot and record changed facts. Use goal-event for a verified run or tool outcome and goal-propose only to change the objective. Goal decisions appear in the web Task Center.";

/// The Deep turn text. A conversation enrolled in the task ledger at dispatch
/// (`ledger_enrolled`, read by Core in the dispatch transaction; false on any
/// doubt) gets the ledger note, with or without chat rules, when a ledger tool
/// is configured. A turn without chat rules then gets the house note before
/// it. Each note is added only while the whole turn still fits the provider
/// bound (the ledger note first). A read-only parallel slot is unchanged.
pub(crate) fn deep_text(
    rules: Option<&DeepHouseRules>,
    conversation: &str,
    text: &str,
    ledger_enrolled: bool,
    goals_enabled: bool,
) -> String {
    let Some(rules) = rules else {
        return text.to_owned();
    };
    if text.starts_with(READ_ONLY_SLOT) {
        return text.to_owned();
    }
    let ledger = ledger_enrolled
        .then(|| ledger_note(rules, conversation))
        .flatten()
        .map(|mut ledger| {
            if goals_enabled
                && ledger.len() + GOAL_NOTE.len() + 2 + text.len() <= PROVIDER_INPUT_MAX
            {
                ledger.insert_str(ledger.len() - 1, GOAL_NOTE);
            }
            ledger
        });
    let house = (!carries_chat_rules(text)).then(|| note(rules, conversation));
    let mut out = text.to_owned();
    for prefix in [ledger, house].into_iter().flatten() {
        if prefix.len() + 2 + out.len() <= PROVIDER_INPUT_MAX {
            out = format!("{prefix}\n\n{out}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONVERSATION: &str = "00000000-0000-4000-8000-00000000000a";

    fn rules() -> DeepHouseRules {
        DeepHouseRules {
            reply_attach_tool: "/opt/synthetic/reply_attach.py".into(),
            agent_timer_tool: "/opt/synthetic/agent_timer.py".into(),
            v2_url: "http://127.0.0.1:19822".into(),
            grant_dir: "/srv/synthetic/agent-grants".into(),
            local_files_tool: Some("/opt/synthetic/local_files.py".into()),
            ledger_tool: None,
        }
    }

    fn with_ledger() -> DeepHouseRules {
        DeepHouseRules {
            ledger_tool: Some("/opt/synthetic/ledger.py".into()),
            ..rules()
        }
    }

    const CHAT_RULES_LINE: &str =
        "[Chat rules v0123456789ab: before answering, read /srv/rules/chat-x.md \
(cat it) unless you already read this version in this session, and follow it.]";

    fn assert_ledger_note(note: &str) {
        assert!(note.starts_with(&format!(
            "[Task ledger for this turn (conversation {CONVERSATION} is enrolled)"
        )));
        assert!(note.ends_with(']'));
        assert!(note.contains(&format!(
            "ORKESTR_V2_AGENT_TIMER_GRANT_DIR=/srv/synthetic/agent-grants PYTHONDONTWRITEBYTECODE=1 \
python3 -I -S -B /opt/synthetic/ledger.py --v2-url http://127.0.0.1:19822 \
--conversation {CONVERSATION} instructions"
        )));
        assert!(note.contains("put its R-n reference and the question in your reply"));
        assert!(note.contains("Never record an answer or approval the owner did not give"));
        // ORK-896: a system-continued turn learns it has no owner authority.
        assert!(note.contains(
            "[Automatic continuation by the system, not an owner message] is not the owner's"
        ));
        assert!(note.contains("still need an owner approval request for the exact action"));
    }

    #[test]
    fn a_system_continued_turn_gets_the_guardrail_only_in_the_ledger_note() {
        // ORK-896: the guardrail rides on the enrolled per-turn note, never on
        // the house note or a new chat's generated files section.
        let input = "[Automatic continuation by the system, not an owner message] T-1";
        let text = deep_text(Some(&with_ledger()), CONVERSATION, input, true, false);
        let parts: Vec<&str> = text.splitn(3, "\n\n").collect();
        assert!(
            !parts[0].contains("Automatic continuation"),
            "not in the house note"
        );
        assert_ledger_note(parts[1]);
        assert_eq!(parts[2], input);
        let section = files_rules(&with_ledger(), CONVERSATION);
        assert!(!section.contains("Automatic continuation"));
        let unenrolled = deep_text(Some(&with_ledger()), CONVERSATION, input, false, false);
        assert!(!unenrolled.contains("not the owner's"));
    }

    #[test]
    fn an_enrolled_turn_gets_the_ledger_note_with_or_without_chat_rules() {
        // Without chat rules: house note, then the ledger note, then the input.
        let text = deep_text(Some(&with_ledger()), CONVERSATION, "hello", true, false);
        let parts: Vec<&str> = text.splitn(3, "\n\n").collect();
        assert!(parts[0].starts_with("[House rules for this turn"));
        assert!(!parts[0].contains("ledger.py"), "not in the house note");
        assert_ledger_note(parts[1]);
        assert_eq!(parts[2], "hello");
        // With chat rules: only the ledger note before the unchanged turn.
        let input = format!("{CHAT_RULES_LINE}\n\n[WhatsApp: synthetic]\n\nhello");
        let text = deep_text(Some(&with_ledger()), CONVERSATION, &input, true, false);
        let (note, rest) = text.split_once("\n\n").unwrap();
        assert_ledger_note(note);
        assert_eq!(rest, input);
    }

    #[test]
    fn the_ledger_note_needs_enrollment_and_a_configured_tool() {
        let input = format!("{CHAT_RULES_LINE}\n\nhello");
        for (rules, enrolled) in [(with_ledger(), false), (rules(), true), (rules(), false)] {
            for text in ["hello", input.as_str()] {
                let turn = deep_text(Some(&rules), CONVERSATION, text, enrolled, false);
                assert!(!turn.contains("Task ledger"), "{enrolled} {text}");
                assert!(!turn.contains("ledger.py"), "{enrolled} {text}");
            }
        }
        // A read-only parallel slot defers actions to the main turn.
        let slot = "[Parallel read-only turn. Another Deep turn is running.]\n\nhello";
        assert_eq!(
            deep_text(Some(&with_ledger()), CONVERSATION, slot, true, false),
            slot
        );
        // A new chat's generated files section never carries it.
        let section = files_rules(&with_ledger(), CONVERSATION);
        assert!(!section.contains("Task ledger") && !section.contains("ledger.py"));
    }

    #[test]
    fn only_enrolled_opted_in_deep_turns_get_the_goal_note() {
        let rules = with_ledger();
        for (enrolled, enabled) in [(true, true), (true, false), (false, true), (false, false)] {
            let text = deep_text(Some(&rules), CONVERSATION, "hello", enrolled, enabled);
            assert_eq!(text.contains("Goals are enabled."), enrolled && enabled);
        }
        let parallel = "[Parallel read-only turn. Another Deep turn is running.]\n\nhello";
        assert_eq!(
            deep_text(Some(&rules), CONVERSATION, parallel, true, true),
            parallel
        );
    }

    #[test]
    fn the_goal_note_is_inside_the_ledger_note_before_the_turn() {
        let rules = with_ledger();
        let input = format!("{CHAT_RULES_LINE}\n\nhello");
        let ledger = ledger_note(&rules, CONVERSATION).unwrap();
        let prefix = ledger.strip_suffix(']').unwrap();
        let turn = deep_text(Some(&rules), CONVERSATION, &input, true, true);
        assert_eq!(turn, format!("{prefix}{GOAL_NOTE}]\n\n{input}"));
        let (note, _) = turn.split_once("\n\n").unwrap();
        for instruction in [
            "BIG-PICTURE goal for the coming months with goal-update",
            "main outcome this thread exists to achieve",
            "clear done condition",
            "record where it stands today as progress",
            "current concrete milestone in next step",
            "Before your final reply, use snapshot and record changed facts",
            "goal-event for a verified run or tool outcome",
            "goal-propose only to change the objective",
            "Goal decisions appear in the web Task Center",
        ] {
            assert!(note.contains(instruction), "{instruction}: {note}");
        }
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
        let fitted = deep_text(Some(&rules), CONVERSATION, &turn, true, true);
        assert!(fitted.contains(GOAL_NOTE));
        assert_eq!(fitted.len(), PROVIDER_INPUT_MAX);
        let turn = format!("{turn}x");
        assert_eq!(
            deep_text(Some(&rules), CONVERSATION, &turn, true, true),
            format!("{ledger}\n\n{turn}")
        );
    }

    #[test]
    fn the_ledger_note_never_pushes_a_turn_over_the_provider_bound() {
        let input = format!("{CHAT_RULES_LINE}\n\n");
        let note =
            deep_text(Some(&with_ledger()), CONVERSATION, &input, true, false).len() - input.len();
        let fits = format!(
            "{input}{}",
            "x".repeat(PROVIDER_INPUT_MAX - note - input.len())
        );
        let noted = deep_text(Some(&with_ledger()), CONVERSATION, &fits, true, false);
        assert_eq!(noted.len(), PROVIDER_INPUT_MAX);
        let full = format!("{fits}x");
        assert_eq!(
            deep_text(Some(&with_ledger()), CONVERSATION, &full, true, false),
            full
        );
    }

    #[test]
    fn a_fresh_web_turn_can_find_the_scoped_timer_tool() {
        let input = "Check the weather every minute and post here when it changes.";
        let text = deep_text(Some(&rules()), CONVERSATION, input, false, false);
        let (note, rest) = text.split_once("\n\n").unwrap();
        assert_eq!(rest, input);
        assert!(note.contains(&format!(
            "ORKESTR_V2_AGENT_TIMER_GRANT_DIR=/srv/synthetic/agent-grants \
PYTHONDONTWRITEBYTECODE=1 python3 -I -S -B /opt/synthetic/agent_timer.py \
--v2-url http://127.0.0.1:19822 --conversation {CONVERSATION} instructions"
        )));
        assert!(note.contains("Use `list` in place of `instructions` to check timer access"));
        assert!(note.contains("Report a timer as set only after the tool confirms it"));
        assert!(!files_rules(&rules(), CONVERSATION).contains("agent_timer.py"));
    }

    #[test]
    fn a_turn_without_chat_rules_learns_the_attach_command_and_no_host_links() {
        let text = deep_text(
            Some(&rules()),
            CONVERSATION,
            "zip the report for me",
            false,
            false,
        );
        let (note, rest) = text.split_once("\n\n").unwrap();
        assert_eq!(rest, "zip the report for me", "the input follows unchanged");
        assert!(note.starts_with("[House rules for this turn (conversation "));
        assert!(note.ends_with(']'));
        assert!(note.contains("Never answer with a Markdown link, a sandbox: link or a path"));
        assert!(note.contains(&format!(
            "ORKESTR_V2_AGENT_TIMER_GRANT_DIR=/srv/synthetic/agent-grants PYTHONDONTWRITEBYTECODE=1 \
python3 -I -S -B /opt/synthetic/reply_attach.py --v2-url http://127.0.0.1:19822 \
--conversation {CONVERSATION} --workspace \"$PWD\" attach \"<file>\""
        )));
        assert!(note.contains("[orkestr-attachment ...] lines it prints, unchanged"));
        assert!(note.contains("never through a Root request, sudo or another user"));
        assert!(!note.contains("--grant-file"), "never the root path");
    }

    #[test]
    fn a_turn_without_chat_rules_learns_the_local_folder_command() {
        // ORK-804: the agent found the tool by listing /usr/local/libexec and
        // ran it through Root host.exec. ORK-810: writes apply on their own.
        let text = deep_text(
            Some(&rules()),
            CONVERSATION,
            "update docs/plan.md",
            false,
            false,
        );
        let (note, rest) = text.split_once("\n\n").unwrap();
        assert_eq!(rest, "update docs/plan.md");
        assert!(note.contains(&format!(
            "ORKESTR_V2_LOCAL_FILES_GRANT_DIR=/srv/synthetic/agent-grants PYTHONDONTWRITEBYTECODE=1 \
python3 -I -S -B /opt/synthetic/local_files.py --v2-url http://127.0.0.1:19822 \
--conversation {CONVERSATION} <list"
        )));
        assert!(note.contains("write \"<path>\" --from-file <file>>"));
        assert!(note.contains("Run the local folder tool yourself in your own shell"));
        assert!(note.contains("never through a Root request, host.exec, sudo or another user"));
        assert!(note.contains("a write applies on its own, with no approval step"));
        assert!(note.contains("Keep the command running and read its output until it ends"));
        assert!(note.contains("A write is done only when the tool printed \"Wrote\""));
        for gone in [
            "--timeout 600",
            "Allow write",
            "ask him before writing",
            "Each file is one Allow",
        ] {
            assert!(!note.contains(gone), "no approval wording left: {gone}");
        }
        assert!(note.contains("press \"Connect folder\"."));
        assert!(
            !note.contains("--grant-file"),
            "the grant dir, never a host grant path"
        );
        // Without a configured tool the note keeps only the attachment rules.
        let plain = DeepHouseRules {
            local_files_tool: None,
            ..rules()
        };
        let text = deep_text(Some(&plain), CONVERSATION, "hello", false, false);
        assert!(text.contains("reply_attach.py"));
        assert!(!text.contains("local_files") && !text.contains("Connect folder"));
        // A new chat's generated files section carries the same bullets.
        let section = files_rules(&rules(), CONVERSATION);
        assert!(section.contains("/opt/synthetic/local_files.py --v2-url"));
        assert!(section.starts_with("- Never answer with a Markdown link"));
    }

    #[test]
    fn a_turn_with_chat_rules_or_without_configuration_is_unchanged() {
        let line = "[Chat rules v0123456789ab: before answering, read /srv/rules/chat-x.md \
(cat it) unless you already read this version in this session, and follow it.]";
        for text in [
            format!("{line}\n\n[WhatsApp: synthetic]\n\nhello"),
            // Core puts handoff context or grouping notes before the line.
            format!("Historical context carried by Fast.\n\nCurrent input:\n{line}\n\nhello"),
            // A read-only parallel slot defers actions to the main turn.
            "[Parallel read-only turn. Another Deep turn is running.]\n\nhello".to_owned(),
        ] {
            assert_eq!(
                deep_text(Some(&rules()), CONVERSATION, &text, false, false),
                text
            );
        }
        assert_eq!(
            deep_text(None, CONVERSATION, "hello", false, false),
            "hello"
        );
    }

    #[test]
    fn the_note_never_pushes_a_turn_over_the_provider_bound() {
        let note = deep_text(Some(&rules()), CONVERSATION, "", false, false).len();
        let fits = "x".repeat(PROVIDER_INPUT_MAX - note);
        let noted = deep_text(Some(&rules()), CONVERSATION, &fits, false, false);
        assert_eq!(noted.len(), PROVIDER_INPUT_MAX);
        assert!(noted.ends_with(&fits));
        let full = "x".repeat(PROVIDER_INPUT_MAX - note + 1);
        assert_eq!(
            deep_text(Some(&rules()), CONVERSATION, &full, false, false),
            full
        );
        assert!(note < 3072, "a small fraction of the bound: {note}");
    }
}
