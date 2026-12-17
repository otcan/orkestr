use super::{
    tests_binding::{choice, link, pass, responses},
    tests_fixture::*,
    *,
};
use orkestr_v2_contracts::{InputAuthor, MessageRequest, OwnerInputSource, ReplyTo};
use std::time::Duration;

async fn footer(lab: &Lab, text: &str) -> Option<WhatsappLedgerFooter> {
    lab.store()
        .ledger_whatsapp_footer(lab.case.token(), lab.case.owner(), &lab.c, text)
        .await
        .unwrap()
}

#[tokio::test]
async fn footer_counts_open_requests_and_keeps_stable_numbers_and_question_dedupe() {
    let lab = Lab::new().await;
    assert!(footer(&lab, "Finished.").await.is_none());
    let closed = lab.open("first", ask("code", None)).await;
    let approval = lab.open("second", approval("publish", None, 'a')).await;
    assert!(footer(&lab, "R-1 and r-2 are open.").await.is_none());
    assert!(footer(&lab, "R-1 and **Which VALUE** for publish?")
        .await
        .is_none());
    lab.owner(
        "close-first",
        LedgerCommand::RequestCancel(RequestCancel {
            request_id: closed.id,
            reason: None,
            expected_request_revision: None,
        }),
    )
    .await
    .unwrap();
    let picked = lab.open("third", choice("mode", None)).await;
    let info = lab.open("fourth", ask("address", None)).await;
    lab.open("fifth", ask("format", None)).await;
    let rendered = footer(&lab, "Ready for review.").await.unwrap();
    assert_eq!(
        rendered.text,
        "—\n*Needs you here (4)*\n2 · Which value for publish? Reply 2 yes / 2 no\n3 · Which value for mode? Reply 3 a (Benchmark) / 3 b (Robustness)\n4 · Which value for address? Reply 4 + answer\nAll open: app.orkestr.de › Needs you"
    );
    assert_eq!(
        rendered
            .items
            .iter()
            .map(|item| item.number)
            .collect::<Vec<_>>(),
        [2, 3, 4]
    );
    let deduped = footer(&lab, "R-2. Which value for **mode**?")
        .await
        .unwrap();
    assert_eq!(
        deduped
            .items
            .iter()
            .map(|item| item.number)
            .collect::<Vec<_>>(),
        [4, 5]
    );
    assert_eq!(deduped.items[0].revision, info.revision);
    assert_eq!(
        (approval.short_ref.as_str(), picked.short_ref.as_str()),
        ("R-2", "R-3")
    );
    let other = lab.case.conversation("Unenrolled").await;
    assert!(lab
        .store()
        .ledger_whatsapp_footer(lab.case.token(), lab.case.owner(), &other, "Done.")
        .await
        .unwrap()
        .is_none());
    lab.store()
        .ledger_enroll(lab.case.browser(), lab.case.owner(), &lab.c, false)
        .await
        .unwrap();
    assert!(footer(&lab, "Done.").await.is_none());
    lab.finish().await;
}

#[tokio::test]
async fn direction_and_recovery_only_link_to_the_web() {
    let lab = Lab::new().await;
    let direction = |key| RequestOpen {
        request_kind: RequestKind::Direction,
        blocking: key == "direction",
        ..ask(key, None)
    };
    lab.open("direction", direction("direction")).await;
    lab.open("held", direction("answer-held:example")).await;
    lab.open("cut", direction("answer-cut:example")).await;
    let footer = footer(&lab, "The draft is saved.").await.unwrap();
    assert!(footer.items.is_empty());
    assert_eq!(
        footer.text,
        "—\n*Needs you here (3)*\nAll open: app.orkestr.de › Needs you"
    );
    lab.finish().await;
}

pub(super) fn footer_request(
    key: &str,
    text: &str,
    items: &[(i64, i64)],
    quoted: bool,
    author: InputAuthor,
    source: Option<OwnerInputSource>,
) -> MessageRequest {
    let quote = quoted.then(|| ReplyTo {
        message_id: Some("example-provider-id".into()),
        author: Some("Orkestr".into()),
        sent_at: None,
        text: "A clipped excerpt without the footer.".into(),
        is_own_reply: true,
        unavailable: false,
    });
    let evidence = WhatsappLedgerReply {
        text: text.into(),
        items: items
            .iter()
            .map(|&(number, revision)| WhatsappLedgerItem { number, revision })
            .collect(),
        quoted,
    };
    MessageRequest {
        client_message_id: key.into(),
        text: format!("[WhatsApp: Example]\n\nOwner: {text}"),
        reply_to: quote,
        expected_provider_generation: None,
        continuation_source_run_id: None,
        author: Some(author),
        retry_of: None,
        owner_input_source: source,
        whatsapp_ledger_reply: Some(evidence),
    }
}

