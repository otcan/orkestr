use dioxus::prelude::*;
use orkestr_v2_contracts::{ExecutionStatus, ExecutionWindowQueue};
use orkestr_v2_ui::{
    conversation_status::{row_status, valid_execution, valid_queue, RowStatus},
    session_scope::SessionScope,
};
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeMap;

#[derive(Deserialize)]
struct Read {
    status: u16,
    text: String,
}
#[derive(Deserialize)]
struct Row {
    id: String,
    execution: Read,
    queue: Read,
}

fn start(conversations: &[String], overflow: bool) -> document::Eval {
    let source = include_str!("conversation_status_request.mjs")
        .replace("export async function", "async function");
    let script = format!("{source}\nconst input=await dioxus.recv();const c=new AbortController();let done=false;dioxus.recv().then(()=>{{if(!done)c.abort();}});try{{return await sidebarStatusRequest({{...input,signal:c.signal}});}}finally{{done=true;c.abort();}}");
    let eval = document::eval(&script);
    let _ = eval.send(json!({"conversations":conversations,"overflow":overflow}));
    eval
}

/// Reads badges for the listed conversations while mounted: again when the
/// live channel reports a change (every ten seconds without it).
#[component]
pub fn StatusPoll(
    ids: Vec<String>,
    session_scope: Signal<SessionScope>,
    mut statuses: Signal<BTreeMap<String, RowStatus>>,
    overflow: bool,
    onexpired: EventHandler<()>,
) -> Element {
    let owner = session_scope.read().generation();
    let mut mounted = use_signal(|| true);
    let mut channel = use_signal(|| None::<document::Eval>);
    use_drop(move || {
        mounted.set(false);
        if let Some(eval) = channel.peek().as_ref() {
            let _ = eval.send(json!({"stop":true}));
        }
    });
    use_future(move || {
        let ids = ids.clone();
        async move {
            // The batch path the request reads (conversation_status_request.mjs).
            let path =
                (!overflow).then(|| format!("/api/v2/conversation-status?ids={}", ids.join(",")));
            let mut since = None;
            loop {
                if ids.is_empty() {
                    return;
                }
                let eval = start(&ids, overflow);
                channel.set(Some(eval));
                let reply = eval.join::<Vec<Row>>().await;
                if !mounted() || !session_scope.read().is_current(owner) {
                    return;
                }
                channel.set(None);
                let mut next = BTreeMap::new();
                let mut retry = true;
                if let Ok(rows) = reply {
                    if rows
                        .iter()
                        .any(|r| r.execution.status == 401 || r.queue.status == 401)
                    {
                        onexpired.call(());
                        return;
                    }
                    retry = rows
                        .iter()
                        .any(|r| r.execution.status == 0 || r.queue.status == 0);
                    for row in rows.iter().filter(|r| ids.contains(&r.id)) {
                        let execution = (row.execution.status == 200)
                            .then(|| {
                                serde_json::from_str::<ExecutionStatus>(&row.execution.text).ok()
                            })
                            .flatten()
                            .filter(|s| valid_execution(s, &row.id));
                        let queue = (row.queue.status == 200)
                            .then(|| {
                                serde_json::from_str::<ExecutionWindowQueue>(&row.queue.text).ok()
                            })
                            .flatten()
                            .filter(|q| valid_queue(q, &row.id));
                        if let Some(status) = row_status(execution.as_ref(), queue.as_ref()) {
                            next.insert(row.id.clone(), status);
                        }
                    }
                }
                // Failed reads must not leave the previous run on screen.
                if *statuses.peek() != next {
                    statuses.set(next);
                }
                if let Some(path) = path.as_deref() {
                    let wake = if retry {
                        crate::live::wait_conversation(path, since, 10_000).await
                    } else {
                        crate::live::wait(path, since, 10_000).await
                    };
                    since = Some(wake.version);
                } else {
                    crate::transport::sleep(10_000).await;
                }
                if !mounted() || !session_scope.read().is_current(owner) {
                    return;
                }
            }
        }
    });
    rsx! {}
}
