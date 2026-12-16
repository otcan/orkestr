use super::*;
use crate::ledger::tests_fixture::*;
use orkestr_v2_contracts::InputAuthor;

#[path = "request_adoption_wait_tests.rs"]
mod waits;

const QUESTION: &str = "Which format should the synthetic report use?";

async fn historical_question(lab: &Lab, text: &str) -> RequestAdoptQuestion {
    lab.store()
        .set_task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c, true)
        .await
        .unwrap();
    let task = lab.task("synthetic-report").await;
    let goal = LedgerGoalId(Uuid::new_v4());
    let state = GoalState {
        title: "Verify synthetic report".into(),
        status: GoalStatus::Active,
        ..GoalState::default()
    };
    sqlx::query(
        "INSERT INTO ledger_goals(id,owner_id,conversation_id,state,revision,last_actor)
         VALUES(?,?,?,?,1,'owner')",
    )
    .bind(goal.to_string())
    .bind(lab.case.owner().to_string())
    .bind(lab.c.to_string())
    .bind(serde_json::to_string(&state).unwrap())
    .execute(&lab.store().pool)
    .await
    .unwrap();
    let task_revision = lab.detail(task).await.task.revision;
    lab.owner(
        "link-report-goal",
        LedgerCommand::TaskSetGoal(TaskSetGoal {
            task_id: task,
            expected_revision: task_revision,
            goal_id: Some(goal),
        }),
    )
    .await
    .unwrap();
    lab.case
        .finish_turn_with_parts(&lab.c, "turn-1", &[text])
        .await;
    let accepted = lab
        .store()
        .accepted_results_authenticated(lab.case.browser(), &lab.c, 0, 20)
        .await
        .unwrap();
    let reply = accepted.results.last().unwrap();
    RequestAdoptQuestion {
        source: QuestionAnchor {
            completion_event_id: reply.completion_event_id.clone(),
            acceptance_sequence: reply.acceptance_sequence,
        },
        task_id: task,
        expected_task_revision: lab.detail(task).await.task.revision,
        goal_id: goal,
        expected_goal_revision: 1,
        question: QUESTION.into(),
        context: "The report depends on its export format.".into(),
        after_answer: "Render the report in that format.".into(),
    }
}

async fn timer_turn(lab: &Lab) {
    let pool = &lab.store().pool;
    let owner = lab.case.owner().to_string();
    let c = lab.c.to_string();
    let message = lab
        .message("review-timer", "Reconcile the report", None)
        .await
        .to_string();
    let (event, seq): (String, i64) =
        sqlx::query_as("SELECT event_id,sequence FROM reasoning_inbox WHERE message_id=?")
            .bind(&message)
            .fetch_one(pool)
            .await
            .unwrap();
    let claim = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO dormant_timers(owner_id,namespace,source_namespace,source_timer_id,source_enabled,
         source_digest,schedule_json,state,revision,generation,conversation_id,next_due_ms)
         VALUES(?,'synthetic-timer','synthetic','test-timer',1,'digest','{}','enabled',1,1,?,?)")
        .bind(&owner).bind(&c).bind(now_ms()+3_600_000).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO dormant_timer_input_guards(owner_id,namespace,generation,conversation_id,stop_sequence,request_key)
        VALUES(?,'synthetic-timer',1,?,0,'synthetic-timer-guard')")
        .bind(&owner).bind(&c).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO dormant_timer_claims(owner_id,namespace,request_key,generation,due_ms,claim_id,
        conversation_id,source_digest) VALUES(?,'synthetic-timer','synthetic-claim',1,?,?,?,'digest')")
        .bind(&owner).bind(now_ms()).bind(&claim).bind(&c).execute(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO dormant_timer_inputs(claim_id,owner_id,namespace,generation,input_digest,
        message_id,event_id,scope_sequence) VALUES(?,?,'synthetic-timer',1,'digest',?,?,?)",
    )
    .bind(&claim)
    .bind(&owner)
    .bind(&message)
    .bind(&event)
    .bind(seq)
    .execute(pool)
    .await
    .unwrap();
    lab.case.dispatch_next(&lab.c, "review-turn").await;
}

