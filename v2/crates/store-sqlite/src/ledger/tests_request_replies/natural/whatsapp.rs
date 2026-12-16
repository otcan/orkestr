use super::*;

fn number(request: &RequestRef) -> i64 {
    parse_request_ref(&request.short_ref).unwrap()
}

fn delivered(key: &str, words: &str, number: i64, revision: i64) -> MessageRequest {
    MessageRequest {
        client_message_id: key.into(),
        text: format!("[WhatsApp: Synthetic thread]\n\nOwner: {words}"),
        reply_to: Some(ReplyTo {
            message_id: Some("synthetic-delivered-provider-message".into()),
            author: Some("Orkestr".into()),
            text: "A clipped excerpt of the delivered question".into(),
            sent_at: None,
            is_own_reply: true,
            unavailable: false,
        }),
        author: Some(InputAuthor::Owner),
        owner_input_source: None,
        expected_provider_generation: None,
        continuation_source_run_id: None,
        retry_of: None,
        whatsapp_ledger_reply: Some(WhatsappLedgerReply {
            text: words.into(),
            items: vec![WhatsappLedgerItem { number, revision }],
            quoted: true,
        }),
    }
}

#[tokio::test]
async fn natural_whatsapp_answer_uses_verified_delivered_revision_before_ack() {
    let lab = Lab::new().await;
    let task = lab.task("synthetic-address").await;
    let request = lab
        .agent("publish", publish(ask("address", Some(task))))
        .await
        .unwrap()
        .request
        .unwrap();
    let input = delivered(
        "synthetic-answer",
        "Example street 1",
        number(&request),
        request.revision,
    );
    let (message, duplicate) = admit(&lab, lab.case.adapter(), input.clone()).await;
    assert!(!duplicate);
    assert_eq!(responses(&lab, message).await, 1);
    let detail = lab.detail(task).await;
    assert_eq!(detail.requests[0].state, RequestState::Satisfied);
    assert_eq!(detail.responses[0].channel, LedgerChannel::Whatsapp);
    assert_eq!(detail.responses[0].value, text("Example street 1"));
    assert_eq!(detail.responses[0].source_message_id, Some(message));
    assert_eq!(detail.continuations.len(), 1);
    assert_eq!(detail.continuations[0].state, ContinuationState::Carried);
    assert_eq!(detail.continuations[0].message_id, Some(message));
    assert_eq!(pass(lab.store()).await, 0);
    assert_eq!(
        admit(&lab, lab.case.adapter(), input).await,
        (message, true)
    );
    assert_eq!(responses(&lab, message).await, 1);
    assert_eq!(clarifications(&lab).await, 0);
    lab.finish().await;
}

#[tokio::test]
async fn whatsapp_reminder_needs_an_answer_to_the_current_delivered_revision() {
    let lab = Lab::new().await;
    let draft = RequestOpen {
        blocking: false,
        ..ask("address", None)
    };
    let original = lab.open("reminder-original", draft.clone()).await;
    let revised = lab
        .open(
            "reminder-revised",
            RequestOpen {
                question: "Which office address goes on the report?".into(),
                ..draft
            },
        )
        .await;
    let (store, browser, owner) = (lab.store(), lab.case.browser(), lab.case.owner());
    store
        .ledger_enroll(browser, owner, &lab.c, false)
        .await
        .unwrap();
    for (key, words, revision) in [
        ("reminder-old", "Example street 1", original.revision),
        ("reminder-clarify", "Which report?", revised.revision),
        ("reminder-answer", "Example street 2", revised.revision),
    ] {
        let input = delivered(key, words, number(&revised), revision);
        let (message, _) = admit(&lab, lab.case.adapter(), input).await;
        let needs = store.ledger_needs_you(browser, owner).await.unwrap();
        assert_eq!(needs.total, u64::from(key != "reminder-answer"), "{key}");
        assert_eq!(responses(&lab, message).await, 0);
    }
    lab.finish().await;
}

#[tokio::test]
async fn whatsapp_cannot_upgrade_a_delivered_revision_or_borrow_browser_provenance() {
    let lab = Lab::new().await;
    let opened = lab
        .agent("publish", publish(approval("send", None, 'a')))
        .await
        .unwrap()
        .request
        .unwrap();
    let changed = lab
        .agent("revise", publish(approval("send", None, 'b')))
        .await
        .unwrap()
        .request
        .unwrap();
    let stale = delivered("stale-delivery", "yes", number(&opened), opened.revision);
    let (message, _) = admit(&lab, lab.case.adapter(), stale.clone()).await;
    assert_eq!(responses(&lab, message).await, 0);
    assert_eq!(clarifications(&lab).await, 1);
    assert_eq!(
        admit(&lab, lab.case.adapter(), stale).await,
        (message, true)
    );
    assert_eq!(clarifications(&lab).await, 1);
    let mut mismatched = delivered(
        "mismatched-words",
        "yes",
        number(&changed),
        changed.revision,
    );
    mismatched.text = "[WhatsApp: Synthetic thread]\n\nOwner: Do not proceed".into();
    let (message, _) = admit(&lab, lab.case.adapter(), mismatched).await;
    assert_eq!(responses(&lab, message).await, 0);
    assert_eq!(clarifications(&lab).await, 2);
    for (key, author) in [
        ("browser", InputAuthor::Owner),
        ("worker", InputAuthor::V1Agent),
    ] {
        let mut input = delivered(key, "yes", number(&changed), changed.revision);
        input.author = Some(author);
        input.owner_input_source = Some(OwnerInputSource::WhatsappAdapter);
        let credential = if key == "browser" {
            lab.case.browser()
        } else {
            lab.case.adapter()
        };
        let (message, _) = admit(&lab, credential, input).await;
        assert_eq!(responses(&lab, message).await, 0);
    }
    assert_eq!(
        context(&lab, opened.id).await.item.request.state,
        RequestState::Open
    );
    let accepted = delivered(
        "current-delivery",
        "yes",
        number(&changed),
        changed.revision,
    );
    let (message, _) = admit(&lab, lab.case.adapter(), accepted).await;
    assert_eq!(responses(&lab, message).await, 1);
    let answer = context(&lab, opened.id).await.item.request.answer.unwrap();
    assert_eq!(answer.request_revision, changed.revision);
    assert!(matches!(answer.value,
        ResponseValue::Approval { action_digest, .. } if action_digest == "b".repeat(64)));
    lab.finish().await;
}

#[tokio::test]
async fn delivered_reply_cannot_approve_when_its_canonical_source_is_gone() {
    let lab = Lab::new().await;
    let request = lab
        .agent("publish", publish(approval("send", None, 'a')))
        .await
        .unwrap()
        .request
        .unwrap();
    let source = context(&lab, request.id).await.source.unwrap().reference.id;
    sqlx::query("DELETE FROM conversation_posts WHERE id=?")
        .bind(source.to_string())
        .execute(&lab.store().pool)
        .await
        .unwrap();
    let input = delivered("source-gone", "yes", number(&request), request.revision);
    let (message, _) = admit(&lab, lab.case.adapter(), input).await;
    assert_eq!(responses(&lab, message).await, 0);
    assert_eq!(
        context(&lab, request.id).await.item.request.state,
        RequestState::Open
    );
    assert_eq!(clarifications(&lab).await, 1);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_continuations").await,
        0
    );
    lab.finish().await;
}
