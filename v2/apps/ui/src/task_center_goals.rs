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
    task_panel::{task_check, GoalOpenTasks, TaskReadError, TaskRows},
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

mod continuous;
mod iteration_settings;
mod overview;
mod panel;
use overview::GoalItem;
use panel::GoalPanel;

#[component]
pub fn AllGoals() -> Element {
    let mut filter = use_signal(|| GoalThreadFilter::WithGoals);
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
                iteration_settings::IterationSettings { conversation: row.conversation.id.clone() }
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
pub(super) fn VerifiedEvidence(
    mark: orkestr_v2_contracts::ledger::ProgressMark,
    conversation: String,
) -> Element {
    use orkestr_v2_contracts::ledger::WorkEvidenceKind;
    use orkestr_v2_ui::route::{InputBookmark, Route};

    let evidence = mark.evidence.evidence;
    let message_href = match (evidence.kind, mark.message_sequence) {
        (WorkEvidenceKind::Message, Some(sequence)) if sequence > 0 => {
            uuid::Uuid::parse_str(&evidence.source_id)
                .ok()
                .map(|message| {
                    Route::ConversationInput {
                        id: conversation,
                        anchor: InputBookmark { message, sequence },
                    }
                    .hash()
                })
        }
        _ => None,
    };
    rsx! {
        div {
            dt { "Result evidence" }
            dd {
                if let Some(href) = message_href {
                    a { href, "Open source message" }
                } else if evidence.kind == WorkEvidenceKind::PullRequest
                    && evidence.source_id.starts_with("https://")
                {
                    a { href: "{evidence.source_id}", target: "_blank", rel: "noopener noreferrer", "Open pull request" }
                } else {
                    "{evidence.source_id}"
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
                    source: None,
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
mod tests;