#[test]
fn adoption_does_not_infer_a_question_from_quoted_or_multiline_text() {
    assert!(is_exact_historical_question(QUESTION, QUESTION));
    assert!(is_exact_historical_question(
        &format!("{QUESTION}\n"),
        QUESTION
    ));
    for text in [
        format!("> {QUESTION}"),
        format!("    {QUESTION}"),
        format!("`{QUESTION}`"),
        format!("```text\n{QUESTION}\n```"),
        format!("Example: {QUESTION}"),
        format!("{QUESTION}\n\nOptional context"),
    ] {
        assert!(!is_exact_historical_question(&text, QUESTION), "{text}");
    }
}

#[tokio::test]
async fn one_exact_historical_question_is_adopted_without_a_send_or_new_approval() {
    let lab = Lab::new().await;
    let command = historical_question(&lab, QUESTION).await;
    timer_turn(&lab).await;
    let scoped = LedgerCommand::RequestAdoptQuestion(command.clone());
    assert!(matches!(
        lab.owner("adopt-as-owner", scoped.clone()).await,
        Err(ResourceError::Unauthorized)
    ));
    assert!(lab
        .store()
        .set_task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c, false)
        .await
        .unwrap());
    assert_eq!(lab.count("SELECT count(*) FROM ledger_goals").await, 1);
    assert!(matches!(
        lab.agent("adopt-opted-out", scoped.clone()).await,
        Err(ResourceError::Conflict(
            "ledger_question_task_or_goal_changed"
        ))
    ));
    lab.store()
        .set_task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c, true)
        .await
        .unwrap();
    let mut wrong = command.clone();
    wrong.source.acceptance_sequence += 1;
    assert!(matches!(
        lab.agent(
            "adopt-wrong-source",
            LedgerCommand::RequestAdoptQuestion(wrong)
        )
        .await,
        Err(ResourceError::Conflict("ledger_question_source_unverified"))
    ));
    let mut stale = command.clone();
    stale.expected_goal_revision += 1;
    assert!(matches!(
        lab.agent(
            "adopt-stale-goal",
            LedgerCommand::RequestAdoptQuestion(stale)
        )
        .await,
        Err(ResourceError::Conflict(
            "ledger_question_task_or_goal_changed"
        ))
    ));
    let mut unrelated = command.clone();
    unrelated.task_id = lab.task("unrelated-task").await;
    assert!(matches!(
        lab.agent(
            "adopt-unrelated-task",
            LedgerCommand::RequestAdoptQuestion(unrelated)
        )
        .await,
        Err(ResourceError::Conflict("ledger_question_source_unverified"))
    ));
    let messages = lab.count("SELECT count(*) FROM messages").await;
    let outbox = lab.count("SELECT count(*) FROM outbox").await;
    let receipt = lab.agent("adopt-exact", scoped.clone()).await.unwrap();
    assert!(receipt.applied);
    let adopted = receipt.request.unwrap();
    assert_eq!(adopted.revision, 1);
    assert!(
        lab.agent("adopt-exact", scoped.clone())
            .await
            .unwrap()
            .duplicate
    );
    let repeated = lab.agent("adopt-other-key", scoped).await.unwrap();
    assert!(!repeated.applied);
    assert_eq!(repeated.request.unwrap().id, adopted.id);
    assert_eq!(lab.count("SELECT count(*) FROM ledger_requests").await, 1);
    assert_eq!(lab.count("SELECT count(*) FROM messages").await, messages);
    assert_eq!(lab.count("SELECT count(*) FROM outbox").await, outbox);
    assert_eq!(lab.count("SELECT count(*) FROM ledger_responses").await, 0);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_continuations").await,
        0
    );

    let needs = lab
        .store()
        .ledger_needs_you(lab.case.browser(), lab.case.owner())
        .await
        .unwrap();
    let card = needs
        .items
        .iter()
        .find(|item| item.request.id == adopted.id)
        .unwrap();
    assert_eq!(card.request.kind, RequestKind::Information);
    assert!(card.request.action.is_none());
    assert_eq!(card.request.opened_run_id, Some(lab.run));
    assert_eq!(card.question_anchor, Some(command.source.clone()));
    let source = card.source.as_ref().unwrap();
    assert_eq!(source.reference.kind, RequestSourceKind::Result);
    assert_eq!(source.reference.id, command.source.completion_event_id.0);
    assert_eq!(source.request_revision, adopted.revision);
    assert_eq!(source.text_sha256, crate::digest(QUESTION));
    let context = lab
        .store()
        .ledger_request_context(lab.case.browser(), lab.case.owner(), &lab.c, adopted.id)
        .await
        .unwrap();
    assert_eq!(context.source, card.source);
    assert_eq!(context.source_text.as_deref(), Some(QUESTION));
    assert_eq!(card.request.delivery, RequestDelivery::WebOnly);
    assert!(!whatsapp::answerable(&card.request));
    let replacement = ask(&card.request.request_key, Some(command.task_id));
    assert!(matches!(
        lab.agent("ordinary-reopen", LedgerCommand::RequestOpen(replacement))
            .await,
        Err(ResourceError::Conflict(
            "ledger_question_source_key_reserved"
        ))
    ));
    lab.case.finish_turn(&lab.c, "review-turn").await;
    let accepted = lab
        .owner(
            "answer-adopted",
            LedgerCommand::RequestRespond(RequestRespond {
                request_id: adopted.id,
                expected_request_revision: adopted.revision,
                response: text("PDF"),
                source: Some(command.source),
            }),
        )
        .await
        .unwrap();
    assert!(accepted.applied);
    assert_eq!(
        accepted.response.unwrap().validation,
        ResponseValidation::Accepted
    );
    lab.finish().await;
}

