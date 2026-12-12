use crate::accepted_payloads_view::Reader;
use crate::accepted_results_bridge::start;
use dioxus::prelude::*;
use orkestr_v2_contracts::{
    ledger::QuestionAnchor, AcceptedResult, AcceptedResults, ConversationPost, ExecutionStatus,
    RunUpdate,
};
use orkestr_v2_ui::chat_timeline::{self, Input, Row};
use orkestr_v2_ui::{
    accepted_payloads::{adds_work, Answer, HINT_AFTER_MS},
    accepted_results::{next_chat_page, refresh_cursor, valid_page, CHAT_PAGES},
    execution::Execution,
    live_answer::{LiveAnswer, MessageKind},
    message_file_refs, run_updates,
    session_scope::SessionScope,
};
use serde_json::{json, Value};
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};

/// The current run, for the answer drawn below the settled messages.
#[derive(Clone, PartialEq)]
pub struct LiveContext {
    pub status: Option<ExecutionStatus>,
    pub csrf: String,
    pub execution: Signal<Execution>,
}

#[component]
pub fn AcceptedReplies(
    id: String,
    #[props(default)] messages: Vec<Input>,
    #[props(default)] posts: Vec<ConversationPost>,
    /// Every interim update of the chat's runs (owner decision 2026-11-18):
    /// each is its own message, marked Update.
    #[props(default)]
    updates: Vec<RunUpdate>,
    #[props(default)] update: Option<Signal<i64>>,
    #[props(default)] inline: bool,
    /// The input page has yet to establish the lower bound for run updates.
    #[props(default)]
    opening: bool,
    #[props(default)] live: Option<LiveContext>,
    /// Receives the files of the shown messages, newest first (the Files
    /// panel's "In this chat", ORK-809).
    #[props(default)]
    files: Option<Signal<Vec<orkestr_v2_ui::chat_files::ChatFile>>>,
    #[props(default)] question_anchor: Option<QuestionAnchor>,
    session_scope: Signal<SessionScope>,
    onexpired: EventHandler<()>,
) -> Element {
    let owner = session_scope.read().generation();
    let mut mounted = use_signal(|| true);
    let mut channel = use_signal(|| None::<document::Eval>);
    let mut question_channel = use_signal(|| None::<document::Eval>);
    let mut after = use_signal(|| 0_i64);
    let mut reload = use_signal(|| 0_u64);
    let mut page = use_signal(|| None::<AcceptedResults>);
    let mut collected = use_signal(BTreeMap::<i64, AcceptedResult>::new);
    let silent = use_signal(BTreeSet::<i64>::new);
    let mut answer = use_signal(LiveAnswer::default);
    let revision = use_hook(|| Rc::new(Cell::new(0_i64)));
    let read_ticket = use_hook(|| Rc::new(Cell::new(0_u64)));
    let mut notice = use_signal(String::new);
    let mut busy = use_signal(|| false);
    let mut window_start = use_signal(|| None::<i64>);
    let now = crate::message_time_view::use_now();
    let times = crate::message_time_view::use_message_times(id.clone(), window_start);
    // Answer texts (ORK-797): read in batches, kept for the page, never polled.
    let loaded = use_signal(|| 0_u64);
    let failed = use_signal(BTreeSet::<String>::new);
    let mut reading = use_signal(Vec::<AcceptedResult>::new);
    let payload_channel = use_signal(|| None::<document::Eval>);
    let reader = Reader {
        generation: owner,
        mounted,
        session_scope,
        channel: payload_channel,
        loaded,
        failed,
        silent,
        answer,
        onexpired,
    };
    use_drop(move || {
        mounted.set(false);
        if let Some(eval) = channel.read().as_ref() {
            let _ = eval.send(json!({"stop":true}));
        }
        if let Some(eval) = question_channel.read().as_ref() {
            let _ = eval.send(json!({"stop":true}));
        }
        reader.stop();
    });
    let reader_id = id.clone();
    use_resource(move || {
        let rows = reading();
        let conversation = reader_id.clone();
        async move {
            if !rows.is_empty() {
                reader.read(conversation, rows).await;
            }
        }
    });
    let read_id = id.clone();
    use_resource(move || {
        let fallback = after();
        let _ = reload();
        let accepted = update.map_or(0, |view| view());
        let is_live = inline && accepted > revision.get();
        let newest_shown = collected.peek().keys().next_back().copied();
        let cursor = refresh_cursor(newest_shown, is_live, fallback);
        if is_live {
            revision.set(accepted);
        }
        let ticket = read_ticket.get() + 1;
        read_ticket.set(ticket);
        let read_ticket = read_ticket.clone();
        let id = read_id.clone();
        async move {
            if let Some(old) = channel.peek().as_ref() {
                let _ = old.send(json!({"stop":true}));
            }
            busy.set(true);
            notice.set("Loading accepted replies…".into());
            let mut cursor = cursor;
            let mut pages = CHAT_PAGES;
            // Opening the chat (or Refresh) reads the newest replies first,
            // not every page from the start; anything newer arrives live.
            if inline && cursor == 0 {
                let wanted = || {
                    mounted()
                        && session_scope.read().is_current(owner)
                        && read_ticket.get() == ticket
                };
                let newest = crate::accepted_results_newest::read(&id, channel, &wanted).await;
                if !wanted() {
                    return;
                }
                if let Some(rows) = newest {
                    if chat_timeline::merge_replies(&mut collected.write(), &rows).is_ok() {
                        cursor = collected.peek().keys().next_back().copied().unwrap_or(0);
                        pages = 0;
                    }
                }
            }
            for _ in 0..pages {
                let eval = start(json!({"conversation":id,"after":cursor.to_string()}), false);
                channel.set(Some(eval));
                let result = eval.join::<Value>().await;
                if !mounted()
                    || !session_scope.read().is_current(owner)
                    || read_ticket.get() != ticket
                {
                    return;
                }
                channel.set(None);
                match result {
                    Ok(value) if value["status"] == 200 => {
                        match serde_json::from_str::<AcceptedResults>(
                            value["text"].as_str().unwrap_or(""),
                        ) {
                            Ok(results) if valid_page(&results, &id, cursor) => {
                                notice.set(
                                    if results.results.is_empty() {
                                        "No accepted replies on this page."
                                    } else {
                                        "Replies you explicitly accepted."
                                    }
                                    .into(),
                                );
                                if inline
                                    && chat_timeline::merge_replies(
                                        &mut collected.write(),
                                        &results.results,
                                    )
                                    .is_err()
                                {
                                    notice.set(
                                        "Accepted reply identity changed. Reload history.".into(),
                                    );
                                    break;
                                }
                                let next = next_chat_page(&results, inline, cursor);
                                if !is_live {
                                    page.set(Some(results));
                                }
                                match next {
                                    Some(next) => cursor = next,
                                    None => break,
                                }
                            }
                            _ => {
                                notice.set(
                                    "Accepted replies could not be verified. Refresh to retry."
                                        .into(),
                                );
                                break;
                            }
                        }
                    }
                    Ok(value) if matches!(value["status"].as_u64(), Some(401 | 403)) => {
                        onexpired.call(());
                        break;
                    }
                    _ => {
                        notice.set("Accepted replies unavailable. Refresh to retry.".into());
                        break;
                    }
                }
            }
            busy.set(false);
        }
    });
    // A card can refer to an answer older than the inline history limit.
    // Fetch its one bounded page without moving the live transcript cursor.
    let focus_id = id.clone();
    let question = use_resource(use_reactive((&question_anchor,), move |(target,)| {
        let id = focus_id.clone();
        async move {
            if let Some(old) = question_channel.peek().as_ref() {
                let _ = old.send(json!({"stop":true}));
            }
            let target = target?;
            let cursor = target.acceptance_sequence - 1;
            let eval = start(json!({"conversation":id,"after":cursor.to_string()}), false);
            question_channel.set(Some(eval));
            let result = eval.join::<Value>().await;
            if !mounted() || !session_scope.read().is_current(owner) {
                return None;
            }
            question_channel.set(None);
            let row = match result {
                Ok(value) if value["status"] == 200 => {
                    serde_json::from_str::<AcceptedResults>(value["text"].as_str().unwrap_or(""))
                        .ok()
                        .filter(|page| valid_page(page, &id, cursor))
                        .and_then(|page| {
                            page.results.into_iter().find(|row| {
                                row.acceptance_sequence == target.acceptance_sequence
                                    && row.completion_event_id == target.completion_event_id
                            })
                        })
                }
                Ok(value) if matches!(value["status"].as_u64(), Some(401 | 403)) => {
                    onexpired.call(());
                    None
                }
                _ => None,
            };
            Some((target, row))
        }
    }));
    let next = page.read().as_ref().and_then(|p| p.next_after_sequence);
    let mut results: Vec<AcceptedResult> = if inline {
        collected.read().values().cloned().collect()
    } else {
        page.read()
            .as_ref()
            .map(|p| p.results.clone())
            .unwrap_or_default()
    };
    let question = question()
        .flatten()
        .filter(|(target, _)| Some(target) == question_anchor.as_ref());
    if let Some((_, Some(row))) = &question {
        if !results
            .iter()
            .any(|current| current.acceptance_sequence == row.acceptance_sequence)
        {
            results.push(row.clone());
        }
    }
    let _ = loaded();
    let answers = crate::accepted_payloads_view::answers(owner, &id, &results, &failed.read());
    // Updates from the oldest input on screen (an older one belongs to a turn
    // whose question is not loaded); never a reply's own text.
    let from = (inline && !opening).then(|| messages.iter().map(|m| m.sequence).min().unwrap_or(0));
    let shown_updates = run_updates::shown(&updates, &results, from);
    let reader_rows: Vec<AcceptedResult> =
        shown_updates.iter().map(run_updates::reader_row).collect();
    let mut payload_rows = results.clone();
    payload_rows.extend(reader_rows.iter().cloned());
    let plan_id = id.clone();
    use_effect(use_reactive((&payload_rows,), move |(rows,)| {
        let todo = reader.plan(&plan_id, &rows);
        if adds_work(&reading.peek(), &todo) {
            reading.set(todo);
        }
    }));
    let update_answers =
        crate::accepted_payloads_view::answers(owner, &id, &reader_rows, &failed.read());
    let rows = chat_timeline::ordered_with_updates(&messages, &results, &posts, &shown_updates);
    let loaded_targets = rows.as_ref().map_or_else(
        |_| BTreeMap::new(),
        |rows| {
            crate::reply_quote_view::loaded_targets(rows, &silent.read(), &answers, &update_answers)
        },
    );
    let focused = question_anchor.as_ref().and_then(|target| {
        let id = target.completion_event_id.to_string();
        loaded_targets.contains_key(&id).then_some(id)
    });
    use_effect(use_reactive((&focused,), move |(target,)| {
        if let Some(target) = target {
            crate::reply_quote_view::focus(&target);
        }
    }));
    let question_unavailable = focused.is_none()
        && question.as_ref().is_some_and(|(target, row)| {
            row.as_ref()
                .is_none_or(|row| row.payload_removed || row.payload_id.is_none())
                || matches!(
                    answers.get(&target.acceptance_sequence),
                    Some(Answer::Failed | Answer::Read(_))
                )
        });
    let decision_anchor = question.as_ref().and_then(|(target, row)| {
        let row = row.as_ref()?;
        (!row.payload_removed && row.payload_id.is_some()).then_some(target)
    });
    // Every file of the shown messages: the owner's attachments and the
    // files of each answer whose text the chat has read.
    let shown_files = match (&rows, files.is_some()) {
        (Ok(rows), true) => {
            let silent_rows = silent.read();
            orkestr_v2_ui::chat_files::newest_first(
                rows.iter()
                    .filter(|row| !row.is_notice() && !row.is_silenced(&silent_rows))
                    .filter_map(|row| match row {
                        Row::Input(input) if !input.revisions.deleted => Some((
                            row.sequence(),
                            if input.actor == "owner" {
                                "You".to_string()
                            } else {
                                input.actor.clone()
                            },
                            input.text.as_str(),
                        )),
                        Row::Reply(reply) if !reply.payload_removed => {
                            match answers.get(&reply.acceptance_sequence) {
                                Some(Answer::Read(Some(text))) => {
                                    Some((row.sequence(), "Assistant".to_string(), text.as_str()))
                                }
                                _ => None,
                            }
                        }
                        _ => None,
                    }),
            )
        }
        _ => Vec::new(),
    };
    use_effect(use_reactive((&files, &shown_files), move |(sink, list)| {
        if let Some(mut sink) = sink {
            if *sink.peek() != list {
                sink.set(list);
            }
        }
    }));
    // Times start just before the oldest row on screen (none while empty).
    let first = orkestr_v2_ui::message_time::times_after(
        rows.as_ref()
            .ok()
            .and_then(|r| r.first().map(|row| row.sequence())),
    );
    if *window_start.peek() != first {
        window_start.set(first);
    }
    let status_now = live.as_ref().and_then(|live| live.status.clone());
    use_effect(use_reactive((&status_now,), move |(status,)| {
        let ended = status.and_then(|status| answer.peek().newly_unanswered(&status));
        if let Some(run) = ended {
            answer.write().unanswered(&run);
        }
    }));
    let working = status_now
        .as_ref()
        .filter(|status| status.run_id.is_some())
        .and_then(|status| orkestr_v2_ui::live_answer::working_line(status.phase));
    let times_now = times.read();
    let input_csrf = live.as_ref().map(|context| context.csrf.clone());
    let task_state =
        try_use_context::<crate::task_controller::ThreadTaskState>().filter(|_| inline);
    let task_entries: Vec<_> = task_state
        .and_then(|_| rows.as_ref().ok())
        .into_iter()
        .flatten()
        .filter(|row| !row.is_silenced(&silent.read()))
        .filter_map(|row| {
            let text = match row {
                Row::Reply(reply) => answers.get(&reply.acceptance_sequence),
                Row::Update(update) => update_answers.get(&update.sequence),
                _ => None,
            };
            crate::task_chips::timeline_entry(row, text, &times_now).map(|entry| (row.key(), entry))
        })
        .collect();
    let task_lookup = crate::task_chips::use_message_tasks(
        id.clone(),
        task_state,
        &task_entries
            .iter()
            .map(|(_, entry)| entry.clone())
            .collect::<Vec<_>>(),
    );
    let task_entries: BTreeMap<_, _> = task_entries.into_iter().collect();
    rsx! { section { class: if inline { "chat-transcript" } else { "accepted-history" }, "aria-label":"Accepted replies",
        if !inline { h2 { "Accepted replies" } }
        if question_unavailable { p { role: "status", "The original question is unavailable in this thread." } }
        if let Ok(rows) = rows {
            if inline && !opening && rows.is_empty() && !busy() { p { class: "empty-conversation", "Start a conversation. Your messages and accepted replies will appear here." } }
            ol { class: if inline { "chat-messages" } else { "messages" },
                for (row, anchor, can_reply) in rows.into_iter()
                    .filter(|row| !row.is_silenced(&silent.read()) && !row.is_silent_notice())
                    .map(|row| {
                        let quote_id = row.quote_id();
                        let can_reply = inline && loaded_targets.contains_key(&quote_id);
                        let anchor = can_reply.then(|| crate::reply_quote_view::anchor(&quote_id));
                        (row, anchor, can_reply)
                    })
                {
                    li { key: "{row.key()}", class: match &row { _ if row.is_notice() => "revision-notice-row", Row::Input(_) => "user-message", Row::Reply(_) => "assistant-message", Row::Post(_) => "assistant-message post-message", Row::Update(_) => "assistant-message update-message" },
                        id: anchor, tabindex: can_reply.then_some("-1"), "data-replyable": "{can_reply}",
                        match &row {
                            Row::Input(input) => rsx! { crate::chat_input_view::ChatInput {
                                input: input.clone(), id: id.clone(), inline, csrf: input_csrf.clone(), session_scope, onexpired,
                                quote_target: input.reply_to.as_ref().and_then(|quote| chat_timeline::loaded_quote_target(quote, &loaded_targets)).map(str::to_owned)
                            } },
                            Row::Reply(reply) => rsx! {
                                AcceptedReply { conversation:id.clone(), row:reply.clone(), session_scope, onexpired, can_reply,
                                    answer: answers.get(&reply.acceptance_sequence).cloned().unwrap_or(Answer::Loading) }
                                if can_reply {
                                    if let (Some(anchor), Some(Answer::Read(Some(text)))) = (
                                        decision_anchor.filter(|target| target.completion_event_id == reply.completion_event_id
                                            && target.acceptance_sequence == reply.acceptance_sequence),
                                        answers.get(&reply.acceptance_sequence),
                                    ) {
                                        crate::ledger_card::AnchoredRequestControls { conversation: id.clone(), anchor: anchor.clone(), source_text: text.clone() }
                                    }
                                }
                            },
                            Row::Post(post) => rsx! { crate::conversation_posts_view::PostBubble { conversation: id.clone(), post: post.clone(), can_reply, onexpired } },
                            Row::Update(update) => rsx! { crate::run_updates_view::UpdateBubble { conversation: id.clone(), update: update.clone(), can_reply,
                                answer: update_answers.get(&update.sequence).cloned().unwrap_or(Answer::Loading), onexpired } },
                        }
                        if let Row::Post(post) = &row {
                            crate::message_time_view::MessageTime { at_ms: post.created_ms, now_ms: now() }
                        } else if let Row::Update(update) = &row {
                            crate::message_time_view::MessageTime { at_ms: update.observed_at_ms, now_ms: now() }
                        } else if let (false, Some(time)) = (row.is_notice(), times_now.get(&row.sequence())) {
                            crate::message_time_view::MessageTime { at_ms: time.at_ms, now_ms: now(), receipts: time.receipts.clone() }
                        }
                        if let (Some(state), Some(entry)) = (task_state, task_entries.get(&row.key())) {
                            crate::task_chips::MessageTaskActions { conversation: id.clone(), entry: entry.clone(), state, lookup: task_lookup }
                        }
                    }
                }
            }
        } else { p { role: "alert", "Conversation order could not be verified. Reload history." } }
        if inline {
            crate::outbox_view::OutboxBubbles { target: orkestr_v2_ui::outbox::Target::Native(id.clone()), shown: messages.iter().map(|m| m.id.clone()).collect::<Vec<_>>(), quote_targets: loaded_targets.clone() }
            // Every update is its own message above; while the run still
            // works, this line says more is coming.
            if let Some(state) = working {
                div { class: "chat-messages live-answer-row",
                    crate::progress_view::LiveBubble { text: None, state }
                }
            }
        }
        if !inline { details { class: "transcript-pages",
            summary { "Reply history pages" }
            p { role:"status", "{notice}" }
            button { disabled:busy(), onclick:move |_|{after.set(0);reload+=1;}, "Refresh accepted replies" }
            button { disabled:busy()||next.is_none(), onclick:move |_|{if let Some(cursor)=next{after.set(cursor);}}, "Next 20 accepted replies" }
        } }
    } }
}

