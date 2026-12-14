use crate::transport;
use dioxus::prelude::*;
use orkestr_v2_ui::{route::InputBookmark, session_scope::SessionScope, Projection};

fn bookmark_matches(anchor: InputBookmark, message: &orkestr_v2_contracts::Message) -> bool {
    message.message_id.0 == anchor.message
        && message.sequence == anchor.sequence
        && message.actor_kind == "owner"
        && message.revisions.as_ref().is_none_or(|state| {
            !state.part_revised && state.latest.is_none() && state.notice_for.is_none()
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use orkestr_v2_contracts::{
        Message, MessageId, MessageRevisionKind, MessageRevisionState, MessageRevisionSummary,
    };

    #[test]
    fn unassigned_source_bookmark_rejects_replaced_or_unrelated_history() {
        let id = uuid::Uuid::from_u128(1);
        let source = InputBookmark {
            message: id,
            sequence: 10,
        };
        let mut message: Message = serde_json::from_value(serde_json::json!({
            "message_id": id, "sequence": 10, "actor_kind": "owner", "text": "Synthetic source",
        }))
        .unwrap();
        message.revisions = Some(MessageRevisionState {
            can_revise: true,
            part_revised: false,
            latest: None,
            notice_for: None,
        });
        assert!(bookmark_matches(source, &message));
        message.sequence += 1;
        assert!(!bookmark_matches(source, &message));
        message.sequence = source.sequence;
        message.actor_kind = "agent".into();
        assert!(!bookmark_matches(source, &message));
        message.actor_kind = "owner".into();
        message.message_id = MessageId(uuid::Uuid::from_u128(2));
        assert!(!bookmark_matches(source, &message));
        message.message_id.0 = id;
        message.revisions.as_mut().unwrap().part_revised = true;
        assert!(!bookmark_matches(source, &message));
        message.revisions.as_mut().unwrap().part_revised = false;
        message.revisions.as_mut().unwrap().latest = Some(MessageRevisionSummary {
            revision: 1,
            kind: MessageRevisionKind::Edit,
            text: Some("Changed sample".into()),
            source: Default::default(),
            revised_at_ms: 100,
        });
        assert!(!bookmark_matches(source, &message));
    }
}

/// A separate page projection: live stream updates never replace the page being read.
#[component]
pub fn History(
    id: String,
    csrf: String,
    session_scope: Signal<SessionScope>,
    onexpired: EventHandler<()>,
    #[props(default)] anchor: Option<InputBookmark>,
) -> Element {
    let generation = session_scope.read().generation();
    let mut after = use_signal(|| anchor.map_or(0, |source| source.sequence - 1));
    let mut next = use_signal(|| None::<i64>);
    let mut page = use_signal(Projection::default);
    let mut status = use_signal(String::new);
    let mut busy = use_signal(|| true);
    let mut reload = use_signal(|| 0_u64);
    let history_id = id.clone();
    use_resource(move || {
        let cursor = after();
        let _generation = reload();
        let id = history_id.clone();
        let csrf = csrf.clone();
        async move {
            busy.set(true);
            next.set(None);
            page.set(Projection::default());
            status.set("Loading accepted input…".into());
            let result = transport::history_page(&id, &csrf, cursor).await;
            if !session_scope.read().is_current(generation) {
                page.set(Projection::default());
                return;
            }
            match result {
                Ok(snapshot) => {
                    if anchor.is_some_and(|source| {
                        cursor == source.sequence - 1
                            && !snapshot
                                .messages
                                .iter()
                                .any(|message| bookmark_matches(source, message))
                    }) {
                        status.set("The original owner input is unavailable.".into());
                        busy.set(false);
                        return;
                    }
                    let continuation = snapshot.next_cursor;
                    let mut projection = Projection::default();
                    match projection.page(snapshot) {
                        Ok(()) => {
                            page.set(projection);
                            next.set(continuation);
                            status.set(
                                if continuation.is_some() {
                                    "More accepted input is available."
                                } else {
                                    "End of this history page. Refresh to check for newer input."
                                }
                                .into(),
                            );
                        }
                        Err(message) => status.set(message.into()),
                    }
                }
                Err(error) => {
                    if error.status == 401 {
                        onexpired.call(());
                    }
                    status.set(error.message);
                }
            }
            busy.set(false);
        }
    });
    rsx! {
        section { "aria-label": "Accepted input history",
            h2 { "Conversation history" }
            p { "Saved input and explicitly accepted replies are shown separately." }
            p { role: "status", "{status}" }
            ol { class: "messages", "aria-live": "off",
                for message in page.read().messages.values() {
                    li { key: "{message.message_id}",
                        if anchor.is_some_and(|source| bookmark_matches(source, message)) {
                            strong { "Original owner input" }
                        } else {
                            strong { "{message.actor_kind}" }
                        }
                        p { "{message.text}" }
                    }
                }
            }
            crate::accepted_results_view::AcceptedReplies { id: id.clone(), session_scope, onexpired }
            button { disabled: busy(), onclick: move |_| { after.set(0); reload += 1; }, "From beginning" }
            button { disabled: busy() || next().is_none(), onclick: move |_| {
                if let Some(cursor) = next() { after.set(cursor); }
            }, "Next 100" }
            button { disabled: busy(), onclick: move |_| reload += 1, "Refresh page" }
        }
    }
}
