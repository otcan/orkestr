use crate::{
    ledger_card::NeedsYouCard,
    task_center_client::{self, BrowserTaskCenter},
    task_center_controller::{use_pages, TaskCenterAccess},
    task_center_goal_editor::GoalEditor,
    task_center_rows::{
        conversation_title, responsible_label, thread_route, Field, PageControls,
        RecordedConditions,
    },
    task_controller::{use_thread_tasks, Dialog, ThreadTaskState},
    task_dialogs::TaskDialogs,
    task_panel::{GoalOpenTasks, TaskReadError},
    transport,
};
use dioxus::prelude::*;
use orkestr_v2_contracts::{
    ledger::{
        AdvisoryCheck, GoalCompletionCheck, GoalCompletionFinding, GoalEvidence, GoalOwner,
        GoalReview, GoalStatus, LedgerActor, LedgerGoal, LedgerRequest, NeedsYouRequest,
        RecordedWait, RequestState,
    },
    task_center::{
        GoalThreadCounts, GoalThreadFilter, TaskCenterConversation, ThreadListQuery, ThreadSummary,
    },
    ConversationId,
};
use orkestr_v2_ui::ledger;

#[component]
pub fn AllGoals() -> Element {
    let mut filter = use_signal(GoalThreadFilter::default);
    let mut search = use_signal(String::new);
    let mut debounced = use_signal(String::new);
    let mut search_change = use_signal(|| 0u64);
    let mut facets = use_signal(|| None::<(String, GoalThreadCounts)>);
    let modes = [
        (GoalThreadFilter::All, "All threads"),
        (GoalThreadFilter::WithGoals, "With goals"),
        (GoalThreadFilter::DecisionNeeded, "Decision needed"),
        (GoalThreadFilter::NoGoalYet, "No goal yet"),
    ];
    let term = debounced();
    let counts = facets
        .read()
        .as_ref()
        .filter(|(search, _)| search == &term)
        .map(|(_, counts)| counts.clone());
    rsx! {
        section { class: "ledger-section task-center-results", "aria-label": "Goals",
            input { class: "task-center-goal-search", r#type: "search",
                "aria-label": "Search threads and goals", placeholder: "Search threads and goals",
                maxlength: 200, value: search(), oninput: move |event| {
                    let value = event.value();
                    search.set(value.clone());
                    search_change += 1;
                    let latest = *search_change.peek();
                    spawn(async move {
                        transport::sleep(250).await;
                        if *search_change.peek() == latest {
                            debounced.set(value.trim().chars().scan(0, |bytes, ch| {
                                *bytes += ch.len_utf8();
                                (*bytes <= 200).then_some(ch)
                            }).collect());
                        }
                    });
                }
            }
            div { class: "task-center-goal-filters", "aria-label": "Filter goal threads",
                for (value, label) in modes {
                    button { key: "{label}", class: "task-center-more", r#type: "button",
                        "aria-pressed": filter() == value, onclick: move |_| filter.set(value), "{label}"
                        if let Some(count) = counts.as_ref().map(|counts| goal_filter_count(counts, value)) {
                            " {count}"
                        }
                    }
                }
            }
            // Remount the paging hooks when the filters change. Dioxus
            // reconciles keys within a fragment of siblings.
            for (mode, term) in [(filter(), term)] {
                GoalResults { key: "{mode:?}-{term}", filter: mode, search: term,
                    oncounts: move |next: (String, GoalThreadCounts)| {
                        if facets.peek().as_ref() != Some(&next) { facets.set(Some(next)); }
                    },
                }
            }
        }
    }
}

fn goal_filter_count(counts: &GoalThreadCounts, filter: GoalThreadFilter) -> u64 {
    match filter {
        GoalThreadFilter::All => counts.all,
        GoalThreadFilter::WithGoals => counts.with_goals,
        GoalThreadFilter::DecisionNeeded => counts.decision_needed,
        GoalThreadFilter::NoGoalYet => counts.no_goal_yet,
    }
}

