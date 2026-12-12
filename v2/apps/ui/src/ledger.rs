//! Task Ledger page logic (ORK-889): wording, counts and command bodies.
//! The page is a view of `GET /api/v2/ledger` and sends only typed commands
//! to `POST /api/v2/ledger/commands`. Receipts never say work "started" or
//! "resumed": start is observed later, as a continuation in state `started`.
use orkestr_v2_contracts::ledger::{
    opening_question, ApprovalDecision, ContinuationHold, ContinuationState, DisplayState,
    LedgerCommand, LedgerCommandEnvelope, LedgerReceipt, LedgerRequest, LedgerTask, NeedsYouItem,
    NeedsYouRequest, NeedsYouSnapshot, QuestionAnchor, RequestDelivery, RequestKind,
    RequestRespond, RequestState, ResponseValidation, ResponseValue, TaskControlCommand,
    TaskControlOp, LEDGER_LINE_MAX, LEDGER_TEXT_MAX,
};
use serde_json::Value;
use std::collections::BTreeMap;

/// One snapshot for the global badge, chat badges and both request lists.
#[derive(Default)]
pub struct NeedsYou {
    threads: BTreeMap<String, Vec<NeedsYouRequest>>,
    counts: BTreeMap<String, u32>,
    total: u64,
    omitted: u64,
    optional_goal_reviews: u64,
    sequence: i64,
}

impl NeedsYou {
    pub fn from_snapshot(snapshot: NeedsYouSnapshot) -> Self {
        let mut threads: BTreeMap<_, Vec<_>> = BTreeMap::new();
        let mut shown = 0;
        for item in snapshot
            .items
            .into_iter()
            .filter(|i| i.request.state.is_unresolved())
        {
            shown += 1;
            threads
                .entry(item.request.conversation_id.to_string())
                .or_default()
                .push(item);
        }
        for items in threads.values_mut() {
            items.sort_by_key(|i| i.request.created_ms);
        }
        Self {
            threads,
            counts: snapshot.by_conversation,
            total: snapshot.total,
            omitted: snapshot.total.saturating_sub(shown),
            optional_goal_reviews: snapshot.optional_goal_reviews,
            sequence: snapshot.snapshot_sequence,
        }
    }

    pub fn sequence(&self) -> i64 {
        self.sequence
    }

    pub fn total(&self) -> u64 {
        self.total
    }

    pub fn count(&self, thread: &str) -> u32 {
        self.counts.get(thread).copied().unwrap_or_default()
    }

    pub fn omitted(&self) -> u64 {
        self.omitted
    }

    pub fn optional_goal_reviews(&self) -> u64 {
        self.optional_goal_reviews
    }

    pub fn items(&self, thread: &str) -> &[NeedsYouRequest] {
        self.threads.get(thread).map_or(&[], Vec::as_slice)
    }

    pub fn anchored_requests<'a>(
        &'a self,
        thread: &str,
        anchor: &'a QuestionAnchor,
        source_text: &'a str,
        now: i64,
    ) -> impl Iterator<Item = &'a NeedsYouRequest> + 'a {
        self.items(thread).iter().filter(move |item| {
            let request = &item.request;
            item.question_anchor.as_ref() == Some(anchor)
                && request.state == RequestState::Open
                && request.expires_ms.is_none_or(|expires| expires > now)
                && match (request.delivery, request.kind) {
                    (RequestDelivery::InReply, RequestKind::Approval | RequestKind::Review) => {
                        opening_question(source_text, &request.short_ref, &request.question)
                    }
                    (RequestDelivery::WebOnly, RequestKind::Information) => {
                        anchor.matches_historical_request(request, source_text)
                    }
                    _ => false,
                }
        })
    }

    pub fn threads(&self) -> Vec<(&str, &[NeedsYouRequest])> {
        let mut groups: Vec<_> = self
            .threads
            .iter()
            .map(|(id, items)| (id.as_str(), items.as_slice()))
            .collect();
        groups.sort_by_key(|(id, items)| (items[0].request.created_ms, *id));
        groups
    }
}

pub fn needs_you_hide_key(viewer: Option<&str>, thread: &str) -> String {
    let viewer = viewer.unwrap_or("viewer");
    format!("orkestr.v2.needsYouHidden.{viewer}.{thread}")
}

