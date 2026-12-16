//! A compact read-only catch-up, grouped by the conversations that own work.
use crate::{
    current_work::QuestionLinks,
    ledger_controller::LedgerState,
    task_center_client::{self, BrowserTaskCenter},
    task_center_controller::{use_pages, use_task_center},
    task_center_rows::{conversation_title, PageControls},
};
use dioxus::prelude::*;
use orkestr_v2_contracts::task_center::{GoalThreadFilter, ThreadListQuery, ThreadSummary};
use orkestr_v2_ui::{
    ledger,
    route::{InputBookmark, Route, Tab},
    task_center::requires_owner,
};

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
    let questions_current = ledger.requests.read_error.read().is_empty() && snapshot.is_some();
    let summaries_unavailable = loaded.as_ref().is_some_and(|loaded| {
        loaded.page.rows.iter().any(|row| {
            row.enrolled
                && row.excluded_reason.is_none()
                && row.brief.is_none()
                && row.unassigned_work.is_none()
        })
    });
    let required = |id: &str| {
        questions_current
            && snapshot.as_ref().is_some_and(|requests| {
                requests
                    .items(id)
                    .iter()
                    .any(|item| requires_owner(item, now))
            })
    };
    let mut rows: Vec<_> = loaded
        .as_ref()
        .into_iter()
        .flat_map(|loaded| &loaded.page.rows)
        .filter(|row| useful(row) || required(&row.conversation.id.to_string()))
        .collect();
    rows.sort_by_key(|row| !required(&row.conversation.id.to_string()));
    // A paged thread read must not hide a current question outside its page.
    let other_questions: Vec<_> = snapshot
        .as_ref()
        .into_iter()
        .flat_map(ledger::NeedsYou::threads)
        .filter(|(id, _)| {
            required(id)
                && !rows
                    .iter()
                    .any(|row| row.conversation.id.to_string() == *id)
        })
        .map(|(id, items)| (id.to_owned(), ledger::conversation_label(items, id)))
        .collect();
    rsx! {
        section { class: "thread-overview", "aria-label": "Thread updates",
            header { class: "task-center-row-heading",
                h3 { "Catch up" }
                button { class: "task-center-more", r#type: "button", disabled: (list.loading)(),
                    onclick: move |_| { updates.retry.call(()); list.retry.call(()); }, "Refresh" }
            }
            p { class: "ledger-meta", "Recent developments and next steps, with questions answered in their thread." }
            if list.error.read().is_some() && loaded.is_some() {
                p { class: "ledger-error", "The last loaded updates may be out of date." }
            }
            if updates.error.read().is_some() {
                p { class: "ledger-error", "Live updates are unavailable. Refresh to check again." }
            }
            if !questions_current {
                p { class: "ledger-status",
                    if ledger.requests.read_error.read().is_empty() { "Loading current questions…" }
                    else { "Current questions are unavailable." }
                }
            }
            if summaries_unavailable {
                p { class: "ledger-status", "Some thread summaries are unavailable." }
            }
            if snapshot.as_ref().is_some_and(|requests| requests.omitted() > 0) {
                p { class: "ledger-status ledger-omitted", "More requests are not included in this preview." }
            }
            if loaded.is_some() && rows.is_empty() && other_questions.is_empty() && list.error.read().is_none()
                && questions_current && !summaries_unavailable
                && snapshot.as_ref().is_some_and(|requests| requests.omitted() == 0) {
                p { class: "ledger-status", role: "status",
                    if loaded.as_ref().is_some_and(|loaded| loaded.page.next_cursor.is_some() || loaded.page.truncated) {
                        "No updates in this preview. More threads are available."
                    } else { "Nothing new to show." }
                }
            }
            ul { class: "thread-snapshots",
                for (id, title) in other_questions {
                    li { key: "{id}", class: "thread-snapshot", "data-thread": "{id}",
                        ThreadHeading { conversation: id.clone(), title }
                        p { class: "thread-next", "Waiting for your answer in the thread." }
                        QuestionLinks { conversation: id.clone() }
                    }
                }
                for row in rows {
                    ThreadUpdate { key: "{row.conversation.id}", row: row.clone() }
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

fn useful(row: &ThreadSummary) -> bool {
    row.unassigned_work.is_some()
        || row.brief.as_ref().is_some_and(|brief| {
            [&brief.result, &brief.reason, &brief.next]
                .into_iter()
                .any(|value| value.as_ref().is_some_and(|text| !text.trim().is_empty()))
        })
}

#[component]
fn ThreadHeading(conversation: String, title: String) -> Element {
    rsx! {
        header { class: "thread-update-heading",
            h4 { a { class: "thread-open", href: Route::Conversation {
                id: conversation.clone(), tab: Tab::Chat,
            }.hash(), "{title}" } }
            a { class: "thread-current-work", href: Route::Conversation {
                id: conversation, tab: Tab::CurrentWork,
            }.hash(), "Current work" }
        }
    }
}

#[component]
fn ThreadUpdate(row: ThreadSummary) -> Element {
    let now = (use_context::<LedgerState>().clock)();
    rsx! {
        li { class: "thread-snapshot", "data-thread": "{row.conversation.id}",
            ThreadHeading { conversation: row.conversation.id.to_string(), title: conversation_title(&row.conversation).to_owned() }
            if let Some(brief) = &row.brief {
                if let Some(result) = &brief.result {
                    p { class: "thread-development", "{result}" }
                    p { class: "ledger-meta",
                        if let Some(verified) = brief.verified_ms { "Verified {ledger::ago(now, verified)}" }
                        else { "Reported result; verification time unavailable." }
                    }
                } else if let Some(reason) = &brief.reason {
                    p { class: "thread-development", "{reason}" }
                }
                p { class: "thread-next", strong { "Planned next step · " }
                    {brief.next.as_deref().unwrap_or("No next step is recorded.")}
                }
                if let Some(check) = &brief.check {
                    p { class: "ledger-meta", "Planned review · {check}" }
                }
            } else if let Some(work) = &row.unassigned_work {
                p { class: "thread-development", "The thread has not recorded how it will handle this input." }
                p { class: "thread-next", strong { "Recorded next step · " } "{work.next_action}" }
            } else {
                p { class: "ledger-status", "Current work summary unavailable." }
            }
            if let Some(work) = &row.unassigned_work {
                a { class: "thread-source", href: Route::ConversationInput {
                    id: row.conversation.id.to_string(),
                    anchor: InputBookmark { message: work.source_message_id, sequence: work.source_sequence },
                }.hash(), "Open original input" }
            }
            QuestionLinks { conversation: row.conversation.id.to_string() }
        }
    }
}
