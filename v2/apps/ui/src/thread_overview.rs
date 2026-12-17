//! A compact read-only catch-up, grouped by the conversations that own work.
use crate::{
    current_work::QuestionLinks,
    ledger_controller::LedgerState,
    task_center_client::{self, BrowserTaskCenter},
    task_center_controller::{use_pages, use_task_center},
    task_center_rows::{conversation_title, PageControls},
};
use dioxus::prelude::*;
use orkestr_v2_contracts::{
    ledger::{
        NeedsYouRequest, ProgressKind, ProgressMark, ThreadWorkState, Verification,
        RECENT_VERIFIED_WORK_MS,
    },
    task_center::{GoalThreadFilter, ThreadListQuery, ThreadSummary},
};
use orkestr_v2_ui::{
    ledger, message_time,
    route::{InputBookmark, Route, Tab},
    task_center::requires_owner,
};
use std::{cmp::Reverse, collections::HashSet};

#[component]
pub fn ThreadOverview() -> Element {
    // The existing revision watch is mounted only while this page is open.
    let updates = use_task_center();
    let ledger = use_context::<LedgerState>();
    let list = use_pages(
        |cursor| async move {
            task_center_client::threads(
                &BrowserTaskCenter,
                ThreadListQuery {
                    cursor,
                    limit: Some(100),
                    goals: Some(GoalThreadFilter::All),
                    ..Default::default()
                },
            )
            .await
        },
        |row| row.conversation.id.clone(),
    );
    let loaded = list.displayed.read();
    let snapshot = ledger.requests.snapshot.read();
    let now = (ledger.clock)();
    let questions = snapshot
        .as_ref()
        .filter(|_| ledger.requests.read_error.read().is_empty());
    let mut priority = Vec::new();
    let mut quiet = Vec::new();
    let mut seen = HashSet::new();
    for row in loaded.as_ref().into_iter().flat_map(|p| &p.page.rows) {
        let id = row.conversation.id.to_string();
        let question = questions.and_then(|list| first_required(list.items(&id), now));
        let update = CatchUpRow::new(
            id.clone(),
            conversation_title(&row.conversation).to_owned(),
            Some(row),
            question,
            now,
        );
        seen.insert(id);
        if update.has_question
            || update
                .outcome
                .as_ref()
                .is_some_and(|(at, _)| recent(*at, now))
        {
            priority.push(update);
        } else {
            quiet.push(update);
        }
    }
    // The Needs you snapshot can contain questions beyond the loaded thread page.
    for (id, items) in questions.into_iter().flat_map(ledger::NeedsYou::threads) {
        if let Some(question) = first_required(items, now).filter(|_| !seen.contains(id)) {
            priority.push(CatchUpRow::new(
                id.to_owned(),
                ledger::conversation_label(items, id),
                None,
                Some(question),
                now,
            ));
        }
    }
    priority.sort_by_key(|row| {
        (
            !row.has_question,
            Reverse(row.outcome.as_ref().map(|(at, _)| *at)),
        )
    });
    rsx! {
        section { class: "thread-overview", "aria-label": "Thread updates",
            header { class: "task-center-row-heading",
                h3 { "Catch up" }
                button { class: "task-center-more", r#type: "button", disabled: (list.loading)(),
                    onclick: move |_| { updates.retry.call(()); list.retry.call(()); }, "Refresh" }
            }
            if list.error.read().is_some() && loaded.is_some() {
                p { class: "ledger-error", "The last loaded updates may be out of date." }
            }
            if updates.error.read().is_some() {
                p { class: "ledger-error", "Live updates are unavailable. Refresh to check again." }
            }
            if questions.is_none() {
                p { class: "ledger-status",
                    if ledger.requests.read_error.read().is_empty() { "Loading current questions…" }
                    else { "Current questions are unavailable." }
                }
            }
            if snapshot.as_ref().is_some_and(|requests| requests.omitted() > 0) {
                p { class: "ledger-status ledger-omitted", "More requests are not included in this preview." }
            }
            if loaded.is_some() && priority.is_empty() && quiet.is_empty() && list.error.read().is_none()
                && questions.is_some_and(|requests| requests.omitted() == 0) {
                p { class: "ledger-status", role: "status",
                    if loaded.as_ref().is_some_and(|loaded| loaded.page.next_cursor.is_some() || loaded.page.truncated) {
                        "No updates in this preview. More threads are available."
                    } else { "Nothing new to show." }
                }
            }
            if !priority.is_empty() {
                ul { class: "thread-snapshots", "aria-label": "Priority updates",
                    for row in priority {
                        ThreadUpdate { key: "{row.id}", row, now }
                    }
                }
            }
            if !quiet.is_empty() {
                details { class: "thread-other",
                    summary { "Everything else" }
                    ul { class: "thread-snapshots",
                        for row in quiet {
                            ThreadUpdate { key: "{row.id}", row, now }
                        }
                    }
                }
            }
            if loaded.is_none() && (list.loading)() {
                p { role: "status", "Loading thread updates…" }
            }
            PageControls { has_more: loaded.as_ref().is_some_and(|p| p.page.next_cursor.is_some()),
                truncated: loaded.as_ref().is_some_and(|p| p.page.truncated),
                loading: list.loading, error: list.error, more: list.more, retry: list.retry,
                label: "Load more updates" }
            a { class: "task-center-diagnostics", href: Route::LedgerAlerts.hash(), "System alerts" }
        }
    }
}