#[tokio::test]
async fn adoption_refuses_when_an_admitted_answer_may_already_exist() {
    let lab = Lab::new().await;
    let command = historical_question(&lab, QUESTION).await;
    let attempt = LedgerCommand::RequestAdoptQuestion(command);
    timer_turn(&lab).await;
    // The correction is still queued while the reconciler is running.
    // It must fence adoption from the moment canonical intake commits.
    lab.message(
        "pending-owner-input",
        "PDF is fine.",
        Some(InputAuthor::Owner),
    )
    .await;
    assert!(matches!(
        lab.agent("before-answer-processing", attempt).await,
        Err(ResourceError::Conflict("ledger_question_source_superseded"))
    ));
    assert_eq!(lab.count("SELECT count(*) FROM ledger_requests").await, 0);
    lab.finish().await;
}

#[tokio::test]
async fn adoption_refuses_an_accepted_reply_whose_payload_was_removed() {
    let lab = Lab::new().await;
    let command = historical_question(&lab, QUESTION).await;
    let accepted = lab
        .store()
        .accepted_results_authenticated(lab.case.browser(), &lab.c, 0, 20)
        .await
        .unwrap();
    let payload = accepted
        .results
        .last()
        .unwrap()
        .payload_id
        .as_ref()
        .unwrap();
    lab.store()
        .remove_provider_payload(lab.case.owner(), &lab.c, payload)
        .await
        .unwrap();
    timer_turn(&lab).await;
    assert!(matches!(
        lab.agent(
            "adopt-removed-source",
            LedgerCommand::RequestAdoptQuestion(command)
        )
        .await,
        Err(ResourceError::Conflict("ledger_question_source_unverified"))
    ));
    assert_eq!(lab.count("SELECT count(*) FROM ledger_requests").await, 0);
    lab.finish().await;
}

#[tokio::test]
async fn historical_answer_controls_recheck_the_source_after_loading() {
    let lab = Lab::new().await;
    let command = historical_question(&lab, QUESTION).await;
    timer_turn(&lab).await;
    let adopted = lab
        .agent(
            "adopt-before-remove",
            LedgerCommand::RequestAdoptQuestion(command.clone()),
        )
        .await
        .unwrap()
        .request
        .unwrap();
    let unanchored = respond(adopted.id, adopted.revision, text("PDF"));
    assert!(matches!(
        lab.owner("answer-without-anchor", unanchored.clone()).await,
        Err(ResourceError::Conflict(
            "ledger_request_response_source_unverified"
        ))
    ));
    let accepted = lab
        .store()
        .accepted_results_authenticated(lab.case.browser(), &lab.c, 0, 20)
        .await
        .unwrap();
    let payload = accepted
        .results
        .last()
        .unwrap()
        .payload_id
        .as_ref()
        .unwrap();
    lab.store()
        .remove_provider_payload(lab.case.owner(), &lab.c, payload)
        .await
        .unwrap();
    assert!(matches!(
        lab.owner("answer-removed-without-anchor", unanchored).await,
        Err(ResourceError::Conflict(
            "ledger_request_response_source_unverified"
        ))
    ));
    assert!(matches!(
        lab.owner(
            "answer-removed-source",
            LedgerCommand::RequestRespond(RequestRespond {
                request_id: adopted.id,
                expected_request_revision: adopted.revision,
                response: text("PDF"),
                source: Some(command.source),
            })
        )
        .await,
        Err(ResourceError::Conflict(
            "ledger_request_response_source_unverified"
        ))
    ));
    assert_eq!(lab.count("SELECT count(*) FROM ledger_responses").await, 0);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_continuations").await,
        0
    );
    lab.finish().await;
}