pub(super) async fn admit_request(lab: &Lab, credential: &str, request: MessageRequest) -> Uuid {
    tokio::time::sleep(Duration::from_millis(5)).await;
    lab.store()
        .admit_message_request(credential, lab.case.owner(), &lab.c, request, None)
        .await
        .unwrap()
        .receipt
        .message_id
        .0
}

pub(super) async fn admit(
    lab: &Lab,
    key: &str,
    text: &str,
    items: &[(i64, i64)],
    quoted: bool,
    author: InputAuthor,
    credential: &str,
) -> Uuid {
    admit_request(
        lab,
        credential,
        footer_request(key, text, items, quoted, author, None),
    )
    .await
}

pub(super) async fn owner_reply(
    lab: &Lab,
    key: &str,
    text: &str,
    items: &[(i64, i64)],
    quote: bool,
) -> Uuid {
    admit(
        lab,
        key,
        text,
        items,
        quote,
        InputAuthor::Owner,
        lab.case.adapter(),
    )
    .await
}

#[tokio::test]
async fn request_link_refuses_an_old_whatsapp_footer_and_accepts_the_new_revision() {
    let lab = Lab::new().await;
    let task = lab.task("synthetic-footer-task").await;
    let draft = approval("synthetic-footer-approval", None, 'a');
    let opened = lab.open("open-footer-request", draft.clone()).await;
    let source = format!("{} {}", opened.short_ref, draft.question);
    lab.case
        .finish_turn_with_parts(&lab.c, "publish-footer-request", &[&source])
        .await;
    let snapshot = lab
        .store()
        .ledger_needs_you(lab.case.browser(), lab.case.owner())
        .await
        .unwrap();
    let old_message = lab
        .message("before-link", "R-1 approve", Some(InputAuthor::Owner))
        .await;
    let linked = lab
        .owner(
            "attach-footer-request",
            LedgerCommand::RequestLinkTask(RequestLinkTask {
                request_id: opened.id,
                expected_request_revision: opened.revision,
                task_id: task,
                expected_task_revision: lab.detail(task).await.task.revision,
                expected_action_digest: draft.action.map(|action| action.digest),
                source: snapshot.items[0].question_anchor.clone(),
            }),
        )
        .await
        .unwrap()
        .request
        .unwrap();
    let old_footer = owner_reply(
        &lab,
        "old-footer-after-link",
        "1 yes",
        &[(1, opened.revision)],
        true,
    )
    .await;
    assert_eq!(pass(lab.store()).await, 2);
    assert_eq!(responses(&lab, old_footer).await, 0);
    let detail = lab.detail(task).await;
    assert_eq!(detail.requests[0].state, RequestState::Open);
    assert_eq!(detail.responses.len(), 1);
    assert_eq!(detail.responses[0].source_message_id, Some(old_message));
    assert_eq!(detail.responses[0].validation, ResponseValidation::Stale);
    assert!(detail.continuations.is_empty());

    let current = owner_reply(
        &lab,
        "current-footer-after-link",
        "1 yes",
        &[(1, linked.revision)],
        true,
    )
    .await;
    assert_eq!(pass(lab.store()).await, 1);
    let detail = lab.detail(task).await;
    let answer = detail.requests[0].answer.as_ref().unwrap();
    assert_eq!(answer.source_message_id, Some(current));
    assert_eq!(answer.request_revision, linked.revision);
    assert_eq!(detail.continuations.len(), 1);
    assert_eq!(detail.continuations[0].task_id, Some(task));
    assert_eq!(detail.continuations[0].message_id, Some(current));
    lab.finish().await;
}

#[tokio::test]
async fn numbered_and_quoted_forms_record_only_one_owner_response() {
    let lab = Lab::new().await;
    let task = lab.task("draft").await;
    lab.open("approval", approval("draft", Some(task), 'a'))
        .await;
    lab.open("choice", choice("format", Some(task))).await;
    lab.open("information", ask("address", Some(task))).await;
    let yes = owner_reply(&lab, "a1", "1 yes", &[(1, 1)], false).await;
    assert_eq!(owner_reply(&lab, "a1", "1 yes", &[], false).await, yes);
    let repeat = owner_reply(&lab, "a2", "1 yes", &[(1, 1)], false).await;
    let choice = owner_reply(&lab, "b1", "Benchmark", &[(2, 1)], true).await;
    let info = owner_reply(&lab, "c1", "3 42 Example Lane", &[(2, 1), (3, 1)], true).await;
    assert_eq!(pass(lab.store()).await, 4);
    assert_eq!(pass(lab.store()).await, 0);
    assert_eq!(responses(&lab, repeat).await, 0);
    for (message, binding) in [
        (yes, "explicit_ref"),
        (choice, "reply_quote"),
        (info, "reply_quote"),
    ] {
        assert_eq!(responses(&lab, message).await, 1);
        assert_eq!(link(lab.store(), message).await.unwrap().0, binding);
    }
    let detail = lab.detail(task).await;
    assert!(detail
        .requests
        .iter()
        .all(|request| request.state == RequestState::Satisfied));
    assert!(detail
        .responses
        .iter()
        .all(|response| response.channel == LedgerChannel::Whatsapp));
    lab.finish().await;
}

