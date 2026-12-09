use super::{
    tests_binding::{choice, link, pass, responses},
    tests_fixture::*,
    *,
};
use orkestr_v2_contracts::{InputAuthor, MessageInput, ReplyTo};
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

async fn admit(
    lab: &Lab,
    key: &str,
    text: &str,
    items: &[(i64, i64)],
    quoted: bool,
    author: InputAuthor,
    credential: &str,
) -> Uuid {
    // The string presented to the agent stays intact, including relay context.
    let input = MessageInput {
        client_message_id: key.into(),
        text: format!("[WhatsApp: Example]\n\nOwner: {text}"),
    };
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
    tokio::time::sleep(Duration::from_millis(5)).await;
    lab.store()
        .admit_authenticated_with_reply_context(
            credential,
            lab.case.owner(),
            &lab.c,
            &input,
            quote.as_ref(),
            None,
            None,
            Some(author),
            None,
            Some(evidence),
        )
        .await
        .unwrap()
        .receipt
        .message_id
        .0
}

async fn owner_reply(lab: &Lab, key: &str, text: &str, items: &[(i64, i64)], quote: bool) -> Uuid {
    admit(
        lab,
        key,
        text,
        items,
        quote,
        InputAuthor::Owner,
        lab.case.token(),
    )
    .await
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
