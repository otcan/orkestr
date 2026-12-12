use super::*;
use crate::ledger::tests_fixture::*;
use orkestr_v2_contracts::InputAuthor;

async fn task_with_goal(lab: &Lab) -> LedgerTaskId {
    lab.store()
        .set_task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c, true)
        .await
        .unwrap();
    let task = lab.task("linked-draft").await;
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
    let before = lab
        .store()
        .ledger_agent_snapshot(&lab.grant, &lab.c)
        .await
        .unwrap();
    let revision = before
        .tasks
        .into_iter()
        .find(|row| row.id == task)
        .unwrap()
        .revision;
    lab.owner(
        "link-stage",
        LedgerCommand::TaskSetGoal(TaskSetGoal {
            task_id: task,
            expected_revision: revision,
            goal_id: Some(goal),
        }),
    )
    .await
    .unwrap();
    task
}

#[test]
fn only_the_first_plain_question_block_can_publish() {
    let draft = StagedQuestion {
        id: LedgerRequestId(Uuid::new_v4()),
        number: 2,
        run_id: Uuid::new_v4(),
        goal_id: LedgerGoalId(Uuid::new_v4()),
        goal_revision: 1,
        task_revision: 1,
        draft: ask("fence-test", None),
    };
    let question = format!("R-2 {}", draft.draft.question);
    for text in [
        format!("````text\n```\n{question}\n````"),
        format!("```text\n```example\n{question}\n```"),
        format!("[Replying to an earlier message\n{question}\n]"),
        format!("Intro\\n```text\\ninside\\nmore\n{question}\n\\nfooter\\n```"),
    ] {
        assert!(!matches_question(&text, &draft));
    }
    assert!(matches_question(
        &format!("\n{question}\n\nMore context"),
        &draft
    ));
    assert!(matches_question(
        &format!(
            "Task T-3 registered: Prepare a sample.\nR-1 Which color?\n{question}\n\nMore context"
        ),
        &draft,
    ));
    assert!(!matches_question(
        &format!("R-1 Which color?\n\n{question}"),
        &draft
    ));
}

#[tokio::test]
async fn staged_question_has_no_card_before_acceptance_and_recovers_one_publication() {
    let lab = Lab::new().await;
    let task = task_with_goal(&lab).await;
    let ask = RequestOpen {
        context: Some("Either format works for the test.".into()),
        ..ask("synthetic-format", Some(task))
    };
    let command = LedgerCommand::RequestStage(ask.clone());
    let stage = lab
        .agent("stage-format", command.clone())
        .await
        .unwrap()
        .staged_question
        .unwrap();
    let replay = lab.agent("stage-format", command.clone()).await.unwrap();
    assert!(replay.duplicate);
    assert_eq!(stage, replay.staged_question.unwrap());
    assert_eq!(lab.count("SELECT count(*) FROM ledger_requests").await, 0);
    for (id, command) in [
        (
            "no-second-post",
            LedgerCommand::RequestPublish(RequestPublish {
                request: ask.clone(),
                source: None,
            }),
        ),
        ("no-second-request", LedgerCommand::RequestOpen(ask.clone())),
    ] {
        assert!(matches!(
            lab.agent(id, command).await,
            Err(ResourceError::Conflict(
                "ledger_question_publication_pending"
            ))
        ));
    }
    assert_eq!(
        lab.count("SELECT count(*) FROM conversation_posts").await,
        0
    );
    let reserved = lab
        .open(
            "independent",
            super::super::tests_fixture::ask("legacy", None),
        )
        .await;
    assert_ne!(reserved.short_ref, request_ref(stage.number));
    lab.case
        .finish_turn_with_parts(
            &lab.c,
            "turn-1",
            &[&format!(
                "```text\n```nested\n{} {}\n```",
                request_ref(stage.number),
                ask.question,
            )],
        )
        .await;
    lab.message("retry", "Continue the same task", Some(InputAuthor::Owner))
        .await;
    lab.case.dispatch_next(&lab.c, "turn-2").await;
    let snap = lab
        .store()
        .ledger_agent_snapshot(&lab.grant, &lab.c)
        .await
        .unwrap();
    assert_eq!(
        snap.current_work.unwrap().unpublished_questions[0].state,
        QuestionPublicationState::PublicationUnverified
    );
    let retry = lab
        .agent("stage-retry", command)
        .await
        .unwrap()
        .staged_question
        .unwrap();
    assert_eq!(retry.id, stage.id);
    assert_eq!(retry.number, stage.number);
    assert_ne!(retry.run_id, stage.run_id);
    let answer = format!(
        "{} {}",
        request_ref(retry.number),
        ask.question.replace(' ', "  ")
    );
    lab.case
        .finish_turn_with_parts(&lab.c, "turn-2", &[&answer])
        .await;
    assert_eq!(lab.count("SELECT count(*) FROM ledger_requests").await, 2);
    let needs = lab
        .store()
        .ledger_needs_you(lab.case.browser(), lab.case.owner())
        .await
        .unwrap();
    let published = needs
        .items
        .iter()
        .find(|item| item.request.id == stage.id)
        .unwrap();
    assert_eq!(published.request.task_id, Some(task));
    assert_eq!(published.request.opened_run_id, Some(retry.run_id));
    assert_eq!(published.request.revision, 1);
    assert!(published.question_anchor.is_some());
    let source = published.source.as_ref().unwrap();
    assert_eq!(source.reference.kind, RequestSourceKind::Result);
    assert_eq!(
        source.reference.id,
        published
            .question_anchor
            .as_ref()
            .unwrap()
            .completion_event_id
            .0
    );
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_request_sources")
            .await,
        1
    );
    assert_eq!(
        lab.count("SELECT count(*) FROM conversation_posts").await,
        0
    );
    let context = lab
        .store()
        .ledger_request_context(lab.case.browser(), lab.case.owner(), &lab.c, stage.id)
        .await
        .unwrap();
    assert_eq!(context.source_text.as_deref(), Some(answer.as_str()));
    assert_eq!(context.item.question_anchor, published.question_anchor);
    lab.finish().await;
}