#[component]
fn GoalResults(
    filter: GoalThreadFilter,
    search: String,
    oncounts: EventHandler<(String, GoalThreadCounts)>,
) -> Element {
    let term = search.clone();
    let threads = use_pages(
        move |cursor| {
            let search = search.clone();
            async move {
                task_center_client::threads(
                    &BrowserTaskCenter,
                    ThreadListQuery {
                        cursor,
                        goals: Some(filter),
                        search: Some(search),
                        ..Default::default()
                    },
                )
                .await
            }
        },
        |row| row.conversation.id.clone(),
    );
    let count_term = term.clone();
    use_effect(move || {
        let displayed = threads.displayed.read();
        if let Some(counts) = displayed
            .as_ref()
            .and_then(|value| value.page.goal_counts.clone())
        {
            oncounts.call((count_term.clone(), counts));
        }
    });
    let displayed = threads.displayed.read();
    rsx! {
        if let Some(value) = displayed.as_ref() {
            if value.page.rows.is_empty() {
                if term.is_empty() && filter == GoalThreadFilter::WithGoals {
                    p { class: "ledger-status", "No goals yet" }
                    p { class: "ledger-meta", "Goals are opt-in per thread. See By thread to get started." }
                } else {
                    p { class: "ledger-status", "No matching threads" }
                }
            } else {
                p { class: "ledger-meta", role: "status",
                    if value.page.total == 1 { "1 thread" } else { "{value.page.total} threads" }
                }
                ul { class: "task-center-list",
                    for row in &value.page.rows {
                        GoalThreadCard { key: "{row.conversation.id}", row: row.clone() }
                    }
                }
            }
        } else if (threads.loading)() {
            p { class: "ledger-status", role: "status", "Loading goals…" }
        }
        PageControls {
            has_more: displayed.as_ref().is_some_and(|p| p.page.next_cursor.is_some()),
            truncated: displayed.as_ref().is_some_and(|p| p.page.truncated),
            loading: threads.loading, error: threads.error, more: threads.more, retry: threads.retry,
            label: "Load more threads",
        }
    }
}

#[component]
fn GoalThreadCard(row: ThreadSummary) -> Element {
    let total = row.goals.len();
    let name = conversation_title(&row.conversation);
    let conversation = row.conversation.id.to_string();
    let tasks = use_thread_tasks(conversation.clone(), None);
    rsx! {
        li { class: "task-center-goal-thread", "data-thread": "{row.conversation.id}",
            header { class: "task-center-row-heading",
                h3 { a { href: thread_route(&row.conversation).hash(), "{name}" } }
                span { class: "ledger-meta",
                    if total == 0 { "No goal yet" } else if total == 1 { "1 goal" } else { "{total} goals" }
                }
            }
            if row.enrolled {
                GoalEditor { conversation: row.conversation.id.clone(), total }
            }
            if total > 0 {
                ol { class: "task-center-list",
                    for goal in row.goals {
                        GoalItem { key: "{goal.id}", goal, total,
                            enrolled: row.enrolled, conversation: row.conversation.clone(), tasks }
                    }
                }
            } else if row.enrolled {
                p { class: "ledger-meta", "Set a goal to give this thread a long-term outcome." }
            } else {
                p { class: "ledger-meta", "Enroll this thread in Task Center to set a goal." }
            }
            TaskReadError { state: tasks }
            TaskDialogs { state: tasks, conversation, thread_name: name }
        }
    }
}

