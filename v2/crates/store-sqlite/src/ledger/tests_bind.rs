//! `request.bind_message`: an agent binds only the owner's own message that
//! its running turn serves; choices are judged as of the message's arrival;
//! approvals are never agent-bound.
use super::bind::{mentions, names_request};
use super::binding_text::owner_words;
use super::tests_fixture::*;
use super::*;
use orkestr_v2_contracts::InputAuthor;

fn pick(option: &str) -> ResponseValue {
    ResponseValue::Choice {
        option: option.into(),
        note: None,
    }
}

fn choice(key: &str, task: LedgerTaskId) -> RequestOpen {
    RequestOpen {
        request_kind: RequestKind::Choice,
        options: vec![
            RequestOption {
                key: "a".into(),
                label: "Benchmark".into(),
            },
            RequestOption {
                key: "b".into(),
                label: "Robustness".into(),
            },
        ],
        ..ask(key, Some(task))
    }
}

#[tokio::test]
async fn an_agent_binds_only_an_owner_message_of_its_current_turn() {
    let mut lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let answer = |message| bind(r.id, 1, text("Main street 1"), message);
    // The turn's own input predates the request.
    assert_eq!(
        lab.agent("b0", answer(lab.input)).await,
        Err(ResourceError::Conflict("ledger_source_too_old"))
    );
    // A newer owner message that no turn serves yet cannot be cited.
    let said = lab
        .message("o1", "It is Main street 1", Some(InputAuthor::Owner))
        .await;
    assert_eq!(
        lab.agent("b1", answer(said)).await,
        Err(ResourceError::Conflict("ledger_source_not_current"))
    );
    lab.next_turn("turn-2").await;
    assert_eq!(lab.input, said);
    // Messages of anyone but the owner never bind.
    for (key, author) in [
        ("m1", Some(InputAuthor::Member)),
        ("m2", Some(InputAuthor::V1Agent)),
        ("m3", Some(InputAuthor::V1Owner)),
        ("m4", None),
    ] {
        let message = lab.message(key, "Main street 1", author).await;
        assert_eq!(
            lab.agent(&format!("b-{key}"), answer(message)).await,
            Err(ResourceError::Conflict("ledger_source_not_owner")),
            "{key}"
        );
    }
    let bound = lab.agent("b2", answer(said)).await.unwrap();
    assert!(bound.applied);
    let continuation = bound.continuation.unwrap();
    assert_eq!(
        (continuation.state, continuation.message_id),
        (ContinuationState::Carried, Some(said))
    );
    let response = &lab.detail(task).await.responses[0];
    assert_eq!(
        (response.actor, response.channel),
        (LedgerActor::Owner, LedgerChannel::Whatsapp)
    );
    // The recorded answer is the owner's own words.
    assert_eq!(response.value, text("It is Main street 1"));
    assert_eq!(
        (response.binding, response.source_message_id),
        (Some(MessageBinding::AgentProposed), Some(said))
    );
    lab.finish().await;
}

#[tokio::test]
async fn a_choice_binds_by_reference_or_as_the_only_request_open_on_arrival() {
    let mut lab = Lab::new().await;
    let task = lab.task("study").await;
    let c1 = lab.open("ask-1", choice("focus", task)).await;
    let c2 = lab.open("ask-2", choice("format", task)).await;
    let vague = lab
        .message("o1", "b please", Some(InputAuthor::Owner))
        .await;
    lab.next_turn("turn-2").await;
    let ambiguous = Err(ResourceError::Conflict("ledger_binding_ambiguous"));
    assert_eq!(
        lab.agent("b1", bind(c1.id, 1, pick("b"), vague)).await,
        ambiguous
    );
    // Two choices were open when it arrived; resolving one later does not
    // make the old message unambiguous.
    lab.owner("w1", respond(c2.id, 1, pick("a"))).await.unwrap();
    assert_eq!(
        lab.agent("b2", bind(c1.id, 1, pick("b"), vague)).await,
        ambiguous
    );
    // A message naming the request binds.
    let named = lab
        .message("o2", "R-1: b, please", Some(InputAuthor::Owner))
        .await;
    lab.next_turn("turn-3").await;
    assert!(
        lab.agent("b3", bind(c1.id, 1, pick("b"), named))
            .await
            .unwrap()
            .applied
    );
    // A plain message that arrived while only one choice was open binds.
    let c3 = lab.open("ask-3", choice("tone", task)).await;
    let plain = lab.message("o3", "a", Some(InputAuthor::Owner)).await;
    lab.next_turn("turn-4").await;
    assert!(
        lab.agent("b4", bind(c3.id, 1, pick("a"), plain))
            .await
            .unwrap()
            .applied
    );
    lab.finish().await;
}