#[tokio::test]
async fn staged_question_never_publishes_an_obsolete_or_consequential_draft() {
    let lab = Lab::new().await;
    let task = task_with_goal(&lab).await;
    let approval = RequestOpen {
        context: Some("Staged approvals use their existing route.".into()),
        ..approval("no-new-approval", Some(task), '3')
    };
    assert!(matches!(
        lab.agent("approval", LedgerCommand::RequestStage(approval))
            .await,
        Err(ResourceError::Invalid)
    ));
    let ask = RequestOpen {
        context: Some("This step can be paused.".into()),
        ..ask("stale-format", Some(task))
    };
    let stage = lab
        .agent("stage-stale", LedgerCommand::RequestStage(ask.clone()))
        .await
        .unwrap()
        .staged_question
        .unwrap();
    lab.owner(
        "pause-reviewed-task",
        control(task, TaskControlOp::Pause, None),
    )
    .await
    .unwrap();
    let answer = format!("{} {}", request_ref(stage.number), ask.question);
    lab.case
        .finish_turn_with_parts(&lab.c, "turn-1", &[&answer])
        .await;
    assert_eq!(lab.count("SELECT count(*) FROM ledger_requests").await, 0);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_events WHERE event='request.publication_obsolete'")
            .await,
        1
    );
    lab.finish().await;
}

#[tokio::test]
async fn staged_question_failure_does_not_roll_back_the_accepted_reply() {
    let lab = Lab::new().await;
    let task = task_with_goal(&lab).await;
    let ask = RequestOpen {
        context: Some("Either format works for the test.".into()),
        ..ask("synthetic-publication-error", Some(task))
    };
    let stage = lab
        .agent("stage-fail", LedgerCommand::RequestStage(ask.clone()))
        .await
        .unwrap()
        .staged_question
        .unwrap();
    sqlx::query(
        "CREATE TRIGGER synthetic_unavailable_request BEFORE INSERT ON ledger_request_sources
                 BEGIN SELECT RAISE(ABORT,'synthetic publication error'); END",
    )
    .execute(&lab.store().pool)
    .await
    .unwrap();
    let answer = format!("{} {}", request_ref(stage.number), ask.question);
    lab.case
        .finish_turn_with_parts(&lab.c, "turn-1", &[&answer])
        .await;
    assert_eq!(lab.count("SELECT count(*) FROM ledger_requests").await, 0);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_request_sources")
            .await,
        0
    );
    assert_eq!(
        lab.count("SELECT count(*) FROM production_acceptances")
            .await,
        1
    );
    lab.message(
        "retry-after-retirement",
        "Check publication",
        Some(InputAuthor::Owner),
    )
    .await;
    lab.case.dispatch_next(&lab.c, "turn-2").await;
    let snap = lab
        .store()
        .ledger_agent_snapshot(&lab.grant, &lab.c)
        .await
        .unwrap();
    assert_eq!(
        snap.current_work.unwrap().unpublished_questions[0].state,
        QuestionPublicationState::PublicationUnverified
    );
    // The accepted question already exists. Recover its prepared identity
    // directly, without posting another question or allocating a new number.
    sqlx::query("DROP TRIGGER synthetic_unavailable_request")
        .execute(&lab.store().pool)
        .await
        .unwrap();
    let source_id: String =
        sqlx::query_scalar("SELECT completion_event_id FROM production_acceptances WHERE run_id=?")
            .bind(stage.run_id.to_string())
            .fetch_one(&lab.store().pool)
            .await
            .unwrap();
    let command = LedgerCommand::RequestPublish(RequestPublish {
        request: ask,
        source: Some(RequestSourceRef {
            kind: RequestSourceKind::Result,
            id: source_id.parse().unwrap(),
        }),
    });
    let repaired = lab
        .agent("repair-accepted-question", command.clone())
        .await
        .unwrap();
    assert_eq!(repaired.request.unwrap().id, stage.id);
    assert!(repaired.applied);
    assert!(
        lab.agent("repair-accepted-question", command.clone())
            .await
            .unwrap()
            .duplicate
    );
    assert!(
        !lab.agent("repair-accepted-question-again", command)
            .await
            .unwrap()
            .applied
    );
    assert_eq!(lab.count("SELECT count(*) FROM ledger_requests").await, 1);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_request_sources")
            .await,
        1
    );
    assert_eq!(
        lab.count("SELECT count(*) FROM conversation_posts").await,
        0
    );
    lab.finish().await;
}

