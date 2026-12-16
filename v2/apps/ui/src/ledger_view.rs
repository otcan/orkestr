//! Optional catch-up. The conversation remains the place to work and answer.
use crate::ledger_controller::{LedgerFeedback, LedgerState};
use dioxus::prelude::*;
use orkestr_v2_ui::route::Route;

#[component]
pub fn Ledger(route: Route) -> Element {
    let ledger = use_context::<LedgerState>();
    rsx! {
        section { class: "ledger-page task-center", "aria-label": "Task Center",
            LedgerFeedback { thread: None }
            if route == Route::LedgerAlerts {
                a { href: Route::Ledger.hash(), "Back to Task Center" }
                crate::operator_alerts_view::Alerts { now_ms: (ledger.clock)() }
            } else if let Route::LedgerAll(filters) = &route {
                if let Some(conversation) = &filters.conversation {
                    div { key: "current-work-{conversation}",
                        a { href: Route::Ledger.hash(), "Back to Task Center" }
                        crate::current_work::CurrentWork { conversation: conversation.to_string() }
                    }
                } else {
                    crate::thread_overview::ThreadOverview {}
                }
            } else {
                // Old overview/goals/threads/coverage bookmarks all land on
                // the same read-only catch-up, without reviving old panels.
                crate::thread_overview::ThreadOverview {}
            }
        }
    }
}