#[component]
fn GoalItem(
    goal: LedgerGoal,
    total: usize,
    enrolled: bool,
    conversation: TaskCenterConversation,
    tasks: ThreadTaskState,
) -> Element {
    let access = use_context::<TaskCenterAccess>();
    let snapshot = tasks.snapshot.read();
    let task_read_failed = tasks.read_error.read().is_some();
    let goal_tasks = snapshot
        .as_ref()
        .map(|snapshot| snapshot.for_goal(&goal.id.to_string()));
    let no_open_tasks =
        goal_tasks.is_some_and(|tasks| tasks.iter().all(|task| !task.status.is_open()));
    let has_decision = goal.pending_decision.as_ref().is_some_and(|request| {
        matches!(
            request.state,
            RequestState::Open | RequestState::ResponseReceived
        )
    });
    let disposition = if task_read_failed {
        Some("Linked work unknown")
    } else if no_open_tasks {
        no_open_work(&goal)
    } else {
        None
    };
    let mut dialog = tasks.dialog;
    let now = (access.ledger.clock)();
    let author = change_label(&goal, now);
    let completion = goal
        .completion_check
        .as_ref()
        .map(|check| completion_label(check, now));
    let editor = enrolled.then(|| goal.clone());
    let responsible = responsible_label(&goal.work_fields.responsible, Some(&conversation));
    let next_check = check_label(goal.work_fields.next_check);
    let state = goal.state;
    let verified = goal
        .last_verified_progress
        .map(|mark| format!("{} · {}", mark.summary, ledger::ago(now, mark.occurred_ms)));
    let next_step = match goal.recorded {
        Some(recorded) => recorded.next_step,
        None if has_decision => None,
        None => state.next_recommendation,
    };
    let has_details = (!has_decision && state.objective.is_some())
        || verified.is_some()
        || next_step.is_some()
        || disposition.is_some()
        || completion.is_some()
        || responsible.is_some()
        || next_check.is_some()
        || !state.blockers.is_empty()
        || matches!(&goal.work_fields.wait, RecordedWait::Conditions { .. });
    rsx! {
        li { class: "task-center-row", "data-goal": "{goal.id}",
            div { class: "task-center-row-heading",
                h4 { "{state.title}" }
                GoalChips { status: state.status, owner_authored: state.owner_authored }
            }
            if let Some(request) = goal.pending_decision.filter(|_| has_decision) {
                GoalDecisionCard { key: "{request.id}", request, inline: true,
                    review: GoalReview { goal_id: goal.id, current_objective: state.objective.clone() } }
            }
            if has_details {
                dl { class: "task-center-fields",
                    if !has_decision && state.objective.is_some() {
                        Field { label: "Current outcome", value: state.objective }
                    }
                    if verified.is_some() {
                        Field { label: "Verified progress", value: verified }
                    }
                    if next_step.is_some() {
                        Field { label: "Next step", value: next_step }
                    }
                    if let Some(disposition) = disposition {
                        Field { label: "Disposition", value: Some(disposition.into()) }
                    }
                    if completion.is_some() {
                        Field { label: "Last completion check", value: completion }
                    }
                    if responsible.is_some() {
                        Field { label: "Responsible", value: responsible }
                    }
                    if next_check.is_some() {
                        Field { label: "Next check", value: next_check }
                    }
                    RecordedConditions { wait: goal.work_fields.wait, conversation: conversation.clone() }
                    if !state.blockers.is_empty() {
                        div {
                            dt { "Blockers" }
                            dd { ul {
                                for (index, blocker) in state.blockers.iter().enumerate() {
                                    li { key: "{index}", "{blocker}" }
                                }
                            } }
                        }
                    }
                }
            }
            details { class: "task-center-row-evidence",
                summary { "Goal details" }
                if let Some(progress) = state.progress {
                    p { strong { "Reported progress " } "{progress}" }
                }
                small { class: "ledger-meta", "{author}" }
            }
            div { class: "task-center-row-heading",
                if let Some(goal) = editor {
                    GoalEditor { conversation: conversation.id, goal, total }
                }
            }
            div { "data-task-slot": "goal-open-tasks",
                if let Some(goal_tasks) = goal_tasks.filter(|_| !task_read_failed) {
                    GoalOpenTasks { tasks: goal_tasks.to_vec(),
                        onopen: move |task| dialog.set(Some(Dialog::for_task(&task))) }
                }
            }
        }
    }
}

fn no_open_work(goal: &LedgerGoal) -> Option<&'static str> {
    if goal.source_failure.is_some() || goal.state.status == GoalStatus::Unknown {
        return Some("Goal status unknown");
    }
    if goal.state.status == GoalStatus::Paused {
        return Some("Paused");
    }
    if goal.state.status != GoalStatus::Active {
        return None;
    }
    if matches!(goal.work_fields.wait, RecordedWait::Conditions { .. }) {
        return Some("Waiting on a recorded condition");
    }
    if matches!(goal.work_fields.next_check, AdvisoryCheck::Date { .. }) {
        return Some("Scheduled review");
    }
    Some("Needs next-task reconciliation")
}

fn completion_label(check: &GoalCompletionCheck, now: i64) -> String {
    let detail = match check.finding {
        GoalCompletionFinding::NoMatchingSuccessor => "Core found no matching next task.",
        GoalCompletionFinding::MultipleMatchingSuccessors => {
            "More than one next task matched. Core selected none."
        }
    };
    format!(
        "{} completed · {}. {detail}",
        check.task_short_ref,
        ledger::ago(now, check.checked_ms),
    )
}

pub(crate) fn change_label(goal: &LedgerGoal, now: i64) -> String {
    let by = if goal.last_actor == LedgerActor::Owner {
        "owner"
    } else {
        "thread"
    };
    let time = goal.updated_ms.or(goal.state.as_of_ms);
    match time {
        Some(ms) => format!("Updated by {by} · {}", ledger::ago(now, ms)),
        None => format!("Updated by {by}"),
    }
}

#[component]
pub(crate) fn GoalPriority(priority: usize) -> Element {
    rsx! {
        span { class: "task-center-chip", "data-priority": "{priority}",
            "aria-label": if priority == 1 { "Goal 1, main goal".to_owned() } else { format!("Goal {priority}") },
            "{priority}"
        }
    }
}