/// The small "Update" / "Final" mark beside the author of an assistant message.
#[component]
pub fn KindLabel(kind: MessageKind) -> Element {
    rsx! { span { class: "message-kind message-kind-{kind.slug()}", "{kind.label()}" } }
}

#[component]
fn AcceptedReply(
    conversation: String,
    row: AcceptedResult,
    can_reply: bool,
    /// What the chat has read for this reply (ORK-797). Text once read stays.
    answer: Answer,
    session_scope: Signal<SessionScope>,
    onexpired: EventHandler<()>,
) -> Element {
    let waiting = answer == Answer::Loading && !row.payload_removed && row.payload_id.is_some();
    // A quiet hint, and only when no text has come for a few seconds.
    let mut slow = use_signal(|| false);
    let waited = use_hook(|| waiting);
    use_future(move || async move {
        if waited {
            crate::transport::sleep(HINT_AFTER_MS).await;
            slow.set(true);
        }
    });
    let notice = if row.payload_removed || answer == Answer::Read(None) {
        "Answer text removed."
    } else if row.payload_id.is_none() {
        "No text was recorded for this answer."
    } else if answer == Answer::Failed {
        "This answer could not be loaded."
    } else {
        ""
    };
    let shown = match &answer {
        Answer::Read(Some(text))
            if !row.payload_removed && !orkestr_v2_ui::payload::silent_assistant_reply(text) =>
        {
            Some(text.clone())
        }
        _ => None,
    };
    let reply_conversation = conversation.clone();
    let payload_id = row
        .payload_id
        .as_ref()
        .map(ToString::to_string)
        .unwrap_or_default();
    rsx! { article {
        "data-run-id": "{row.run_id}",
        "data-completion-event-id": "{row.completion_event_id}",
        "data-acceptance-event-id": "{row.acceptance_event_id}",
        "data-payload-id": "{payload_id}",
        "data-message-kind": "final",
        strong { "Assistant" }
        // An accepted reply is its run's answer, never an interim update.
        KindLabel { kind: MessageKind::Final }
        span { class: "reply-state", "{notice}" }
        if waiting && slow() { span { class: "reply-loading", role: "status", "aria-label": "Loading answer" } }
        if let Some(text) = shown {
            {
                let display = message_file_refs::display_text(&text);
                let files = message_file_refs::references(&text);
                rsx! {
                    div { class: "accepted-output", "data-accepted-output": "true",
                        crate::rich_text_view::RichText { text: display.clone(), attachments: !files.is_empty() }
                        if !files.is_empty() {
                            crate::message_files_view::MessageFiles { key: "files-{row.completion_event_id}", conversation: reply_conversation.clone(), message: row.completion_event_id.to_string(), files, session_scope }
                        }
                    }
                    crate::message_actions_view::MessageMenu { message_id: row.completion_event_id.to_string(),
                        copy: Some(display.clone()),
                        reply: can_reply.then(|| crate::message_actions_view::ReplyTarget { draft_key: reply_conversation.clone(), composer: "composer".into(), author: chat_timeline::QuoteAuthor::Assistant, text: display }),
                        onexpired }
                }
            }
        }
    } }
}