fn first_required(items: &[NeedsYouRequest], now: i64) -> Option<&NeedsYouRequest> {
    items.iter().find(|item| requires_owner(item, now))
}

#[derive(Clone, PartialEq)]
struct CatchUpRow {
    id: String,
    title: String,
    has_question: bool,
    outcome: Option<(i64, String)>,
    next: Option<String>,
    original: Option<InputBookmark>,
}

impl CatchUpRow {
    fn new(
        id: String,
        title: String,
        row: Option<&ThreadSummary>,
        question: Option<&NeedsYouRequest>,
        now: i64,
    ) -> Self {
        let brief = row.and_then(|row| row.brief.as_ref());
        let work = row.and_then(|row| row.unassigned_work.as_ref());
        let next = [
            question.map(|item| item.request.after_answer.as_str()),
            brief.and_then(|brief| brief.next.as_deref()),
            work.map(|work| work.next_action.as_str()),
        ]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|next| !next.is_empty())
        .map(str::to_owned);
        Self {
            id,
            title,
            has_question: question.is_some(),
            outcome: row.and_then(|row| latest_outcome(row, now)),
            next,
            original: work.map(|work| InputBookmark {
                message: work.source_message_id,
                sequence: work.source_sequence,
            }),
        }
    }
}

pub(super) fn verified_outcome(row: &ThreadSummary) -> Option<&ProgressMark> {
    row.outcome_before_checkpoint
        .as_ref()
        .or(row.last_verified_progress.as_ref())
        .filter(|mark| {
            matches!(
                mark.progress_kind,
                ProgressKind::Deliverable | ProgressKind::BlockerResolution
            ) && matches!(
                mark.evidence.evidence.verification,
                Verification::Verified { .. }
            ) && !mark.summary.trim().is_empty()
        })
}

fn recent(at: i64, now: i64) -> bool {
    at > 0 && at <= now && now - at < RECENT_VERIFIED_WORK_MS
}

fn latest_outcome(row: &ThreadSummary, now: i64) -> Option<(i64, String)> {
    let completions = row
        .brief
        .iter()
        .flat_map(|brief| &brief.work)
        .filter(|work| work.state == ThreadWorkState::Verified)
        .filter_map(|work| {
            Some((
                work.expires_ms?.saturating_sub(RECENT_VERIFIED_WORK_MS),
                work.title.as_str(),
            ))
        });
    completions
        .chain(verified_outcome(row).map(|mark| (mark.occurred_ms, mark.summary.as_str())))
        .filter(|(at, text)| *at > 0 && *at <= now && !text.trim().is_empty())
        .max_by_key(|(at, _)| *at)
        .map(|(at, text)| (at, text.to_owned()))
}

#[component]
fn ThreadUpdate(row: CatchUpRow, now: i64) -> Element {
    rsx! {
        li { class: "thread-snapshot", "data-thread": "{row.id}",
            h4 { a { class: "thread-open", href: Route::Conversation {
                id: row.id.clone(), tab: Tab::Chat,
            }.hash(), "{row.title}" } }
            if row.has_question {
                QuestionLinks { conversation: row.id.clone() }
            } else if let Some((at, outcome)) = &row.outcome {
                p { class: "thread-development",
                    "{outcome} · "
                    time { class: "ledger-meta", title: message_time::full(*at),
                        "Verified {message_time::short(*at, now)}" }
                }
            }
            if let Some(next) = &row.next {
                p { class: "thread-next", title: "{next}", strong { "Planned next step · " } "{next}" }
            }
            if let Some(anchor) = row.original {
                a { class: "thread-source", href: Route::ConversationInput {
                    id: row.id.clone(), anchor,
                }.hash(), "Open original input" }
            }
        }
    }
}