#[tokio::test]
async fn approvals_are_never_bound_by_the_agent() {
    let mut lab = Lab::new().await;
    let task = lab.task("send").await;
    let a = lab
        .open("appr-1", approval("send-v3", Some(task), 'a'))
        .await;
    let said = lab
        .message("o1", "R-1 approved", Some(InputAuthor::Owner))
        .await;
    lab.next_turn("turn-2").await;
    let approve = ResponseValue::Approval {
        decision: ApprovalDecision::Approve,
        action_digest: "a".repeat(64),
        note: None,
    };
    assert_eq!(
        lab.agent("b1", bind(a.id, 1, approve.clone(), said)).await,
        Err(ResourceError::Conflict("ledger_approval_needs_owner_form"))
    );
    assert_eq!(lab.count("SELECT count(*) FROM ledger_responses").await, 0);
    // The owner approves the exact digest himself.
    assert!(
        lab.owner("w1", respond(a.id, 1, approve))
            .await
            .unwrap()
            .applied
    );
    lab.finish().await;
}

#[tokio::test]
async fn a_bound_text_answer_is_the_owners_own_words() {
    let mut lab = Lab::new().await;
    let task = lab.task("budget").await;
    let r = lab.open("ask-1", ask("budget", Some(task))).await;
    let thanks = lab
        .message("o1", "  thanks  ", Some(InputAuthor::Owner))
        .await;
    lab.next_turn("turn-2").await;
    let bound = lab
        .agent("b1", bind(r.id, 1, text("Budget is 10000 EUR"), thanks))
        .await
        .unwrap();
    assert!(bound.applied);
    let detail = lab.detail(task).await;
    assert_eq!(detail.responses[0].value, text("thanks"));
    assert_eq!(
        detail.requests[0].answer.as_ref().unwrap().value,
        text("thanks")
    );
    lab.finish().await;
}

#[tokio::test]
async fn every_kind_needs_its_reference_when_several_requests_are_open() {
    let mut lab = Lab::new().await;
    let task = lab.task("report").await;
    let r1 = lab.open("ask-1", ask("address", Some(task))).await;
    lab.open("ask-2", ask("vat", Some(task))).await;
    let answer = |message| bind(r1.id, 1, text("Main street 1"), message);
    let plain = lab
        .message("o1", "Main street 1", Some(InputAuthor::Owner))
        .await;
    lab.next_turn("turn-2").await;
    assert_eq!(
        lab.agent("b1", answer(plain)).await,
        Err(ResourceError::Conflict("ledger_binding_ambiguous"))
    );
    let named = lab
        .message("o2", "r-1 is Main street 1", Some(InputAuthor::Owner))
        .await;
    lab.next_turn("turn-3").await;
    let bound = lab.agent("b2", answer(named)).await.unwrap();
    assert!(bound.applied);
    lab.finish().await;
}

#[tokio::test]
async fn a_choice_must_be_named_in_the_owners_message() {
    let mut lab = Lab::new().await;
    let task = lab.task("study").await;
    let c1 = lab.open("ask-1", choice("focus", task)).await;
    let said = lab
        .message("o1", "Robustness, please", Some(InputAuthor::Owner))
        .await;
    lab.next_turn("turn-2").await;
    // The message names option b (by its label); option a is refused.
    assert_eq!(
        lab.agent("b1", bind(c1.id, 1, pick("a"), said)).await,
        Err(ResourceError::Conflict("ledger_binding_unsupported"))
    );
    assert!(
        lab.agent("b2", bind(c1.id, 1, pick("b"), said))
            .await
            .unwrap()
            .applied
    );
    lab.finish().await;
}

#[test]
fn options_and_owner_words_are_read_strictly() {
    assert!(mentions("Robustness, please", "robustness"));
    assert!(mentions("option B.", "b"));
    assert!(mentions("go with the deep dive", "Deep dive"));
    assert!(!mentions("benchmarks", "benchmark"));
    assert!(!mentions("abc", "b"));
    assert_eq!(owner_words("  thanks \n", None), Some("thanks".into()));
    assert_eq!(owner_words("   ", None), None);
    let long = "\u{e9}".repeat(LEDGER_TEXT_MAX);
    let cut = owner_words(&long, None).unwrap();
    assert!(cut.len() <= LEDGER_TEXT_MAX && cut.chars().all(|c| c == '\u{e9}'));
}

#[test]
fn request_references_match_whole_words_only() {
    assert!(names_request("R-12 approved", "R-12"));
    assert!(names_request("ok (r-12).", "R-12"));
    assert!(!names_request("R-123 approved", "R-12"));
    assert!(!names_request("xR-12 approved", "R-12"));
    assert!(!names_request("R-1-2", "R-12"));
    assert!(!names_request("approved", "R-12"));
}
