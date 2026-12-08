//! Reply binding authority (ORK-888): only the owner's own messages, only
//! requests of the same conversation that existed when the owner wrote, never
//! a guess between several, and the revision the owner saw.
use super::binding_text::{after_leading_ref, body, chosen, request_numbers};
use super::tests_binding::{choice, link, pass, quoting, responses};
use super::tests_fixture::*;
use super::*;
use orkestr_v2_contracts::InputAuthor;
use std::time::Duration;

/// 1 while the request is still open.
async fn open_state(lab: &Lab, request: LedgerRequestId) -> i64 {
    lab.count(&format!(
        "SELECT count(*) FROM ledger_requests WHERE id='{request}' AND state='open'"
    ))
    .await
}

#[tokio::test]
async fn only_the_owners_own_messages_are_ever_considered() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let mut others = Vec::new();
    for (key, author) in [
        ("member", Some(InputAuthor::Member)),
        ("assistant", Some(InputAuthor::V1Agent)),
        ("v1-owner", Some(InputAuthor::V1Owner)),
        ("external", Some(InputAuthor::V1External)),
        ("unattributed", None),
    ] {
        others.push(lab.message(key, "R-1: Main street 1", author).await);
    }
    assert_eq!(pass(lab.store()).await, 0);
    for message in &others {
        assert_eq!(link(lab.store(), *message).await, None, "skipped");
        assert_eq!(responses(&lab, *message).await, 0);
    }
    // The owner quoting someone else's message that names R-1 names nothing.
    let quoted = quoting(
        &lab,
        "quote-member",
        "[Replying to an earlier message: \"R-1 is Main street 1\"]\n\nyes",
        "R-1 is Main street 1",
        false,
    )
    .await;
    assert_eq!(pass(lab.store()).await, 1);
    assert_eq!(
        link(lab.store(), quoted).await,
        Some(("none".into(), None, None))
    );
    assert_eq!(open_state(&lab, r.id).await, 1);
    // The owner's own web message (browser, no machine source) binds.
    tokio::time::sleep(Duration::from_millis(5)).await;
    let web = lab
        .case
        .message(
            &lab.c,
            "web-1",
            "R-1: Main street 1",
            Some(InputAuthor::Owner),
            false,
        )
        .await;
    assert_eq!(pass(lab.store()).await, 1);
    let response = &lab.detail(task).await.responses[0];
    assert_eq!(
        (response.channel, response.source_message_id),
        (LedgerChannel::Web, Some(web))
    );
    assert_eq!(response.validation, ResponseValidation::Accepted);
    lab.finish().await;
}

#[tokio::test]
async fn references_never_cross_conversations_or_predate_the_request_or_enrollment() {
    let lab = Lab::new().await;
    let (case, store) = (&lab.case, lab.store());
    let other = case.conversation("Other").await;
    let other_grant = case.grant(&other).await;
    case.running_turn(&other, "turn-other").await;
    assert!(store
        .ledger_enroll(case.browser(), case.owner(), &other, true)
        .await
        .unwrap());
    let task = lab.task("report").await;
    let r1 = lab.open("ask-1", ask("address", Some(task))).await;
    let r2 = store
        .ledger_agent_command(
            &other_grant,
            &other,
            &env("ask-2", LedgerCommand::RequestOpen(ask("colour", None))),
        )
        .await
        .unwrap()
        .request
        .unwrap();
    assert_eq!(r2.short_ref, "R-2");
    let owner = Some(InputAuthor::Owner);
    let cross = lab.message("cross", "R-2: Blue", owner).await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    let back = case
        .message(&other, "back", "R-1: Main street 1", owner, true)
        .await;
    let early = lab.message("early", "R-3: Friday", owner).await;
    let r3 = lab.open("ask-3", ask("deadline", None)).await;
    assert_eq!(r3.short_ref, "R-3");
    assert_eq!(pass(store).await, 3);
    for message in [cross, back, early] {
        assert_eq!(
            link(store, message).await,
            Some(("none".into(), None, None))
        );
    }
    for request in [r1.id, r2.id, r3.id] {
        assert_eq!(open_state(&lab, request).await, 1);
    }
    // Accepted while the conversation was not enrolled: never considered.
    assert!(store
        .ledger_enroll(case.browser(), case.owner(), &lab.c, false)
        .await
        .unwrap());
    let before = lab.message("before", "R-1: Old street 9", owner).await;
    assert!(store
        .ledger_enroll(case.browser(), case.owner(), &lab.c, true)
        .await
        .unwrap());
    let late = lab.message("late", "R-1: Main street 1", owner).await;
    assert_eq!(pass(store).await, 1);
    assert_eq!(link(store, before).await, None);
    assert_eq!(
        link(store, late).await.map(|(binding, ..)| binding),
        Some("explicit_ref".into())
    );
    assert_eq!(open_state(&lab, r1.id).await, 0);
    lab.finish().await;
}