/// How long ago, in the owner's words: "just now", "5 min", "3 h", "2 d".
pub fn age_label(ms: i64) -> String {
    let minutes = ms.max(0) / 60_000;
    match minutes {
        0 => "just now".into(),
        1..=59 => format!("{minutes} min"),
        60..=1_439 => format!("{} h", minutes / 60),
        _ => format!("{} d", minutes / 1_440),
    }
}

/// "5 min ago" from two timestamps; "just now" stays as is.
pub fn ago(now_ms: i64, then_ms: i64) -> String {
    match age_label(now_ms - then_ms) {
        label if label == "just now" => label,
        label => format!("{label} ago"),
    }
}

pub fn state_label(state: DisplayState) -> &'static str {
    match state {
        DisplayState::NeedsYou => "Needs you",
        DisplayState::Working => "Working",
        DisplayState::Queued => "Queued",
        DisplayState::Waiting => "Waiting",
        DisplayState::Paused => "Paused",
        DisplayState::NeedsRecovery => "Needs recovery",
        DisplayState::Planned => "Planned",
        DisplayState::Completed => "Completed",
        DisplayState::Cancelled => "Cancelled",
    }
}

pub fn kind_label(kind: RequestKind) -> &'static str {
    match kind {
        RequestKind::Information => "Information",
        RequestKind::Choice => "Choice",
        RequestKind::Approval => "Approval",
        RequestKind::Review => "Review",
        RequestKind::Access => "Access",
        RequestKind::Direction => "Direction",
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// "3 requests across 2 tasks", with requests that belong to no task named.
pub fn needs_you_summary(items: &[NeedsYouItem], open_total: u32) -> String {
    let mut tasks: Vec<_> = items.iter().filter_map(|i| i.request.task_id).collect();
    tasks.sort_unstable();
    tasks.dedup();
    let loose = items.iter().filter(|i| i.request.task_id.is_none()).count();
    let requests = plural(items.len(), "request", "requests");
    let more = if open_total as usize > items.len() {
        format!(" ({open_total} open requests in all)")
    } else {
        String::new()
    };
    let text = match (tasks.len(), loose) {
        (0, _) => format!("{requests}, none tied to a task"),
        (t, 0) => format!("{requests} across {}", plural(t, "task", "tasks")),
        (t, l) => format!(
            "{requests} across {}, {l} not tied to a task",
            plural(t, "task", "tasks")
        ),
    };
    format!("{text}{more}")
}

/// "4 open tasks in 2 conversations"; `total` is the overview's count of
/// open tasks, `shown` the rows this page loaded.
pub fn tasks_summary(total: usize, shown: usize, conversations: usize) -> String {
    let places = plural(conversations, "conversation", "conversations");
    if total > shown {
        format!(
            "{}; {shown} shown in {places}",
            plural(total, "open task", "open tasks")
        )
    } else {
        format!("{} in {places}", plural(shown, "open task", "open tasks"))
    }
}

/// Tasks that are not closed, from the overview's per-state counts.
pub fn open_task_total(by_state: &[(DisplayState, u32)]) -> usize {
    by_state
        .iter()
        .filter(|(s, _)| !matches!(s, DisplayState::Completed | DisplayState::Cancelled))
        .map(|(_, n)| *n as usize)
        .sum()
}

/// "waiting 5 min"; never "waiting just now".
pub fn waiting_text(ms: i64) -> String {
    match age_label(ms).as_str() {
        "just now" => "waiting less than a minute".into(),
        label => format!("waiting {label}"),
    }
}

/// What the owner is told when a send failed. Only an unknown outcome may
/// have been recorded; sending the same answer again is then safe.
pub fn failure_text(label: &str, status: u16, message: &str) -> String {
    if outcome_unknown(status) {
        format!(
            "{label}: {message} It may or may not have been recorded. Sending exactly the same answer again is safe: it is recorded once. A different answer is a new submission."
        )
    } else if status == 409 {
        format!("{label}: {message} The page shows the current state.")
    } else {
        format!("{label}: {message}")
    }
}

/// "1 open request", "no open requests".
pub fn open_requests_text(n: u32) -> String {
    match n {
        0 => "no open requests".into(),
        n => plural(n as usize, "open request", "open requests"),
    }
}

pub fn empty_text(enrolled: u32) -> String {
    format!(
        "Nothing needs you right now. {} enrolled in the ledger.",
        plural(enrolled as usize, "conversation is", "conversations are")
    )
}

/// Tasks grouped by conversation, first appearance first.
pub fn group_by_conversation(tasks: &[LedgerTask]) -> Vec<(String, Vec<&LedgerTask>)> {
    let mut groups: Vec<(String, Vec<&LedgerTask>)> = Vec::new();
    for task in tasks {
        let id = task.conversation_id.to_string();
        match groups.iter_mut().find(|(g, _)| *g == id) {
            Some((_, rows)) => rows.push(task),
            None => groups.push((id, vec![task])),
        }
    }
    groups
}

/// A conversation's title from the Needs-you items, else a short id.
pub fn conversation_label(items: &[NeedsYouRequest], id: &str) -> String {
    items
        .iter()
        .find(|i| i.request.conversation_id.to_string() == id)
        .and_then(|i| i.conversation_title.clone())
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| format!("Conversation {}", id.chars().take(8).collect::<String>()))
}

