//! Today and its on-demand Ledger pages.
use crate::{
    ledger_controller::{LedgerFeedback, LedgerState},
    task_center_client::{BrowserTaskCenter, TaskCenterRead},
    task_center_controller::{use_task_center, TaskCenterAccess},
    task_center_rows::conversation_title,
    thread_overview::verified_outcome,
};
use dioxus::prelude::*;
use orkestr_v2_contracts::{
    ledger::{WorkEvidenceKind, VERIFIED_OUTCOME_WINDOW_MS},
    task_center::{GoalThreadFilter, ThreadListQuery},
};
use orkestr_v2_ui::{
    ledger, message_time,
    route::{InputBookmark, Route, Tab},
    task_center::{requires_owner, TaskFilters},
};
use std::{cmp::Reverse, collections::BTreeMap};

#[component]
pub fn Ledger(route: Route) -> Element {
    let ledger = use_context::<LedgerState>();
    if route == Route::Ledger {
        return rsx! { Today {} };
    }
    let all = Route::LedgerAll(TaskFilters::default()).hash();
    rsx! {
        section { class: "ledger-page task-center",
            LedgerFeedback { thread: None }
            if route == Route::LedgerAlerts {
                a { href: all, "Back to All threads" }
                crate::operator_alerts_view::Alerts { now_ms: (ledger.clock)() }
            } else if let Route::LedgerAll(filters) = &route {
                a { href: Route::Ledger.hash(), "Back to Today" }
                if let Some(conversation) = &filters.conversation {
                    div { key: "current-work-{conversation}",
                        crate::current_work::CurrentWork { conversation: conversation.to_string() }
                    }
                } else {
                    crate::thread_overview::ThreadOverview {}
                }
            }
        }
    }
}

#[component]
fn Today() -> Element {
    use_task_center();
    let access = use_context::<TaskCenterAccess>();
    let ledger = access.ledger;
    let outcomes = use_resource(move || {
        let _ = (access.revision)();
        let session = access.session();
        let since = ledger
            .clock
            .peek()
            .saturating_sub(VERIFIED_OUTCOME_WINDOW_MS);
        async move {
            let result = read_outcomes(since).await;
            let checked_at = document::eval("return Date.now();")
                .join::<f64>()
                .await
                .unwrap_or_default() as i64;
            if !access.current(session) {
                return None;
            }
            result
                .map_err(|error| access.read_error(error))
                .ok()
                .map(|rows| (checked_at, rows))
        }
    });
    let outcomes = outcomes.read();
    let loaded = outcomes.as_ref().and_then(Option::as_ref);
    let now = (ledger.clock)().max(loaded.map_or(0, |(checked_at, _)| *checked_at));
    let snapshot = ledger.requests.snapshot.read();
    let questions = snapshot
        .as_ref()
        .filter(|_| ledger.requests.read_error.read().is_empty());
    let decisions: Vec<_> = questions
        .into_iter()
        .flat_map(ledger::NeedsYou::threads)
        .flat_map(|(id, items)| {
            let title = ledger::conversation_label(items, id);
            items
                .iter()
                .filter(move |item| requires_owner(item, now))
                .map(move |item| (id, title.clone(), &item.request))
        })
        .collect();
    let changed: Vec<_> = loaded
        .into_iter()
        .flat_map(|(_, rows)| rows)
        .filter(|row| in_window(row.at, now))
        .collect();
    rsx! {
        div { class: "ledger-page task-center ledger-today",
            section { "aria-labelledby": "today-needs-you",
                h3 { id: "today-needs-you", "Needs you" }
                if !decisions.is_empty() {
                    ul {
                        for (id, title, request) in decisions {
                            li { key: "{request.id}", "data-request": "{request.short_ref}",
                                a { href: Route::Conversation { id: id.into(), tab: Tab::Chat }.hash(), "{title}" }
                                " · {request.question} · "
                                a { class: "today-answer", href: Route::ConversationRequest {
                                    id: id.into(), request: request.id.to_string(),
                                }.hash(), "Answer" }
                            }
                        }
                    }
                } else if questions.is_some_and(|snapshot| snapshot.omitted() == 0) {
                    p { "Nothing needs you" }
                }
            }
            if !changed.is_empty() {
                section { "aria-labelledby": "today-changed",
                    h3 { id: "today-changed", "What changed" }
                    ul {
                        for row in changed {
                            li { key: "{row.id}",
                                a { href: Route::Conversation { id: row.id.clone(), tab: Tab::Chat }.hash(), "{row.title}" }
                                " · "
                                if let Some(anchor) = row.original {
                                    a { href: Route::ConversationInput { id: row.id.clone(), anchor }.hash(),
                                        title: "Open original input", "{row.summary}" }
                                } else {
                                    "{row.summary}"
                                }
                                " · "
                                time { title: message_time::full(row.at), "{message_time::short(row.at, now)}" }
                            }
                        }
                    }
                }
            }
            a { class: "today-all", href: Route::LedgerAll(TaskFilters::default()).hash(), "All threads" }
        }
    }
}

struct Outcome {
    id: String,
    title: String,
    summary: String,
    at: i64,
    original: Option<InputBookmark>,
}

fn in_window(at: i64, now: i64) -> bool {
    at > 0 && at <= now && now - at < VERIFIED_OUTCOME_WINDOW_MS
}

async fn read_outcomes(since: i64) -> Result<Vec<Outcome>, crate::transport::Failure> {
    let mut outcomes = BTreeMap::new();
    let mut cursor = None;
    loop {
        let page = BrowserTaskCenter
            .threads(ThreadListQuery {
                cursor,
                limit: Some(100),
                goals: Some(GoalThreadFilter::All),
                ..Default::default()
            })
            .await?;
        for row in page.rows {
            let Some(mark) = verified_outcome(&row).filter(|mark| mark.occurred_ms > since) else {
                continue;
            };
            let evidence = &mark.evidence.evidence;
            let original = mark
                .message_sequence
                .filter(|_| evidence.kind == WorkEvidenceKind::Message)
                .zip(evidence.source_id.parse().ok())
                .map(|(sequence, message)| InputBookmark { message, sequence });
            let id = row.conversation.id.to_string();
            outcomes.insert(
                id.clone(),
                Outcome {
                    id,
                    title: conversation_title(&row.conversation).into(),
                    summary: mark.summary.trim().into(),
                    at: mark.occurred_ms,
                    original,
                },
            );
        }
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    let mut outcomes: Vec<_> = outcomes.into_values().collect();
    outcomes.sort_by_key(|row| Reverse(row.at));
    Ok(outcomes)
}