#[tokio::test]
async fn unlisted_wrong_ambiguous_stale_and_unverified_forms_cannot_bind() {
    let lab = Lab::new().await;
    lab.open("approval", approval("draft", None, 'a')).await;
    lab.open("choice", choice("format", None)).await;
    lab.open("information", ask("attendance", None)).await;
    for (i, (text, items, quoted)) in [
        ("3 people are coming", &[(1, 1), (2, 1)][..], false),
        ("99 yes", &[(1, 1)], false),
        ("1 yes please", &[(1, 1)], false),
        ("1 yes?", &[(1, 1)], false),
        ("1 yes / no", &[(1, 1)], false),
        ("2 Benchmark and Robustness", &[(2, 1)], false),
        ("2 yes", &[(2, 1)], false),
        ("2 Benchmark!", &[(2, 1)], false),
        ("2 ", &[(2, 1)], false),
        ("yes", &[(1, 1), (2, 1)], true),
        ("1 yes R-2", &[(1, 1)], true),
        ("1 yes", &[(1, 2)], false),
        ("3 ", &[(3, 1)], false),
    ]
    .into_iter()
    .enumerate()
    {
        owner_reply(&lab, &format!("bad-{i}"), text, items, quoted).await;
    }
    admit(
        &lab,
        "agent",
        "1 yes",
        &[(1, 1)],
        false,
        InputAuthor::V1Agent,
        lab.case.token(),
    )
    .await;
    admit(
        &lab,
        "member",
        "1 yes",
        &[(1, 1)],
        false,
        InputAuthor::Member,
        lab.case.token(),
    )
    .await;
    admit(
        &lab,
        "browser",
        "1 yes",
        &[(1, 1)],
        false,
        InputAuthor::Owner,
        lab.case.browser(),
    )
    .await;
    pass(lab.store()).await;
    assert_eq!(lab.count("SELECT count(*) FROM ledger_responses").await, 0);

    let other = lab.case.conversation("Other").await;
    let of_other = Lab { c: other, ..lab };
    of_other
        .store()
        .ledger_enroll(
            of_other.case.browser(),
            of_other.case.owner(),
            &of_other.c,
            true,
        )
        .await
        .unwrap();
    owner_reply(&of_other, "other", "1 yes", &[(1, 1)], false).await;
    pass(of_other.store()).await;
    assert_eq!(
        of_other
            .count("SELECT count(*) FROM ledger_responses")
            .await,
        0
    );
    of_other.finish().await;
}

#[tokio::test]
async fn numbered_and_quoted_forms_skip_notes_and_inputs_without_adapter_provenance() {
    let lab = Lab::new().await;
    lab.open("address", ask("address", None)).await;
    lab.open("approval", approval("publish", None, 'a')).await;
    let adapter = lab.case.adapter();
    let mut skipped = Vec::new();
    for (index, note) in [
        "[Chat rules v1]",
        "[Note from thread Example]",
        "[Operator note (not typed by Example)]",
        "[Peer note pn-example]",
        "Host tool result for operation example",
    ]
    .iter()
    .enumerate()
    {
        for (answer, reference, quoted) in [("2 yes", 2, false), ("Main street 1", 1, true)] {
            let key = format!("note-{index}-{reference}");
            let words = format!("{note}\n\n{answer}");
            let mut request = footer_request(
                &key,
                answer,
                &[(reference, 1)],
                quoted,
                InputAuthor::Owner,
                Some(OwnerInputSource::WhatsappAdapter),
            );
            // Even apparently valid footer evidence can't give a note authority.
            request.text = format!("[WhatsApp: Example]\n\nOwner: {words}");
            skipped.push(admit_request(&lab, adapter, request).await);
        }
    }
    let unknown = footer_request(
        "unknown",
        "2 yes",
        &[(2, 1)],
        false,
        InputAuthor::Owner,
        None,
    );
    skipped.push(admit_request(&lab, lab.case.browser(), unknown).await);
    let mut note_quote = footer_request(
        "note-quote",
        "yes",
        &[(2, 1)],
        true,
        InputAuthor::Owner,
        Some(OwnerInputSource::WhatsappAdapter),
    );
    note_quote.reply_to.as_mut().unwrap().text = "[Peer note pn-example]\n\nR-2".into();
    skipped.push(admit_request(&lab, adapter, note_quote).await);

    assert_eq!(pass(lab.store()).await, 0);
    for message in skipped {
        assert_eq!(link(lab.store(), message).await, None);
        assert_eq!(responses(&lab, message).await, 0);
    }
    let genuine = owner_reply(&lab, "genuine", "2 yes", &[(2, 1)], false).await;
    assert_eq!(pass(lab.store()).await, 1);
    assert_eq!(responses(&lab, genuine).await, 1);
    lab.finish().await;
}