fn hold_label(hold: ContinuationHold) -> &'static str {
    match hold {
        ContinuationHold::Paused => "the pause to end",
        ContinuationHold::SourceSuperseded => {
            "a retry: the chat's agent session changed (press Resume to retry)"
        }
        ContinuationHold::NoSourceRun => "a run to continue from",
        ContinuationHold::ConversationUnavailable => "the conversation to become available",
        ContinuationHold::NeedsOwnerSession => "your session",
        ContinuationHold::QueueFull => "room in the work queue (press Resume to retry)",
    }
}

/// What the owner is told after sending a response (spec 7.4).
pub fn receipt_text(receipt: &LedgerReceipt) -> String {
    let validation = receipt.response.as_ref().map(|r| r.validation);
    const DUPLICATE: &str = "Already recorded; nothing new was started.";
    if receipt.duplicate {
        return DUPLICATE.into();
    }
    match validation {
        Some(ResponseValidation::Conflict) => {
            "This request was already answered differently; your answer is kept but not applied."
                .into()
        }
        Some(ResponseValidation::Stale) => stale_text(receipt.note.as_deref()),
        Some(ResponseValidation::Rejected) => {
            "This answer was not accepted; the request is still open.".into()
        }
        Some(ResponseValidation::Pending) => "Received. I am checking it.".into(),
        Some(ResponseValidation::Accepted) => accepted_text(receipt),
        Some(ResponseValidation::Duplicate) => DUPLICATE.into(),
        None => other_text(receipt),
    }
}

fn stale_text(note: Option<&str>) -> String {
    let (why, current) = match note.unwrap_or("") {
        n if n.contains("request_revised") => {
            ("The request changed while you were answering.", true)
        }
        n if n.contains("action_changed") => (
            "The action to approve changed while you were answering.",
            true,
        ),
        n if n.contains("task_cancelled") => ("The task was cancelled.", false),
        n if n.contains("request_cancelled") => ("The request was cancelled.", false),
        _ => ("The request is no longer the one you answered.", true),
    };
    let tail = if current {
        " The current request is shown on this page."
    } else {
        ""
    };
    format!("{why} Your answer is kept but not applied.{tail}")
}

fn accepted_text(receipt: &LedgerReceipt) -> String {
    if !receipt.remaining_blockers.is_empty() {
        return format!(
            "Recorded. This still waits for {}.",
            receipt.remaining_blockers.join(", ")
        );
    }
    let independent_wait = match receipt.note.as_deref() {
        Some("waiting_on_dependency") => Some("an independent dependency"),
        Some("waiting_for_scheduled_check") => Some("a scheduled check"),
        Some("waiting_for_advisory_check") => Some("its recorded review date"),
        Some("waiting_on_recorded_condition") => Some("a recorded condition"),
        Some("waiting_on_goal_blocker") => Some("its goal's recorded blocker to be resolved"),
        Some("waiting_for_goal_recovery") => Some("its goal's recorded failure to be addressed"),
        Some("waiting_for_task_ledger_enrollment") => {
            return "The answer is saved. Task Ledger participation is off for this thread.".into()
        }
        Some("waiting_for_active_goal") => {
            return "The answer is saved. The task needs an active goal before work can continue."
                .into()
        }
        _ => None,
    };
    if let Some(wait) = independent_wait {
        return format!("The answer is saved. The task is still waiting for {wait}.");
    }
    match &receipt.continuation {
        Some(c) => match (c.state, c.hold) {
            (ContinuationState::Held, Some(ContinuationHold::Paused)) => {
                "The answer is saved. The task is paused.".into()
            }
            (ContinuationState::Held, Some(hold)) => format!(
                "The answer is saved. Execution is waiting for {}.",
                hold_label(hold)
            ),
            (ContinuationState::Held, None) => {
                "The answer is saved. Execution is waiting for a hold to clear.".into()
            }
            (ContinuationState::Carried, _) => "Recorded with your message.".into(),
            (ContinuationState::Pending | ContinuationState::Queued, _) => {
                "Recorded. The next step is queued.".into()
            }
            _ => "Recorded.".into(),
        },
        None => "Recorded.".into(),
    }
}

