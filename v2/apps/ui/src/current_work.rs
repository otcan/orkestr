//! The thread's existing projection, read only when the owner opens it.
use crate::{
    ledger_controller::LedgerState, task_center_client, task_center_controller::TaskCenterAccess,
};
use dioxus::prelude::*;
use orkestr_v2_contracts::ledger::{
    GoalPage, GoalReview, NeedsYouRequest, RequestState, ThreadBrief,
};
use orkestr_v2_ui::{
    ledger,
    route::{Route, Tab},
    task_center::requires_owner,
};

#[component]
pub fn CurrentWork(conversation: String) -> Element {
    let access = use_context::<TaskCenterAccess>();
    let mut refresh = use_signal(|| 0_u64);
    let mut revision = access.revision;
    let page = use_resource(use_reactive((&conversation,), move |(conversation,)| {
        let _ = refresh();
        let path = format!("/api/v2/task-center/goals?conversation={conversation}");
        let session = access.session();
        async move {
            let result = task_center_client::get::<GoalPage>(&path).await;
            if !access.current(session) {
                return Err("Sign in again to view current work.".to_owned());
            }
            result.map_err(|error| {
                access
                    .read_error(error)
                    .unwrap_or_else(|| "Sign in again to view current work.".into())
            })
        }
    }));
    let read = page.read();
    let scoped: Vec<_> = read
        .as_ref()
        .and_then(|result| result.as_ref().ok())
        .into_iter()
        .flat_map(|page| &page.goals)
        .filter_map(|goal| {
            Some(NeedsYouRequest {
                request: goal.pending_decision.clone()?,
                task_title: None,
                task_short_ref: None,
                conversation_title: None,
                source: None,
                question_anchor: None,
                goal_review: Some(GoalReview {
                    goal_id: goal.id,
                    current_objective: goal.state.objective.clone(),
                }),
            })
        })
        .collect();
    let scoped_ids = scoped
        .iter()
        .map(|item| item.request.id.to_string())
        .collect::<Vec<_>>();
    rsx! {
        section { class: "current-work", "aria-label": "Current work",
            header { class: "task-center-row-heading",
                h3 { "Current work" }
                button { r#type: "button", disabled: read.is_none(), onclick: move |_| { refresh += 1; revision += 1; }, "Refresh" }
            }
            match read.as_ref() {
                None => rsx! { p { role: "status", "Loading current work…" } },
                Some(Err(message)) => rsx! { p { class: "ledger-error", role: "alert", "{message}" } },
                Some(Ok(page)) => rsx! {
                    if let Some(brief) = &page.brief {
                        BriefContent { brief: brief.clone() }
                    } else {
                        p { class: "ledger-status", "No current work summary is available yet." }
                    }
                },
            }
            QuestionLinks { conversation: conversation.clone(), required_only: false, scoped }
            if let Some(id) = orkestr_v2_ui::task_center::conversation_id(&conversation) {
                crate::scoped_request_links::ScopedRequestLinks { conversation: id, scoped_ids }
            }
            nav { class: "current-work-links", "aria-label": "Thread details",
                a { href: Route::Conversation { id: conversation.clone(), tab: Tab::Chat }.hash(), "Open conversation" }
                a { href: Route::Conversation { id: conversation.clone(), tab: Tab::Timers }.hash(), "Schedules" }
                a { href: Route::Conversation { id: conversation, tab: Tab::Work }.hash(), "Execution details" }
            }
        }
    }
}

#[component]
fn BriefContent(brief: ThreadBrief) -> Element {
    let now = (use_context::<LedgerState>().clock)();
    rsx! {
        dl { class: "current-work-facts",
            dt { "Purpose" }
            dd { {brief.goal.as_deref().unwrap_or("No purpose recorded yet.")} }
            if let Some(reason) = brief.reason {
                dt { "Current situation" } dd { "{reason}" }
            }
            if let Some(result) = brief.result {
                dt { "Latest result" }
                dd {
                    "{result}"
                    p { class: "ledger-meta",
                        if let Some(verified) = brief.verified_ms {
                            "Verified {ledger::ago(now, verified)}"
                        } else { "Reported result; verification time unavailable." }
                    }
                }
            }
            dt { "Planned next step" }
            dd { {brief.next.as_deref().unwrap_or("No next step is recorded.")} }
            if let Some(check) = brief.check { dt { "Planned review" } dd { "{check}" } }
        }
    }
}

/// Navigation to the existing request, never a second answer form. Required
/// questions use their actual state and expiry; other reviews stay on demand.
#[component]
pub fn QuestionLinks(
    conversation: String,
    #[props(default = true)] required_only: bool,
    #[props(default)] scoped: Vec<NeedsYouRequest>,
) -> Element {
    let ledger = use_context::<LedgerState>();
    let global_current = ledger.requests.read_error.read().is_empty();
    let snapshot = ledger.requests.snapshot.read();
    let now = (ledger.clock)();
    let mut candidates = std::collections::BTreeMap::<String, NeedsYouRequest>::new();
    for item in snapshot
        .as_ref()
        .filter(|_| global_current)
        .into_iter()
        .flat_map(|list| list.items(&conversation))
        .cloned()
        .chain(scoped)
    {
        if item.request.conversation_id.to_string() != conversation {
            continue;
        }
        let id = item.request.id.to_string();
        if candidates
            .get(&id)
            .is_none_or(|old| item.request.revision >= old.request.revision)
        {
            candidates.insert(id, item);
        }
    }
    let covered = candidates.len();
    let items: Vec<_> = candidates
        .values()
        .filter(|item| {
            if required_only {
                requires_owner(item, now)
            } else {
                item.request.state.is_unresolved()
                    && item.request.expires_ms.is_none_or(|expires| expires > now)
            }
        })
        .collect();
    rsx! {
        if !global_current {
            p { class: "ledger-error",
                if items.is_empty() { "Current questions are unavailable." }
                else { "Some questions may be unavailable." }
            }
        }
        if !required_only && snapshot.as_ref().is_some_and(|requests|
            requests.count(&conversation) as usize > covered) {
            p { class: "ledger-status ledger-omitted", "More requests are not included in this preview." }
        }
        if !items.is_empty() {
            ul { class: "current-work-questions", "aria-label": "Questions in this thread",
                for item in items {
                    li { key: "{item.request.id}", "data-request": "{item.request.short_ref}",
                        if item.request.state == RequestState::ResponseReceived {
                            span { class: "ledger-meta", "Answer being checked · " }
                        } else if item.is_optional_goal_review() {
                            span { class: "ledger-meta", "Optional review · " }
                        }
                        a { class: "ledger-open-request", href: Route::ConversationRequest {
                            id: conversation.clone(), request: item.request.id.to_string(),
                        }.hash(),
                            if item.request.question.trim().is_empty() { "Open question in thread" }
                            else { "{item.request.question}" }
                        }
                    }
                }
            }
        }
    }
}
