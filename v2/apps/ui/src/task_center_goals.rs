use crate::{
    ledger_card::NeedsYouCard,
    task_center_client::{self, BrowserTaskCenter},
    task_center_controller::{use_pages, TaskCenterAccess},
    task_center_goal_editor::GoalEditor,
    task_center_rows::{conversation_title, thread_route, Field, PageControls},
    task_controller::{use_thread_tasks, Dialog, ThreadTaskState},
    task_dialogs::TaskDialogs,
    task_panel::{GoalOpenTasks, TaskReadError},
    transport,
};
use dioxus::prelude::*;
use orkestr_v2_contracts::{
    ledger::{
        AdvisoryCheck, GoalEvidence, GoalOwner, GoalStatus, LedgerActor, LedgerGoal, LedgerRequest,
        NeedsYouRequest, RequestState, ResponsibleParty,
    },
    task_center::{GoalThreadCounts, GoalThreadFilter, ThreadListQuery, ThreadSummary},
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
                    for (index, goal) in row.goals.into_iter().enumerate() {
                        GoalItem { key: "{goal.id}", goal, priority: index + 1, total,
                            enrolled: row.enrolled, conversation: row.conversation.id.clone(), tasks }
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
    priority: usize,
    total: usize,
    enrolled: bool,
    conversation: ConversationId,
    tasks: ThreadTaskState,
) -> Element {
    let access = use_context::<TaskCenterAccess>();
    let snapshot = tasks.snapshot.read();
    let mut dialog = tasks.dialog;
    let mut review = use_signal(|| false);
    let review_id = format!("goal-review-{}", goal.id);
    let author = change_label(&goal, (access.ledger.clock)());
    let editor = enrolled.then(|| goal.clone());
    let state = goal.state;
    let decision = goal
        .pending_decision
        .filter(|request| request.state == RequestState::Open);
    rsx! {
        li { class: "task-center-row", "data-goal": "{goal.id}",
            div { class: "task-center-row-heading",
                GoalPriority { priority }
                h4 { "{state.title}" }
                GoalChips { status: state.status, owner_authored: state.owner_authored, decision_needed: decision.is_some() }
            }
            dl { class: "task-center-fields",
                Field { label: "Done when", value: state.objective }
                Field { label: "Progress", value: state.progress }
                Field { label: "Next step", value: state.next_recommendation }
            }
            small { class: "ledger-meta", "{author}" }
            div { class: "task-center-row-heading",
                if let Some(goal) = editor {
                    GoalEditor { conversation, goal, total }
                }
                if decision.is_some() {
                    button { r#type: "button", class: "task-center-more", "aria-expanded": review(),
                        "aria-controls": "{review_id}", onclick: move |_| review.set(!review()), "Review" }
                }
            }
            div { "data-task-slot": "goal-open-tasks",
                if let Some(snapshot) = snapshot.as_ref() {
                    GoalOpenTasks { tasks: snapshot.for_goal(&goal.id.to_string()).to_vec(),
                        onopen: move |task| dialog.set(Some(Dialog::for_task(&task))) }
                }
            }
            if let Some(request) = decision {
                div { id: "{review_id}", hidden: !review(),
                    if review() { GoalDecisionCard { key: "{request.id}", request } }
                }
            }
        }
    }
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
    let editor = enrolled.then(|| goal.clone());
    let state = goal.state;
    let responsible = match goal.work_fields.responsible {
        ResponsibleParty::Unknown => None,
        ResponsibleParty::Owner => Some("Owner".into()),
        ResponsibleParty::Agent { conversation_id } => Some(format!("Agent in {conversation_id}")),
        ResponsibleParty::Thread { conversation_id } => Some(format!("Thread {conversation_id}")),
        ResponsibleParty::External { label } => Some(label),
    };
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
    let known_at = state
        .as_of_ms
        .map(|ms| ledger::ago((access.ledger.clock)(), ms));
    rsx! {
        details { class: "task-center-goal", "data-goal": "{goal.id}",
            summary {
                GoalPriority { priority: state.priority.unwrap_or(1) as usize }
                span { "{state.title}" }
                GoalChips { status: state.status, owner_authored: state.owner_authored, decision_needed: goal.pending_decision.is_some() }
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
                    GoalDecisionCard { key: "{request.id}", request }
                }
            }
        }
    }
}

#[component]
pub(crate) fn GoalChips(
    status: GoalStatus,
    owner_authored: bool,
    decision_needed: bool,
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
        if decision_needed {
            span { class: "task-center-chip", "data-state": "needs_you", "Decision needed" }
        }
    }
}

#[component]
fn GoalDecisionCard(request: LedgerRequest) -> Element {
    rsx! {
        ul { class: "ledger-cards",
            NeedsYouCard {
                key: "{request.id}",
                item: NeedsYouRequest { request, conversation_title: None, task_short_ref: None, task_title: None },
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
