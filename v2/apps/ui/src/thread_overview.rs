//! One decision surface per thread. Opening a row only navigates to chat.
use crate::{
    task_center_client::{self, BrowserTaskCenter},
    task_center_controller::use_pages,
    task_center_rows::{conversation_title, thread_route, PageControls},
};
use dioxus::prelude::*;
use orkestr_v2_contracts::{
    ledger::{ThreadBrief, ThreadWork},
    task_center::{GoalThreadFilter, ThreadListQuery, ThreadSummary},
};

#[component]
pub fn ThreadOverview() -> Element {
    let mut all = use_signal(|| false);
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
    rsx! {
        section { class:"thread-overview", "aria-label":"Thread overview",
            div {class:"task-center-row-heading",
                h3 { if all() {"All threads"} else {"What needs attention"} }
                button {class:"task-center-more", r#type:"button", "aria-pressed":all(),
                    onclick: move |_| all.toggle(),
                    if all() {"Show issues only"} else {"Show all threads"}
                }
            }
            if let Some(value) = loaded.as_ref() {
                {
                    let monitored=value.page.rows.iter().filter(|row|row.brief.is_some()).count();
                    let checked=value.page.rows.len();
                    let mut rows: Vec<_>=value.page.rows.iter().filter(|row|all() || important(row)).collect();
                    rows.sort_by_key(|row| match row.brief.as_ref(){
                        Some(brief) if brief.owner_action.is_some()=>0,
                        Some(brief) if brief.attention=>1,
                        _=>2
                    });
                    rsx!{
                        p {class:"ledger-meta","Snapshots available for {monitored} of {checked} loaded threads"}
                        if rows.is_empty() && list.error.read().is_none(){
                            p {class:"ledger-status", if value.page.next_cursor.is_some() || value.page.truncated {
                                "No issues on this page. More threads are available."
                            } else if all() {"No visible threads."} else {"No issues flagged in the monitored threads."}}
                        }
                        ul {class:"thread-snapshots",
                            for row in rows {
                                li {key:"{row.conversation.id}",
                                    a {class:"thread-snapshot",href:thread_route(&row.conversation).hash(),
                                        h4 {"{conversation_title(&row.conversation)}"}
                                        if let Some(brief)=&row.brief {
                                            span {class:"thread-state","data-attention":brief.attention,"{brief.state}"}
                                            if !brief.work.is_empty() {
                                                WorkList {rows:brief.work.clone()}
                                            }
                                            if let Some(line)=brief.owner_action.as_ref().or(brief.reason.as_ref())
                                                .or(brief.result.as_ref()).or(brief.next.as_ref()).or(brief.goal.as_ref()) {
                                                span {class:"thread-headline",
                                                    if brief.owner_action.is_none() && brief.reason.is_none() && brief.result.is_some() {
                                                        if brief.verified_ms.is_some() {"Verified · "} else {"Reported · "}
                                                    }
                                                    "{line}"
                                                }
                                            }
                                            if brief.owner_action.is_none(){
                                                span {class:"thread-caption",
                                                    if let Some(actor)=&brief.actor {"{actor}"}
                                                    if let Some(check)=&brief.check {" · Check {check}"}
                                                }
                                            }
                                        } else if row.enrolled {
                                            span {"Status unavailable"}
                                        } else {
                                            span {"Outside Task Center"}
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            } else if (list.loading)() {
                p {role:"status","Checking threads…"}
            }
            PageControls {has_more:loaded.as_ref().is_some_and(|p|p.page.next_cursor.is_some()),
                truncated:loaded.as_ref().is_some_and(|p|p.page.truncated),
                loading:list.loading,error:list.error,more:list.more,retry:list.retry,label:"Load more threads"}
        }
    }
}

fn important(row: &ThreadSummary) -> bool {
    row.brief
        .as_ref()
        .map_or(row.enrolled && row.excluded_reason.is_none(), |brief| {
            brief.attention || brief.owner_action.is_some()
        })
}

#[component]
pub fn BriefContent(brief: ThreadBrief) -> Element {
    let clock = use_context::<crate::ledger_controller::LedgerState>().clock;
    let age = brief
        .verified_ms
        .map(|ms| orkestr_v2_ui::ledger::ago(clock(), ms));
    rsx! {
        span {class:"thread-state","data-attention":brief.attention,"{brief.state}"}
        dl {class:"thread-facts",
            if let Some(ask)=brief.owner_action {dt{"Your decision"} dd{"{ask}"}}
            if let Some(goal)=brief.goal {dt{"Goal"} dd{"{goal}"}}
            if let Some(result)=brief.result {
                dt {if age.is_some() {"Verified"} else {"Reported"}}
                dd {"{result}" if let Some(age)=age {span {class:"ledger-meta"," · {age}"}}}
            }
            if let Some(reason)=brief.reason {dt{"Why"} dd{"{reason}"}}
            if let Some(next)=brief.next {dt{"Next"} dd{"{next}"}}
            if let Some(actor)=brief.actor {dt{"Who"} dd{"{actor}"}}
            if let Some(check)=brief.check {dt{"Check"} dd{"{check}"}}
        }
    }
}

#[component]
pub fn WorkList(rows: Vec<ThreadWork>) -> Element {
    let now = (use_context::<crate::ledger_controller::LedgerState>().clock)();
    let lines: Vec<_> = rows
        .iter()
        .filter(|row| row.expires_ms.is_none_or(|end| now < end))
        .take(5)
        .map(ThreadWork::line)
        .collect();
    if lines.is_empty() {
        return rsx! {};
    }
    rsx! {
        ul {class:"thread-work", "aria-label":"Work in this thread",
            for line in lines { li {"{line}"} }
        }
    }
}