#[component]
pub fn GoalsBlock(
    conversation: ConversationId,
    goals: Vec<LedgerGoal>,
    enabled: bool,
    enrolled: bool,
) -> Element {
    if goals.is_empty() && !enabled && !enrolled {
        return rsx! {};
    }
    let total = goals.len();
    rsx! {
        section { class: "task-center-goals", "aria-label": "Goals",
            h4 { "Goals" }
            if goals.is_empty() {
                p { class: "ledger-meta", "No goals recorded." }
            }
            if enrolled {
                GoalEditor { conversation: conversation.clone(), total }
            }
            if !enabled {
                p { class: "ledger-meta", "Agent goal updates are off for this thread." }
            }
            for goal in goals {
                GoalPanel { key: "{goal.id}", goal, conversation: conversation.clone(), enrolled, total }
            }
        }
    }
}

#[component]
fn GoalPanel(
    goal: LedgerGoal,
    conversation: ConversationId,
    enrolled: bool,
    total: usize,
) -> Element {
    let access = use_context::<TaskCenterAccess>();
    let now = (access.ledger.clock)();
    let completion = goal
        .completion_check
        .as_ref()
        .map(|check| completion_label(check, now));
    let editor = enrolled.then(|| goal.clone());
    let state = goal.state;
    let review = GoalReview {
        goal_id: goal.id,
        current_objective: state.objective.clone(),
    };
    let responsible = responsible_label(&goal.work_fields.responsible, None);
    let reported_owner = if responsible.is_none() {
        match state.owner {
            GoalOwner::Owner => Some("Owner".to_owned()),
            GoalOwner::Agent => Some("Agent".to_owned()),
            GoalOwner::Coordinator => Some("Coordinator".to_owned()),
            GoalOwner::Unknown => None,
        }
    } else {
        None
    };
    let next_check = check_label(goal.work_fields.next_check);
    let verified = goal.last_verified_progress.map(|mark| mark.summary);
    let latest_decision = goal.latest_decision.as_ref().and_then(|request| {
        let status = match request.state {
            RequestState::Satisfied => "Approved",
            RequestState::Declined => "Declined",
            RequestState::Cancelled => "Cancelled",
            _ => return None,
        };
        Some(format!("{status} ({})", request.short_ref))
    });
    let known_at = state.as_of_ms.map(|ms| ledger::ago(now, ms));
    rsx! {
        details { class: "task-center-goal", "data-goal": "{goal.id}",
            summary {
                GoalPriority { priority: state.priority.unwrap_or(1) as usize }
                span { "{state.title}" }
                GoalChips { status: state.status, owner_authored: state.owner_authored,
                    decision: goal.pending_decision.clone() }
            }
            div { class: "task-center-goal-detail",
                dl { class: "task-center-fields",
                    Field { label: "Approved objective", value: state.objective }
                    Field { label: "Responsible party", value: responsible }
                    if reported_owner.is_some() {
                        Field { label: "Reported owner", value: reported_owner }
                    }
                    Field { label: "Next check", value: next_check }
                    Field { label: "Verified progress", value: verified }
                    if completion.is_some() {
                        Field { label: "Last completion check", value: completion }
                    }
                    Field { label: "As of", value: known_at }
                    if state.progress.is_some() {
                        Field { label: "Reported progress", value: state.progress }
                    }
                    if !state.blockers.is_empty() {
                        div {
                            dt { "Blockers" }
                            dd { ul {
                                for (index, blocker) in state.blockers.into_iter().enumerate() {
                                    li { key: "{index}", "{blocker}" }
                                }
                            } }
                        }
                    }
                    if goal.pending_decision.is_none() {
                        Field { label: "Proposed next move", value: state.next_recommendation }
                        if latest_decision.is_some() { Field { label: "Latest decision", value: latest_decision } }
                    }
                    if !state.evidence.is_empty() {
                        div {
                            dt { "Evidence" }
                            dd { ul {
                                for item in &state.evidence { li { "{evidence_label(item)}" } }
                            } }
                        }
                    }
                    if !state.linked_task_ids.is_empty() {
                        div {
                            dt { "Linked tasks" }
                            dd { ul {
                                for id in state.linked_task_ids { li { key: "{id}", "{id}" } }
                            } }
                        }
                    }
                }
                if let Some(goal) = editor {
                    GoalEditor { conversation, goal, total }
                }
                if let Some(request) = goal.pending_decision {
                    GoalDecisionCard { key: "{request.id}", request, review }
                }
            }
        }
    }
}