fn other_text(receipt: &LedgerReceipt) -> String {
    let state = receipt
        .task
        .as_ref()
        .map(|t| (t.lifecycle, t.control))
        .map(|(l, c)| {
            use orkestr_v2_contracts::ledger::{TaskControl, TaskLifecycle};
            if l == TaskLifecycle::Cancelled {
                " The task is cancelled."
            } else if c == TaskControl::Paused {
                " The task is paused."
            } else {
                " The task is not paused."
            }
        })
        .unwrap_or("");
    if receipt.applied {
        format!("Recorded.{state}")
    } else {
        "Nothing changed.".into()
    }
}

/// A text answer, or `None` when blank or longer than the ledger accepts.
pub fn text_response(text: &str) -> Option<ResponseValue> {
    let text = text.trim();
    (!text.is_empty() && text.len() <= LEDGER_TEXT_MAX)
        .then(|| ResponseValue::Text { text: text.into() })
}

fn note_of(note: &str) -> Option<String> {
    let note = note.trim();
    (!note.is_empty()).then(|| note.chars().take(LEDGER_LINE_MAX / 4).collect())
}

pub fn choice_response(option: &str, note: &str) -> ResponseValue {
    ResponseValue::Choice {
        option: option.into(),
        note: note_of(note),
    }
}

/// An approval carries the exact digest of the action shown on the card.
pub fn approval_response(
    request: &LedgerRequest,
    decision: ApprovalDecision,
    note: &str,
) -> Option<ResponseValue> {
    let action = request.action.as_ref()?;
    Some(ResponseValue::Approval {
        decision,
        action_digest: action.digest.clone(),
        note: note_of(note),
    })
}

/// `request.respond` against the revision the owner saw.
pub fn respond_command(
    request: &LedgerRequest,
    response: ResponseValue,
    source: Option<QuestionAnchor>,
) -> LedgerCommand {
    LedgerCommand::RequestRespond(RequestRespond {
        request_id: request.id,
        expected_request_revision: request.revision,
        response,
        source,
    })
}

/// `task.control` against the revision the owner saw.
pub fn control_command(task: &LedgerTask, operation: TaskControlOp) -> LedgerCommand {
    LedgerCommand::TaskControl(TaskControlCommand {
        task_id: task.id,
        expected_revision: Some(task.revision),
        operation,
        until_ms: None,
        reason: None,
        source_message_id: None,
    })
}

pub fn command_value(command: &LedgerCommand) -> Value {
    serde_json::to_value(command).unwrap_or(Value::Null)
}

/// The POST body: the command with its client `command_id`.
pub fn envelope(command_id: &str, command: LedgerCommand) -> Value {
    serde_json::to_value(LedgerCommandEnvelope {
        command_id: command_id.into(),
        command,
    })
    .unwrap_or(Value::Null)
}

/// A new submission gets `fresh`; a retry of the same command after a lost
/// reply keeps its id, so the server can recognise it as a duplicate.
pub fn reuse_or_new(previous: Option<&(Value, String)>, command: &Value, fresh: &str) -> String {
    match previous {
        Some((sent, id)) if sent == command => id.clone(),
        _ => format!("web-{fresh}"),
    }
}

/// Whether a failed send may have reached the server (retry reuses its id).
pub fn outcome_unknown(status: u16) -> bool {
    status == 0 || status >= 500
}

/// The control buttons a task offers: (operation, label).
pub fn control_options(task: &LedgerTask) -> Vec<(TaskControlOp, &'static str)> {
    use orkestr_v2_contracts::ledger::TaskControl;
    if task.lifecycle.is_closed() {
        return Vec::new();
    }
    let first = match task.control {
        TaskControl::Enabled => (TaskControlOp::Pause, "Pause"),
        TaskControl::Paused => (TaskControlOp::Resume, "Resume"),
    };
    vec![first, (TaskControlOp::Cancel, "Cancel task")]
}