#[tokio::test]
async fn dispatch_presents_the_original_input_once_as_a_carried_answer() {
    let lab = Lab::new().await;
    let task = lab.task("publish").await;
    lab.open("approve", approval("publish", Some(task), 'a'))
        .await;
    lab.case.finish_turn(&lab.c, "opening").await;
    let before_messages = lab.count("SELECT count(*) FROM messages").await;
    let before_inbox = lab.count("SELECT count(*) FROM reasoning_inbox").await;
    let before_queue = lab
        .count("SELECT count(*) FROM execution_window_queue")
        .await;
    let message = owner_reply(&lab, "approve-yes", "1 yes", &[(1, 1)], false).await;
    assert_eq!(
        responses(&lab, message).await,
        0,
        "dispatch wins the binder race"
    );

    let text = lab.case.start_turn_text(&lab.c, "answer").await;
    let (run, input) = lab.case.running_run(&lab.c).await;
    assert_eq!(input, message);
    assert_eq!(
        text,
        "[WhatsApp: Example]\n\nOwner: 1 yes\n\n[Task ledger: This owner message answered R-1. Use the recorded answer.]"
    );
    let sources: Vec<String> =
        sqlx::query_scalar("SELECT message_id FROM reasoning_inbox WHERE admitted_run_id=?")
            .bind(run.to_string())
            .fetch_all(&lab.store().pool)
            .await
            .unwrap();
    assert_eq!(sources, [message.to_string()]);
    assert_eq!(
        lab.count("SELECT count(*) FROM messages").await,
        before_messages + 1
    );
    assert_eq!(
        lab.count("SELECT count(*) FROM reasoning_inbox").await,
        before_inbox + 1
    );
    assert_eq!(
        lab.count("SELECT count(*) FROM execution_window_queue")
            .await,
        before_queue
    );
    assert_eq!(
        lab.count("SELECT count(*) FROM messages WHERE request_key LIKE 'ledger:%'")
            .await,
        0
    );
    let detail = lab.detail(task).await;
    assert_eq!(detail.continuations.len(), 1);
    assert_eq!(detail.continuations[0].state, ContinuationState::Carried);
    assert_eq!(detail.continuations[0].message_id, Some(message));
    assert_eq!(pass(lab.store()).await, 0);
    assert_eq!(responses(&lab, message).await, 1);
    lab.finish().await;
}

#[tokio::test]
async fn dispatch_keeps_unbound_numeric_prose_plain() {
    let lab = Lab::new().await;
    for (command, key) in [("one", "date"), ("two", "place"), ("three", "attendance")] {
        lab.open(command, ask(key, None)).await;
    }
    lab.case.finish_turn(&lab.c, "opening").await;
    let message = owner_reply(&lab, "ordinary", "3 people are coming", &[(1, 1)], false).await;
    let text = lab.case.start_turn_text(&lab.c, "ordinary").await;
    assert_eq!(text, "[WhatsApp: Example]\n\nOwner: 3 people are coming");
    assert_eq!(lab.case.running_run(&lab.c).await.1, message);
    assert_eq!(responses(&lab, message).await, 0);
    assert_eq!(link(lab.store(), message).await.unwrap().0, "none");
    lab.finish().await;
}

#[tokio::test]
async fn dispatch_binds_earlier_replies_first_and_annotates_a_grouped_quote() {
    let lab = Lab::new().await;
    lab.open("approve", approval("publish", None, 'a')).await;
    lab.open("address", ask("address", None)).await;
    let earlier = lab
        .message("decline", "R-1 decline", Some(InputAuthor::Owner))
        .await;
    let later = owner_reply(&lab, "late-yes", "1 yes", &[(1, 1)], false).await;
    let quote = owner_reply(&lab, "quoted-address", "Example Lane 42", &[(2, 1)], true).await;
    lab.case.finish_turn(&lab.c, "opening").await;
    let text = lab.case.start_turn_text(&lab.c, "grouped").await;
    assert!(text.contains("R-1 decline"));
    assert!(text.contains("Owner: 1 yes"));
    assert_eq!(text.matches("This owner message answered").count(), 1);
    assert!(
        text.contains("Owner: Example Lane 42\n\n[Task ledger: This owner message answered R-2.")
    );
    assert_eq!(responses(&lab, earlier).await, 1);
    assert_eq!(responses(&lab, later).await, 0);
    assert_eq!(responses(&lab, quote).await, 1);
    lab.finish().await;
}