#[tokio::test]
async fn several_named_requests_are_ambiguous_and_nothing_is_guessed() {
    let lab = Lab::new().await;
    let (t1, t2) = (lab.task("a").await, lab.task("b").await);
    let r1 = lab.open("ask-1", ask("address", Some(t1))).await;
    let r2 = lab.open("ask-2", choice("focus", Some(t2))).await;
    let owner = Some(InputAuthor::Owner);
    let both = lab.message("both", "R-1 and R-2: Benchmark", owner).await;
    let card = "R-1 · Information needed\nWhich value for address?";
    let mixed = quoting(&lab, "mixed", "R-2: Benchmark", card, true).await;
    let cards = quoting(&lab, "cards", "Benchmark", "R-1 and R-2 need you", true).await;
    assert_eq!(pass(lab.store()).await, 3);
    for message in [both, mixed, cards] {
        assert_eq!(
            link(lab.store(), message).await,
            Some(("ambiguous".into(), None, None))
        );
        assert_eq!(responses(&lab, message).await, 0);
    }
    for request in [r1.id, r2.id] {
        assert_eq!(open_state(&lab, request).await, 1);
    }
    // The quote and the text naming the same request is one request.
    let same = quoting(&lab, "same", "R-1: Main street 1", card, true).await;
    assert_eq!(pass(lab.store()).await, 1);
    let response = &lab.detail(t1).await.responses[0];
    assert_eq!(
        (
            response.binding,
            response.source_message_id,
            &response.value
        ),
        (
            Some(MessageBinding::ReplyQuote),
            Some(same),
            &text("Main street 1")
        )
    );
    lab.finish().await;
}

#[tokio::test]
async fn the_owner_answers_the_revision_they_saw_and_agent_bindings_stay() {
    let mut lab = Lab::new().await;
    let task = lab.task("cover").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let owner = Some(InputAuthor::Owner);
    let old = lab.message("old", "R-1: Main street 1", owner).await;
    let changed = RequestOpen {
        question: "Which legal address goes on the cover?".into(),
        ..ask("address", Some(task))
    };
    assert_eq!(lab.open("ask-2", changed).await.revision, 2);
    assert_eq!(pass(lab.store()).await, 1);
    let detail = lab.detail(task).await;
    let stale = &detail.responses[0];
    assert_eq!(
        (
            stale.validation,
            stale.note.as_deref(),
            stale.request_revision
        ),
        (ResponseValidation::Stale, Some("request_revised"), 1)
    );
    assert_eq!(detail.requests[0].state, RequestState::Open);
    assert_eq!(link(lab.store(), old).await.unwrap().0, "explicit_ref");
    // The agent bound the next message (an input of its new turn) before the
    // pass saw it.
    let said = lab
        .message("said", "It is Main street 2 (R-1)", owner)
        .await;
    lab.next_turn("turn-2").await;
    let bound = lab
        .agent("bind-1", bind(r.id, 2, text("Main street 2"), said))
        .await
        .unwrap();
    assert!(bound.applied);
    assert_eq!(pass(lab.store()).await, 1);
    assert_eq!(responses(&lab, said).await, 1, "no second response");
    assert_eq!(
        link(lab.store(), said).await,
        Some((
            "agent_proposed".into(),
            Some(r.id.to_string()),
            Some(bound.response.unwrap().id.to_string())
        ))
    );
    lab.finish().await;
}

#[test]
fn the_owners_words_follow_the_relay_marker_lines() {
    let wa = "[WhatsApp: Group]\n\n[Replying to Orkestr message: \"R-1 · Information\"]\n\nR-2: blue\n\n[not a marker] x";
    assert_eq!(body(wa), "R-2: blue\n\n[not a marker] x");
    assert_eq!(body("plain text"), "plain text");
    assert_eq!(body("[Chat rules v3]"), "");
    assert_eq!(body("[R-1] Main street"), "[R-1] Main street");
}

#[test]
fn references_are_whole_distinct_words() {
    assert_eq!(
        request_numbers("R-1, r-2 and (R-1). R-12x R-3-4 xR-5"),
        [1, 2]
    );
    assert_eq!(request_numbers("nothing here R- R-0"), Vec::<i64>::new());
    let many: String = (1..=40).map(|n| format!("R-{n} ")).collect();
    assert_eq!(request_numbers(&many).len(), 17, "bounded");
}

#[test]
fn only_a_leading_reference_to_the_request_is_stripped() {
    assert_eq!(after_leading_ref("R-1: Main street 1", 1), "Main street 1");
    assert_eq!(after_leading_ref("  (r-1) - Main street", 1), "Main street");
    assert_eq!(after_leading_ref("R-1 — yes", 1), "yes");
    assert_eq!(after_leading_ref("R-1", 1), "");
    assert_eq!(after_leading_ref("R-2: Main", 1), "R-2: Main");
    assert_eq!(after_leading_ref("For R-1 use Main", 1), "For R-1 use Main");
}

#[test]
fn a_choice_needs_one_exact_option() {
    let options = choice("focus", None).options;
    for said in [
        "b",
        " B ",
        "Robustness.",
        "option b",
        "Option  B!",
        "robustness",
    ] {
        assert_eq!(chosen(said, &options).as_deref(), Some("b"), "{said}");
    }
    for said in [
        "robustness I think",
        "c",
        "option",
        "",
        "the second",
        "a or b",
    ] {
        assert_eq!(chosen(said, &options), None, "{said}");
    }
    // A label that equals another option's key fits two options: no choice.
    let tricky = vec![
        RequestOption {
            key: "a".into(),
            label: "b".into(),
        },
        RequestOption {
            key: "b".into(),
            label: "Other".into(),
        },
    ];
    assert_eq!(chosen("b", &tricky), None);
    assert_eq!(chosen("other", &tricky).as_deref(), Some("b"));
}