#[tokio::test]
async fn historical_questions_do_not_bind_legacy_thread_messages_as_answers() {
    let lab = Lab::new().await;
    let command = historical_question(&lab, QUESTION).await;
    timer_turn(&lab).await;
    let adopted = lab
        .agent(
            "adopt-for-clarification",
            LedgerCommand::RequestAdoptQuestion(command),
        )
        .await
        .unwrap()
        .request
        .unwrap();
    lab.case.finish_turn(&lab.c, "review-turn").await;
    let clarification = lab
        .message(
            "owner-clarification",
            "What formats are available?",
            Some(InputAuthor::Owner),
        )
        .await;
    lab.case.dispatch_next(&lab.c, "clarification-turn").await;
    assert!(matches!(
        lab.agent(
            "legacy-clarification-binding",
            bind(adopted.id, adopted.revision, text("PDF"), clarification)
        )
        .await,
        Err(ResourceError::Unauthorized)
    ));
    let named = lab
        .message(
            "owner-explicit-legacy-reference",
            &format!("{} What formats are available?", adopted.short_ref),
            Some(InputAuthor::Owner),
        )
        .await;
    super::super::tests_binding::pass(lab.store()).await;
    assert_eq!(super::super::tests_binding::responses(&lab, named).await, 0);
    assert!(matches!(
        lab.whatsapp(
            "legacy-whatsapp-answer",
            respond(adopted.id, adopted.revision, text("PDF")),
            clarification
        )
        .await,
        Err(ResourceError::Unauthorized)
    ));
    assert_eq!(lab.count("SELECT count(*) FROM ledger_responses").await, 0);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_continuations").await,
        0
    );
    let request = lab
        .store()
        .ledger_needs_you(lab.case.browser(), lab.case.owner())
        .await
        .unwrap()
        .items
        .into_iter()
        .find(|item| item.request.id == adopted.id)
        .unwrap()
        .request;
    assert_eq!(request.state, RequestState::Open);
    assert_eq!(request.revision, adopted.revision);
    lab.message(
        "owner-plain-reply",
        "Use the PDF format for the sample.",
        Some(InputAuthor::Owner),
    )
    .await;
    let remaining = lab
        .store()
        .ledger_needs_you(lab.case.browser(), lab.case.owner())
        .await
        .unwrap();
    assert!(remaining
        .items
        .iter()
        .any(|item| item.request.id == adopted.id));
    assert_eq!(lab.count("SELECT count(*) FROM ledger_responses").await, 0);
    lab.finish().await;
}

#[tokio::test]
async fn a_predating_in_reply_key_keeps_its_existing_answer_route() {
    let lab = Lab::new().await;
    let prior = lab
        .open("prior-information", ask("prior-question", None))
        .await;
    sqlx::query("UPDATE ledger_requests SET request_key=? WHERE id=?")
        .bind(format!(
            "{HISTORICAL_QUESTION_KEY_PREFIX}{}",
            Uuid::new_v4()
        ))
        .bind(prior.id.to_string())
        .execute(&lab.store().pool)
        .await
        .unwrap();
    let receipt = lab
        .owner(
            "ordinary-answer",
            respond(prior.id, prior.revision, text("PDF")),
        )
        .await
        .unwrap();
    assert_eq!(
        receipt.response.unwrap().validation,
        ResponseValidation::Accepted
    );
    lab.finish().await;
}