#[component]
pub(crate) fn GoalChips(
    status: GoalStatus,
    owner_authored: bool,
    #[props(default)] decision: Option<LedgerRequest>,
) -> Element {
    let (label, slug) = match status {
        GoalStatus::Active => ("Active", "active"),
        GoalStatus::Paused => ("Paused", "paused"),
        GoalStatus::Done => ("Done", "done"),
        GoalStatus::Failed => ("Failed", "failed"),
        GoalStatus::Unknown => ("Unknown", "unknown"),
    };
    rsx! {
        span { class: if status == GoalStatus::Unknown { "task-center-chip task-center-unknown" } else { "task-center-chip" },
            "data-state": slug, "{label}"
        }
        if owner_authored {
            span { class: "task-center-chip", "data-state": "owner-set", "Owner-set" }
        }
        if let Some(request) = decision {
            span { class: "task-center-chip", "data-state": "needs_you",
                "{request.short_ref} · "
                if !request.blocking { "Optional review · " }
                if request.question.trim().is_empty() { "Decision details unavailable" } else { "{request.question}" }
            }
        }
    }
}

#[component]
fn GoalDecisionCard(
    request: LedgerRequest,
    review: GoalReview,
    #[props(default)] inline: bool,
) -> Element {
    rsx! {
        ul { class: "ledger-cards", "data-state": inline.then_some("needs_you"),
            NeedsYouCard {
                key: "{request.id}",
                item: NeedsYouRequest {
                    request, conversation_title: None, task_short_ref: None, task_title: None,
                    goal_review: Some(review),
                    question_anchor: None,
                },
            }
        }
    }
}

fn evidence_label(item: &GoalEvidence) -> String {
    match item {
        GoalEvidence::Message { id } => format!("Message {id}"),
        GoalEvidence::Run { id } => format!("Run {id}"),
        GoalEvidence::PullRequest { reference } => reference.clone(),
    }
}

pub(super) fn check_label(check: AdvisoryCheck) -> Option<String> {
    match check {
        AdvisoryCheck::Unknown => None,
        AdvisoryCheck::NoCheckNeeded => Some("No check needed".into()),
        AdvisoryCheck::Date {
            date,
            timezone,
            note,
        } => {
            let when = format!("{date} ({timezone})");
            Some(match note {
                Some(note) => format!("{when} · {note}"),
                None => when,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn completion_check_label_names_the_source_task_and_distinguishes_the_findings() {
        let mut check: GoalCompletionCheck = serde_json::from_value(json!({
            "finding": "no_matching_successor",
            "task_id": "00000000-0000-4000-8000-000000000001",
            "task_short_ref": "T-7",
            "task_revision": 5,
            "completion_event_sequence": 24,
            "checked_ms": 1_000,
        }))
        .unwrap();
        let label = completion_label(&check, 121_000);
        assert!(label.starts_with("T-7 completed"));
        assert!(label.contains("2 min ago"));
        assert!(label.ends_with("Core found no matching next task."));
        check.finding = GoalCompletionFinding::MultipleMatchingSuccessors;
        assert!(completion_label(&check, 121_000)
            .ends_with("More than one next task matched. Core selected none."));
    }

    #[test]
    fn goal_without_open_work_explains_waits_reviews_and_missing_next_tasks() {
        let mut goal: LedgerGoal = serde_json::from_value(json!({
            "id": "00000000-0000-4000-8000-000000000001",
            "title": "Synthetic goal", "status": "active", "owner": "agent",
            "evidence": [], "blockers": [], "linked_task_ids": [],
            "revision": 1, "last_actor": "agent",
        }))
        .unwrap();
        assert_eq!(no_open_work(&goal), Some("Needs next-task reconciliation"));
        goal.work_fields.next_check = AdvisoryCheck::Date {
            date: "2026-12-14".into(),
            timezone: "Europe/Berlin".into(),
            note: None,
        };
        assert_eq!(no_open_work(&goal), Some("Scheduled review"));
        goal.work_fields.wait = RecordedWait::Conditions {
            conditions: vec![orkestr_v2_contracts::ledger::RecordedCondition {
                condition: "Buyer decision".into(),
                reason: "Confirm the result.".into(),
                actor: orkestr_v2_contracts::ledger::ResponsibleParty::External {
                    label: "Buyer".into(),
                },
                evidence_ids: vec![],
            }],
        };
        assert_eq!(no_open_work(&goal), Some("Waiting on a recorded condition"));
        goal.state.status = GoalStatus::Paused;
        assert_eq!(no_open_work(&goal), Some("Paused"));
        goal.state.status = GoalStatus::Unknown;
        assert_eq!(no_open_work(&goal), Some("Goal status unknown"));
    }
}
