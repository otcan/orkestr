//! Find exact task-request records omitted from the bounded global preview.
//! This inspection never edits tasks or answers a question.
use crate::{
    ledger_controller::LedgerState,
    task_center_client::{self, BrowserTaskCenter},
    task_center_controller::use_pages,
    task_center_rows::PageControls,
};
use dioxus::prelude::*;
use orkestr_v2_contracts::ConversationId;
use orkestr_v2_ui::route::Route;
use std::collections::{BTreeMap, BTreeSet};

#[component]
pub fn ScopedRequestLinks(conversation: ConversationId, scoped_ids: Vec<String>) -> Element {
    let ledger = use_context::<LedgerState>();
    let target = conversation.clone();
    let list = use_pages(
        move |cursor| {
            let target = target.clone();
            async move { task_center_client::tasks(&BrowserTaskCenter, target, cursor).await }
        },
        |row| row.task_id,
    );
    let loaded = list.displayed.read();
    let snapshot = ledger.requests.snapshot.read();
    let mut known: BTreeSet<_> = scoped_ids.into_iter().collect();
    if ledger.requests.read_error.read().is_empty() {
        known.extend(
            snapshot
                .as_ref()
                .into_iter()
                .flat_map(|list| list.items(&conversation.to_string()))
                .map(|item| item.request.id.to_string()),
        );
    }
    let mut requests = BTreeMap::<String, String>::new();
    for row in loaded
        .as_ref()
        .into_iter()
        .flat_map(|loaded| &loaded.page.rows)
        .filter(|row| row.conversation.id == conversation)
    {
        for id in &row.request_ids {
            if !known.contains(&id.to_string()) {
                requests.entry(id.to_string()).or_insert_with(|| {
                    row.current_task
                        .clone()
                        .unwrap_or_else(|| "this thread".into())
                });
            }
        }
    }
    rsx! {
        section { class: "scoped-request-links", "aria-label": "Additional thread requests",
            if !requests.is_empty() {
                p { class: "ledger-meta", "These requests are outside the question preview. Open one to see its current details." }
                ul { class: "current-work-questions",
                    for (id, title) in requests {
                        li { key: "{id}",
                            a { class: "ledger-open-request", href: Route::ConversationRequest {
                                id: conversation.to_string(), request: id.clone(),
                            }.hash(), "Open request for {title}" }
                        }
                    }
                }
            }
            if list.error.read().is_some() && loaded.is_some() {
                p { class: "ledger-error", "Additional request links may be out of date." }
            }
            PageControls { has_more: loaded.as_ref().is_some_and(|loaded| loaded.page.next_cursor.is_some()),
                truncated: loaded.as_ref().is_some_and(|loaded| loaded.page.truncated),
                loading: list.loading, error: list.error, more: list.more, retry: list.retry,
                label: "Look for more requests" }
        }
    }
}
