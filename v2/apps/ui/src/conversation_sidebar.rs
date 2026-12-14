use dioxus::prelude::*;
use orkestr_v2_contracts::{SidebarEntry, SidebarPage, SidebarSource, SidebarV1Status};
use orkestr_v2_ui::{
    conversation_directory::{ConversationSummary, Creation},
    route::Tab,
    session_scope::SessionScope,
    sidebar,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize)]
struct Reply {
    status: u16,
    text: String,
}
fn start(input: Value) -> document::Eval {
    let source =
        include_str!("conversation_request.mjs").replace("export async function", "async function");
    let script=format!("{source}\nconst input=await dioxus.recv();const c=new AbortController();let done=false;dioxus.recv().then(()=>{{if(!done)c.abort();}});try{{return await conversationRequest({{...input,signal:c.signal}});}}finally{{done=true;c.abort();}}");
    let eval = document::eval(&script);
    let _ = eval.send(input);
    eval
}

/// Sidebar refresh interval against a server without the live channel; with
/// it, the list is read when it changes.
const POLL_MS: u32 = 4000;
const SIDEBAR: &str = "/api/v2/sidebar?include_hidden=true";
const SIDEBAR_WITH_GOALS: &str = "/api/v2/sidebar?include_hidden=true&include_goals=true";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SidebarSelection {
    pub key: String,
    pub preserve_unread: bool,
}

impl SidebarSelection {
    pub(crate) fn for_view(
        conversation: &str,
        linked: Option<&SidebarEntry>,
        tab: Tab,
        bookmarked_conversation: Option<&str>,
    ) -> Self {
        Self {
            key: linked.map_or_else(|| format!("v2:{conversation}"), |entry| entry.key.clone()),
            preserve_unread: linked.is_none()
                && tab == Tab::History
                && bookmarked_conversation == Some(conversation),
        }
    }

    fn read_mark<'a>(&self, entries: &'a [SidebarEntry]) -> Option<&'a SidebarEntry> {
        if self.preserve_unread {
            return None;
        }
        entries.iter().find(|entry| entry.key == self.key)
    }
}

#[cfg(test)]
#[test]
fn unassigned_input_bookmark_preserves_unread_on_the_selected_row() {
    let entry = SidebarEntry {
        key: "v2:synthetic-thread".into(),
        source: SidebarSource::V2,
        name: "Synthetic thread".into(),
        conversation_id: None,
        v1_thread_id: None,
        parent_key: None,
        last_activity_ms: None,
        preview: None,
        unread: 3,
        activity: Default::default(),
        read_only: false,
        coordinator: false,
        read_marker: 42,
        whatsapp: None,
        hidden: false,
    };
    let rows = [entry];
    let bookmark = SidebarSelection::for_view(
        "synthetic-thread",
        None,
        Tab::History,
        Some("synthetic-thread"),
    );
    assert_eq!(bookmark.key, rows[0].key);
    assert!(bookmark.read_mark(&rows).is_none());
    for (tab, source) in [
        (Tab::Chat, Some("synthetic-thread")),
        (Tab::History, None),
        (Tab::History, Some("different-thread")),
    ] {
        let ordinary = SidebarSelection::for_view("synthetic-thread", None, tab, source);
        assert_eq!(ordinary.read_mark(&rows).unwrap().read_marker, 42);
    }
}

async fn read_sidebar() -> (Result<SidebarPage, crate::transport::Failure>, &'static str) {
    let enriched = crate::transport::request("GET", SIDEBAR_WITH_GOALS, Value::Null, "", "").await;
    match &enriched {
        Ok(page) if sidebar::valid(page) => return (enriched, SIDEBAR_WITH_GOALS),
        Err(error) if error.status == 401 => return (enriched, SIDEBAR_WITH_GOALS),
        _ => {}
    }
    // Older servers can reject the optional query field. A bad preview must
    // also leave the conversation directory usable.
    let plain = crate::transport::request("GET", SIDEBAR, Value::Null, "", "").await;
    (plain, SIDEBAR)
}

