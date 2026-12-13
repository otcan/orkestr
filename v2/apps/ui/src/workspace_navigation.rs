//! Keep the workspace view and the browser's history in sync.
use dioxus::prelude::*;
use orkestr_v2_contracts::{ledger::QuestionAnchor, HostMetricsRange, SidebarEntry};
use orkestr_v2_ui::{
    execution::Execution,
    route::{InputBookmark, Route, Tab},
};

pub struct WorkspaceNavigation {
    pub current: Signal<String>,
    pub tab: Signal<Tab>,
    pub ledger_route: Signal<Route>,
    pub host_charts: Signal<bool>,
    pub host_range: Signal<HostMetricsRange>,
    pub linked: Signal<Option<SidebarEntry>>,
    pub wanted: Signal<Option<String>>,
    pub rows_seen: Signal<Vec<SidebarEntry>>,
    pub execution: Signal<Execution>,
    pub reload: Signal<u64>,
    pub question_focus: Signal<Option<(String, QuestionAnchor)>>,
    pub input_focus: Signal<Option<(String, InputBookmark)>>,
}

pub fn use_workspace_navigation(navigation: WorkspaceNavigation) {
    let ledger = use_context::<crate::ledger_controller::LedgerState>();
    let mut thread_request = ledger.thread_request;
    let mut thread_answer = ledger.thread_answer;
    let WorkspaceNavigation {
        mut current,
        mut tab,
        mut ledger_route,
        mut host_charts,
        mut host_range,
        mut linked,
        mut wanted,
        rows_seen,
        mut execution,
        mut reload,
        mut question_focus,
        mut input_focus,
    } = navigation;
    // Answer intent is local to one visible thread and authenticated session.
    // A sidebar selection must clear it as reliably as browser history does.
    use_effect(move || {
        let selected = current();
        let chat = tab() == Tab::Chat && linked().is_none();
        let scope = ledger.scope.read();
        if thread_answer
            .read()
            .as_ref()
            .is_some_and(|mode| !chat || !mode.belongs_to(&selected, &scope))
        {
            thread_answer.set(None);
        }
    });
    // The URL follows the view: each change the owner makes is a history entry.
    let mut shown = use_signal(|| None::<Route>);
    use_effect(move || {
        let question = question_focus().and_then(|(id, anchor)| {
            if linked().is_none() && tab() == Tab::Chat && id == current() {
                Some(Route::ConversationQuestion { id, anchor })
            } else {
                question_focus.set(None);
                None
            }
        });
        let input = input_focus().and_then(|(id, anchor)| {
            if linked().is_none() && tab() == Tab::History && id == current() {
                Some(Route::ConversationInput { id, anchor })
            } else {
                input_focus.set(None);
                None
            }
        });
        let route = match linked() {
            Some(entry) => match entry.v1_thread_id {
                Some(thread) => Route::V1Thread { thread },
                None => return,
            },
            None if tab() == Tab::VirtualDesks => Route::VirtualDesks,
            None if tab() == Tab::OrkestrSettings => Route::OrkestrSettings,
            None if tab() == Tab::Credentials => Route::Credentials,
            None if tab() == Tab::Sites => Route::Sites,
            None if tab() == Tab::Apps => Route::Apps,
            None if tab() == Tab::Ledger => ledger_route(),
            None if tab() == Tab::Host => Route::Host {
                charts: host_charts(),
                range: host_range(),
            },
            None if current().is_empty() => return,
            None if tab() == Tab::Chat
                && thread_request
                    .read()
                    .as_ref()
                    .is_some_and(|(id, _)| *id == current()) =>
            {
                let (id, request) = thread_request.read().as_ref().unwrap().clone();
                Route::ConversationRequest { id, request }
            }
            None => question.or(input).unwrap_or_else(|| Route::Conversation {
                id: current(),
                tab: tab(),
            }),
        };
        if wanted.peek().is_some() {
            return; // a V1 chat named by the URL is still being opened
        }
        if shown.peek().as_ref() != Some(&route) {
            if shown.peek().is_some() {
                crate::conversation_location::push(&route);
            }
            shown.set(Some(route));
        }
    });
    // Back and forward restore the view the fragment names.
    use_future(move || async move {
        loop {
            let Some(hash) = crate::conversation_location::next_navigation().await else {
                return;
            };
            let Some(route) = Route::parse(&hash) else {
                continue;
            };
            thread_answer.set(None);
            shown.set(Some(route.clone()));
            thread_request.set(None);
            let mut select_conversation =
                |id: String,
                 wanted_tab: Tab,
                 question: Option<QuestionAnchor>,
                 input: Option<InputBookmark>| {
                    linked.set(None);
                    wanted.set(None);
                    question_focus.set(question.map(|anchor| (id.clone(), anchor)));
                    input_focus.set(input.map(|anchor| (id.clone(), anchor)));
                    if *current.peek() != id {
                        execution.write().select(&id, "");
                        current.set(id);
                        reload += 1;
                    }
                    tab.set(wanted_tab);
                };
            match route {
                Route::Conversation {
                    id,
                    tab: wanted_tab,
                } => select_conversation(id, wanted_tab, None, None),
                Route::ConversationQuestion { id, anchor } => {
                    select_conversation(id, Tab::Chat, Some(anchor), None);
                }
                Route::ConversationInput { id, anchor } => {
                    select_conversation(id, Tab::History, None, Some(anchor));
                }
                Route::ConversationRequest { id, request } => {
                    thread_request.set(Some((id.clone(), request)));
                    select_conversation(id, Tab::Chat, None, None);
                }
                Route::VirtualDesks => {
                    linked.set(None);
                    tab.set(Tab::VirtualDesks);
                }
                page @ (Route::OrkestrSettings
                | Route::Credentials
                | Route::Sites
                | Route::Apps) => {
                    wanted.set(None);
                    linked.set(None);
                    tab.set(match page {
                        Route::Credentials => Tab::Credentials,
                        Route::Sites => Tab::Sites,
                        Route::Apps => Tab::Apps,
                        _ => Tab::OrkestrSettings,
                    });
                }
                route @ (Route::Ledger
                | Route::LedgerAll(_)
                | Route::LedgerThreads
                | Route::LedgerAlerts
                | Route::LedgerOverview
                | Route::LedgerGoals
                | Route::LedgerCoverage) => {
                    wanted.set(None);
                    linked.set(None);
                    ledger_route.set(route);
                    tab.set(Tab::Ledger);
                }
                Route::Host { charts, range } => {
                    linked.set(None);
                    host_charts.set(charts);
                    host_range.set(range);
                    tab.set(Tab::Host);
                }
                Route::V1Thread { thread } => {
                    match rows_seen
                        .peek()
                        .iter()
                        .find(|row| row.key == format!("v1:{thread}"))
                    {
                        Some(row) => {
                            tab.set(Tab::Chat);
                            linked.set(Some(row.clone()));
                        }
                        None => wanted.set(Some(thread)),
                    }
                }
            }
        }
    });
}