#[tokio::test]
async fn staged_wait_remains_pending_until_its_original_question_is_published() {
    for visible in [true, false] {
        let lab = Lab::new().await;
        let task = task_with_goal(&lab).await;
        let draft = RequestOpen {
            context: Some("The synthetic report needs the selected format.".into()),
            ..ask("staged-wait", Some(task))
        };
        let stage = lab
            .agent("stage-wait", LedgerCommand::RequestStage(draft.clone()))
            .await
            .unwrap()
            .staged_question
            .unwrap();
        let expected_revision: i64 = sqlx::query_scalar(
            "SELECT revision FROM ledger_turn_dispositions WHERE owner_id=? AND run_id=?",
        )
        .bind(lab.case.owner().to_string())
        .bind(lab.run.to_string())
        .fetch_one(&lab.store().pool)
        .await
        .unwrap();
        let receipt = lab
            .agent(
                "record-staged-wait",
                LedgerCommand::TurnDisposition(TurnDispositionRecord {
                    run_id: lab.run,
                    input_message_id: lab.input,
                    expected_revision,
                    summary: "Prepared the exact missing format question.".into(),
                    no_change: false,
                    unreconciled_reason: None,
                    tasks: vec![TaskTurnDisposition {
                        task_id: task,
                        expected_revision: stage.task_revision,
                        state: TaskWorkState::Waiting,
                        summary: "The report format needs the owner's choice.".into(),
                        next_action: Some("Use the confirmed format to finish the report.".into()),
                        responsible: ResponsibleParty::Owner,
                        request_id: Some(stage.id),
                        dependency_key: None,
                        continuation_id: None,
                        goal_next: None,
                    }],
                    reconciles: vec![],
                }),
            )
            .await
            .unwrap();
        assert_eq!(receipt.turn_disposition.unwrap().status, "pending");
        assert_eq!(lab.count("SELECT count(*) FROM ledger_requests").await, 0);
        let question = format!("{} {}", request_ref(stage.number), draft.question);
        let reply = if visible {
            question
        } else {
            format!("Quoted context:\n{question}")
        };
        lab.case
            .finish_turn_with_parts(&lab.c, "staged-wait", &[&reply])
            .await;
        let turn = lab
            .detail(task)
            .await
            .turn_dispositions
            .into_iter()
            .find(|turn| turn.run_id == lab.run)
            .unwrap();
        assert_eq!(
            turn.status,
            if visible { "recorded" } else { "unreconciled" }
        );
        assert_eq!(
            lab.count("SELECT count(*) FROM ledger_request_sources")
                .await,
            i64::from(visible)
        );
        assert_eq!(
            lab.count("SELECT count(*) FROM conversation_posts").await,
            0
        );
        lab.finish().await;
    }
}

#[tokio::test]
async fn staged_question_is_fenced_by_a_later_goal_revision() {
    let lab = Lab::new().await;
    let task = task_with_goal(&lab).await;
    let ask = RequestOpen {
        context: Some("The original objective requires a specific format.".into()),
        ..ask("synthetic-obsolete-goal", Some(task))
    };
    let stage = lab
        .agent(
            "stage-goal-revision",
            LedgerCommand::RequestStage(ask.clone()),
        )
        .await
        .unwrap()
        .staged_question
        .unwrap();
    sqlx::query(
        "UPDATE ledger_goals SET revision=revision+1,
                 state=json_set(state,'$.objective','A new report objective') WHERE id=?",
    )
    .bind(stage.goal_id.to_string())
    .execute(&lab.store().pool)
    .await
    .unwrap();
    let answer = format!("{} {}", request_ref(stage.number), ask.question);
    lab.case
        .finish_turn_with_parts(&lab.c, "turn-1", &[&answer])
        .await;
    assert_eq!(lab.count("SELECT count(*) FROM ledger_requests").await, 0);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_events WHERE event='request.publication_obsolete'")
            .await,
        1
    );
    lab.finish().await;
}