/// Messaging-style list of native conversations and linked V1 chats, newest
/// activity first, sub-chats grouped under their parent. Selecting a row is
/// navigation only; it never admits work.
#[component]
pub(crate) fn ConversationSidebar(
    selection: Memo<SidebarSelection>,
    /// An owner-wide view is open: no row is shown as the current page.
    #[props(default)]
    global_view: bool,
    csrf: String,
    session_scope: Signal<SessionScope>,
    onselect: EventHandler<SidebarEntry>,
    onloaded: EventHandler<Vec<SidebarEntry>>,
    onexpired: EventHandler<()>,
) -> Element {
    let owner = session_scope.read().generation();
    let mut mounted = use_signal(|| true);
    let mut page = use_signal(|| None::<SidebarPage>);
    let mut tick = use_signal(|| 0_u64);
    let access = use_context::<crate::task_center_controller::TaskCenterAccess>();
    let mut previews = use_context::<crate::chat_goals::SidebarGoals>().0;
    let (show_goals, set_show_goals) = crate::chat_goals::use_show_sidebar_goals();
    let mut last_revision = use_signal(|| *access.revision.peek());
    use_effect(move || {
        let revision = (access.revision)();
        if revision != *last_revision.peek() {
            last_revision.set(revision);
            tick += 1;
        }
    });
    let mut writing = use_signal(|| None::<document::Eval>);
    let mut waiting = use_signal(|| None::<document::Eval>);
    let mut notice = use_signal(String::new);
    let mut create = use_signal(Creation::default);
    let mut open = use_signal(|| false);
    let mut open_whatsapp = use_signal(|| false);
    let mut busy = use_signal(|| false);
    let mut filter = use_signal(String::new);
    // Hidden system chats (probes, rehearsals, tests) are listed on demand.
    let mut show_system = use_signal(|| false);
    let mut expanded = use_signal(BTreeSet::<String>::new);
    // Last mark sent per entry, so a poll never repeats a write.
    let mut marked = use_signal(BTreeMap::<String, i64>::new);
    let status_maps = [use_signal(BTreeMap::new), use_signal(BTreeMap::new)];
    // Relative times advance with the browser clock between reads; `skew`
    // is the browser's lead over the server's read time.
    let clock = crate::message_time_view::use_now();
    let mut skew = use_signal(|| 0_i64);
    use_drop(move || {
        mounted.set(false);
        if let Some(channel) = waiting() {
            let _ = channel.send(json!({"stop":true}));
        }
        if let Some(channel) = writing() {
            let _ = channel.send(json!({"stop":true}));
        }
    });
    // Manual refresh wakes a sleeping poll, without cancelling an active read.
    use_effect(move || {
        let _ = tick();
        if let Some(channel) = waiting.peek().as_ref() {
            let _ = channel.send(json!({"refresh":true}));
        }
    });
    // Follow live selection and read policy together. The poll examines the
    // current pair again after every awaited read, before sending a mark.
    let active = selection();
    let mut previous = use_signal(|| active.clone());
    use_effect(move || {
        let current = selection();
        if *previous.peek() != current {
            previous.set(current);
            tick += 1;
        }
    });
    let csrf_for_marks = csrf.clone();
    // Completion-paced polling: reactive resources restart when tick changes,
    // discarding reads slower than POLL_MS and leaving their JS fetch alive.
    // Keep exactly one read; a refresh during it requests one subsequent read.
    use_future(move || {
        let csrf_for_marks = csrf_for_marks.clone();
        async move {
            let mut since = None;
            let mut watched = SIDEBAR_WITH_GOALS;
            loop {
                if !mounted() || !session_scope.read().is_current(owner) {
                    return;
                }
                let revision = *tick.peek();
                let (result, path) = read_sidebar().await;
                if !mounted() || !session_scope.read().is_current(owner) {
                    return;
                }
                if path != watched {
                    watched = path;
                    since = None;
                }
                match result {
                    Ok(value) if sidebar::valid(&value) => {
                        let goals_changed = *previews.peek() != value.main_goals;
                        if goals_changed {
                            previews.set(value.main_goals.clone());
                        }
                        if let Ok(browser) =
                            document::eval("return Date.now();").join::<f64>().await
                        {
                            skew.set(browser as i64 - value.observed_at_ms);
                        }
                        onloaded.call(value.entries.clone());
                        let mark = selection
                            .read()
                            .read_mark(&value.entries)
                            .map(|e| (e.key.clone(), e.read_marker, e.unread));
                        page.set(Some(value));
                        notice.set(String::new());
                        // The open conversation is read up to what this poll saw.
                        if let Some((key, marker, unread)) = mark {
                            let known = marked.peek().get(&key).copied();
                            if known.is_none_or(|k| marker > k) || unread > 0 {
                                marked.write().insert(key.clone(), marker);
                                let _ = crate::transport::request::<Value>(
                                    "PUT",
                                    "/api/v2/sidebar/read",
                                    json!({"key": key, "marker": marker}),
                                    &csrf_for_marks,
                                    "",
                                )
                                .await;
                            }
                        }
                    }
                    Ok(_) => notice.set("Conversation list could not be verified.".into()),
                    Err(error) if error.status == 401 => {
                        onexpired.call(());
                        return;
                    }
                    Err(_) => notice.set("Conversations unavailable. Retrying…".into()),
                }
                if *tick.peek() != revision {
                    continue;
                }
                // Read again when the live channel reports a change, or at
                // once on a manual refresh (any message ends the wait).
                loop {
                    let channel = crate::live::waiting(watched, since, POLL_MS);
                    waiting.set(Some(channel));
                    let wake = channel.join::<crate::live::Wake>().await;
                    waiting.set(None);
                    let Ok(wake) = wake else { break };
                    since = Some(wake.version);
                    if wake.reason != "timeout" || *tick.peek() != revision {
                        break;
                    }
                }
            }
        }
    });
    let observed = page.read().as_ref().map_or(0, |p| p.observed_at_ms);
    let now = observed.max(clock() - skew());
    let v1_note = page.read().as_ref().and_then(|p| match p.v1_status {
        SidebarV1Status::Unavailable => Some("V1 chats are unavailable right now."),
        SidebarV1Status::MapOnly => Some("V1 chats from the live map only."),
        _ => None,
    });
    let query = filter().trim().to_lowercase();
    let hidden_count = page.read().as_ref().map_or(0, |p| p.hidden_count);
    let selected = active.key;
    let visible: Vec<sidebar::Row> = page
        .read()
        .as_ref()
        .map(|p| {
            let listed = sidebar::shown(&p.entries, show_system(), &selected);
            if query.is_empty() {
                sidebar::rows(&listed, &expanded.read(), &selected)
            } else {
                // Search lists matches flat, newest first.
                listed
                    .iter()
                    .filter(|e| {
                        e.name.to_lowercase().contains(&query)
                            || e.whatsapp
                                .as_ref()
                                .is_some_and(|g| g.to_lowercase().contains(&query))
                    })
                    .map(|e| sidebar::Row {
                        entry: e.clone(),
                        depth: 0,
                        descendants: 0,
                        group_activity_ms: e.last_activity_ms,
                        hidden_unread: 0,
                        hidden_activity: false,
                        expanded: false,
                    })
                    .collect()
            }
        })
        .unwrap_or_default();
    let groups = orkestr_v2_ui::conversation_status::status_groups(
        page.read()
            .iter()
            .flat_map(|p| &p.entries)
            .filter_map(|e| e.conversation_id.as_ref().map(ToString::to_string)),
    );
    let polls = groups
        .iter()
        .enumerate()
        .filter(|(_, ids)| !ids.is_empty())
        .map(|(i, ids)| (format!("{owner}-{i}-{}", ids.join(",")), i, ids));
    rsx! { aside { id:"conversation-sidebar", class:"conversation-sidebar", "aria-label":"Conversations",
        div { class:"sidebar-heading",
            h2 {"Chats"}
            div { class:"new-actions",
                button { class:"new-chat", "aria-expanded":"{open}", onclick:move |_|{open.set(!open());open_whatsapp.set(false);}, "New conversation" }
                button { class:"new-chat new-whatsapp", "aria-expanded":"{open_whatsapp}", onclick:move |_|{open_whatsapp.set(!open_whatsapp());open.set(false);}, "New WhatsApp chat" }
            }
        }
        if open_whatsapp() {
            crate::new_whatsapp_chat::NewWhatsAppChat { csrf: csrf.clone(), session_scope, onexpired,
                oncreated: move |_| tick += 1,
                onselect: move |entry: SidebarEntry| { open_whatsapp.set(false); onselect.call(entry); } }
        }
        if open() {
            form { class:"new-conversation", onsubmit:move |event|{
                event.prevent_default();if busy()||!session_scope.read().is_current(owner){return;}
                busy.set(true);let csrf=csrf.clone();
                spawn(async move {
                    let result=async {
                        let key=crate::transport::key().await?;
                        if !mounted()||!session_scope.read().is_current(owner){return Ok(None);}
                        let request=create.write().prepare(key).map_err(|m|crate::transport::Failure::from(m.to_string()))?;
                        let body=serde_json::to_string(&request).map_err(|_|crate::transport::Failure::from("Conversation request unavailable.".to_string()))?;
                        let channel=start(json!({"method":"POST","body":body,"csrf":csrf}));writing.set(Some(channel));
                        let reply=channel.join::<Reply>().await.map_err(|_|crate::transport::Failure::from("Creation not confirmed. Retry keeps the same request.".to_string()))?;
                        if !mounted()||!session_scope.read().is_current(owner){return Ok(None);}
                        if reply.status==401{onexpired.call(());return Ok(None);}
                        if ![200,201].contains(&reply.status){
                            if matches!(reply.status,400|403|404|409|422){create.write().pending=None;}
                            return Err(crate::transport::Failure::from("Conversation not created. Review the name or retry the same request.".to_string()));
                        }
                        let row=serde_json::from_str::<ConversationSummary>(&reply.text).map_err(|_|crate::transport::Failure::from("Creation reply could not be verified.".to_string()))?;
                        if !create.read().confirmed(&row){return Err(crate::transport::Failure::from("Creation reply does not match this conversation.".to_string()));}
                        Ok(Some(row))
                    }.await;
                    if !mounted()||!session_scope.read().is_current(owner){return;}
                    writing.set(None);busy.set(false);
                    match result {
                        Ok(Some(row))=>{
                            create.set(Creation::default());open.set(false);tick+=1;
                            onselect.call(SidebarEntry {
                                key: format!("v2:{}", row.conversation_id), source: SidebarSource::V2,
                                name: row.name, conversation_id: Some(row.conversation_id), v1_thread_id: None,
                                parent_key: None, last_activity_ms: None, preview: None, unread: 0,
                                activity: Default::default(), read_only: false, coordinator: false,
                                read_marker: row.last_sequence, whatsapp: None, hidden: false,
                            });
                        },
                        Ok(None)=>{}, Err(error)=>notice.set(error.message) }
                });
            },
                label {r#for:"conversation-name","Conversation name"}
                input {id:"conversation-name",value:"{create.read().name}",disabled:busy()||create.read().pending.is_some(),oninput:move|e|create.write().name=e.value(),placeholder:"What are you working on?"}
                button {r#type:"submit",disabled:busy(),if busy(){"Creating…"}else if create.read().pending.is_some(){"Retry creation"}else{"Create conversation"}}
            }
        }
        label { class: "sidebar-show-goals", "data-ready": if show_goals().is_some() { "true" } else { "false" },
            input { r#type: "checkbox", checked: show_goals().unwrap_or(false),
                disabled: show_goals().is_none(),
                onchange: move |event| set_show_goals.call(event.checked()) }
            "Show goals"
        }
        div { class:"sidebar-search",
            label { r#for:"conversation-filter", class:"visually-hidden", "Search chats" }
            input { id:"conversation-filter", r#type:"search", placeholder:"Search chats", value:"{filter}", oninput:move|e|filter.set(e.value()) }
        }
        for (key, i, ids) in polls {
            crate::conversation_status_poll::StatusPoll {
                key:"{key}", ids: ids.clone(), overflow: i != 0, session_scope, statuses: status_maps[i], onexpired
            }
        }
        nav { class:"conversation-list", "aria-label":"Conversation list",
            for row in visible {
                SidebarRow {
                    key:"{row.entry.key}", row: row.clone(), now, selected: row.entry.key == selected && !global_view,
                    preserve_unread: active.preserve_unread,
                    goal: show_goals().unwrap_or(false).then(|| row.entry.conversation_id.as_ref()
                        .and_then(|id| previews.read().get(&id.to_string()).cloned())).flatten(),

                    status: row.entry.conversation_id.as_ref().and_then(|id| {
                        let id = id.to_string();
                        let group = usize::from(groups[0].binary_search(&id).is_err());
                        status_maps[group].read().get(&id).cloned()
                    }),
                    ontoggle: move |key: String| { let mut set = expanded.write(); if !set.remove(&key) { set.insert(key); } },
                    onselect: move |entry: SidebarEntry| { if session_scope.read().is_current(owner) { onselect.call(entry); } },
                }
            }
            if page.read().is_none() && notice().is_empty() { p { class:"sidebar-loading", "Loading chats…" } }
        }
        if hidden_count > 0 {
            button { class:"system-toggle", r#type:"button", "aria-pressed":"{show_system}",
                onclick: move |_| show_system.set(!show_system()),
                if show_system() { "Hide system threads ({hidden_count})" } else { "Show system threads ({hidden_count})" }
            }
        }
        if let Some(note) = v1_note { p { class:"sidebar-note", "{note}" } }
        p {role:"status", class:"sidebar-notice", "{notice}"}
    }}
}

/// One row (ORK-786): name, last activity, one preview line, unread count
/// and at most one work-state indicator. The channel is a small icon on the
/// avatar; what the old badges said is its label.
#[component]
fn SidebarRow(
    row: sidebar::Row,
    now: i64,
    selected: bool,
    preserve_unread: bool,
    status: Option<orkestr_v2_ui::conversation_status::RowStatus>,
    goal: Option<orkestr_v2_contracts::SidebarGoalPreview>,
    ontoggle: EventHandler<String>,
    onselect: EventHandler<SidebarEntry>,
) -> Element {
    let entry = row.entry.clone();
    let time = sidebar::relative_time(now, row.group_activity_ms);
    let work = sidebar::work_state(&row, status.as_ref());
    let channel = sidebar::channel(&entry);
    let unread = sidebar::unread_label(if selected && !preserve_unread {
        row.hidden_unread
    } else {
        entry.unread + row.hidden_unread
    });
    let ledger = use_context::<crate::ledger_controller::LedgerState>();
    let needs_you = entry
        .conversation_id
        .as_ref()
        .map_or(0, |id| ledger.requests.count(&id.to_string()));
    let preview = entry.preview.as_ref().map(|p| {
        let who = match p.author {
            orkestr_v2_contracts::SidebarAuthor::Owner => "You: ",
            _ => "",
        };
        format!("{who}{}", p.text)
    });
    let v1 = entry.source == SidebarSource::V1;
    let key = entry.key.clone();
    rsx! {
        div { class: "conversation-row", "data-depth": "{row.depth}", "data-source": if v1 { "v1" } else { "v2" },
            "data-unread": if unread.is_some() { "true" } else { "false" },
            "data-system": if entry.hidden { "true" } else { "false" },
            button { class: "conversation-choice", r#type: "button", "aria-current": if selected { "page" } else { "false" },
                onclick: { let entry = entry.clone(); move |_| onselect.call(entry.clone()) },
                span { class: "avatar-wrap",
                    Avatar { name: entry.name.clone(), thread: entry.v1_thread_id.clone() }
                    if let Some(channel) = channel.clone() {
                        ChannelIcon { channel }
                    }
                }
                span { class: "choice-body",
                    span { class: "choice-top",
                        span { class: "conversation-name", "{entry.name}" }
                        if entry.hidden { span { class: "visually-hidden", ", hidden system thread" } }
                        if !time.is_empty() { time { class: "choice-time", "{time}" } }
                    }
                    if let Some(preview) = goal.as_ref().filter(|goal| goal.title.is_some()) {
                        span { class: "choice-goal",
                            span { title: preview.title.as_deref().unwrap_or_default(),
                                "{preview.title.as_deref().unwrap_or_default()}" }
                            if preview.total > 1 { small { if preview.total == 2 { "+1 goal" } else { "+{preview.total - 1} goals" } } }
                        }
                    }
                    span { "data-task-slot": "sidebar-open-task-count",
                        if let Some(id) = entry.conversation_id.as_ref() {
                            crate::task_panel::SidebarOpenTaskCount { conversation: id.to_string() }
                        }
                    }
                    span { class: "choice-bottom",
                        if let Some(state) = work.clone() {
                            span { class: "work-state {state.tone.class()}", "{state.label}" }
                        }
                        if let Some(text) = preview.clone() {
                            span { class: "choice-preview", "{text}" }
                        } else if work.is_none() {
                            span { class: "choice-preview choice-empty", if v1 { "Linked V1 chat" } else { "No messages yet" } }
                        }
                        if let Some(count) = unread.clone() { span { class: "unread-badge", "aria-label": "{count} unread", "{count}" } }
                        if needs_you > 0 {
                            span { class: "ledger-count chat-needs-you", "aria-label": "{needs_you} needs you", "{needs_you}" }
                        }
                    }
                }
            }
            if row.descendants > 0 {
                button { class: "group-toggle", r#type: "button", "aria-expanded": "{row.expanded}",
                    "aria-label": if row.expanded { "Hide sub-chats of {entry.name}" } else { "Show {row.descendants} sub-chats of {entry.name}" },
                    onclick: move |_| ontoggle.call(key.clone()),
                    span { class: "toggle-count", "{row.descendants}" } span { "aria-hidden": "true", if row.expanded { " ▾" } else { " ▸" } }
                }
            }
        }
    }
}

/// The row's channel as a small mark on its avatar, labelled for screen
/// readers and the tooltip.
#[component]
fn ChannelIcon(channel: sidebar::Channel) -> Element {
    let kind = match channel.kind {
        sidebar::ChannelKind::WhatsApp => "whatsapp",
        sidebar::ChannelKind::V1 => "v1",
    };
    rsx! {
        span { class: "channel-icon", "data-channel": "{kind}", role: "img", "aria-label": "{channel.label}", title: "{channel.label}",
            match channel.kind {
                sidebar::ChannelKind::WhatsApp => rsx! {
                    svg { "aria-hidden": "true", view_box: "0 0 16 16", width: "10", height: "10",
                        path { d: "M8 1.6a6.2 6.2 0 0 0-5.4 9.3L1.7 14.4l3.6-.9A6.2 6.2 0 1 0 8 1.6z", fill: "currentColor" }
                    }
                },
                sidebar::ChannelKind::V1 => rsx! { span { "aria-hidden": "true", "V1" } },
            }
        }
    }
}

/// The chat's Orkestr icon from the V1 app (served by the V2 server for any
/// chat with a V1 thread, including imported ones); initials otherwise.
#[component]
pub fn Avatar(name: String, thread: Option<String>) -> Element {
    let mut failed = use_signal(|| None::<String>);
    let initial: String = name
        .trim_start_matches(|c: char| !c.is_alphanumeric())
        .chars()
        .next()
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_else(|| "#".into());
    match thread.filter(|t| failed.read().as_deref() != Some(t.as_str())) {
        Some(thread) => rsx! {
            img { class: "avatar avatar-icon", src: "/api/v2/thread-icons/{thread}", alt: "", "aria-hidden": "true",
                loading: "lazy", decoding: "async", onerror: move |_| failed.set(Some(thread.clone())) }
        },
        None => rsx! { span { class: "avatar", "aria-hidden": "true", "{initial}" } },
    }
}
