use super::*;

#[tokio::test]
async fn only_a_scoped_chat_answer_hides_an_optional_reminder() {
    let lab = Lab::new().await;
    let blocking = lab
        .agent("publish-blocking", publish(ask("format", None)))
        .await
        .unwrap()
        .request
        .unwrap();
    let optional = lab
        .agent(
            "publish-optional",
            publish(RequestOpen {
                blocking: false,
                ..ask("title", None)
            }),
        )
        .await
        .unwrap()
        .request
        .unwrap();
    let unrelated = lab
        .open(
            "another-optional",
            RequestOpen {
                blocking: false,
                ..ask("date", None)
            },
        )
        .await;
    let optional_source = context(&lab, optional.id)
        .await
        .source
        .unwrap()
        .reference
        .id;
    let blocking_source = context(&lab, blocking.id)
        .await
        .source
        .unwrap()
        .reference
        .id;
    let (store, browser, owner) = (lab.store(), lab.case.browser(), lab.case.owner());
    super::super::web(&lab, browser, "Stop", true).await;
    let after_unrelated = store.ledger_needs_you(browser, owner).await.unwrap();
    assert_eq!(after_unrelated.total, 3);

    // Keep the requests open so this exercises visibility without the binder
    // recording responses to the quotes.
    store
        .ledger_enroll(browser, owner, &lab.c, false)
        .await
        .unwrap();
    admit(
        &lab,
        browser,
        quote_request(
            &Uuid::new_v4().to_string(),
            "Which title did you suggest?",
            optional_source,
        ),
    )
    .await;
    admit(
        &lab,
        browser,
        quote_request(&Uuid::new_v4().to_string(), "Plain text", blocking_source),
    )
    .await;
    let before = store.ledger_needs_you(browser, owner).await.unwrap();
    assert_eq!(before.total, 3);

    admit(
        &lab,
        browser,
        quote_request(
            &Uuid::new_v4().to_string(),
            "Use the sample report",
            optional_source,
        ),
    )
    .await;
    let after = store.ledger_needs_you(browser, owner).await.unwrap();
    assert_eq!(after.total, 2);
    assert_eq!(after.by_conversation[&lab.c.to_string()], 2);
    assert_eq!(
        after
            .items
            .iter()
            .map(|item| item.request.id)
            .collect::<Vec<_>>(),
        [blocking.id, unrelated.id]
    );
    let overview = store.ledger_overview(browser, owner).await.unwrap();
    assert_eq!(u64::from(overview.open_requests), after.total);
    assert_eq!(
        overview
            .needs_you
            .iter()
            .map(|item| item.request.id)
            .collect::<Vec<_>>(),
        [blocking.id, unrelated.id]
    );
    assert_eq!(
        context(&lab, optional.id).await.item.request.state,
        RequestState::Open
    );
    assert_eq!(lab.count("SELECT count(*) FROM ledger_responses").await, 0);
    lab.finish().await;
}
