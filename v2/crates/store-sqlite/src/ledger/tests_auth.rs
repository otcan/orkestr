//! Authority: enrollment, the agent grant with its running Deep turn, the
//! own-conversation boundary, and who may use which command.
use super::tests_fixture::*;
use super::*;
use crate::production_runtime::ledger_fixture::LedgerCase;

#[tokio::test]
async fn agent_commands_need_enrollment_and_owner_writes_need_a_browser_session() {
    let lab = Lab::new().await;
    let store = lab.store();
    let (browser, machine, owner) = (lab.case.browser(), lab.case.token(), lab.case.owner());
    assert!(store
        .ledger_enrollment(machine, owner, &lab.c)
        .await
        .unwrap());
    assert!(!store
        .ledger_enroll(browser, owner, &lab.c, true)
        .await
        .unwrap());
    let task = lab.task("report").await;
    let r1 = lab.open("ask-1", ask("address", Some(task))).await;
    let r2 = lab.open("ask-2", ask("vat", Some(task))).await;
    assert!(store
        .ledger_enroll(browser, owner, &lab.c, false)
        .await
        .unwrap());
    assert!(!store
        .ledger_enroll(browser, owner, &lab.c, false)
        .await
        .unwrap());
    assert!(!store
        .ledger_enrollment(machine, owner, &lab.c)
        .await
        .unwrap());
    // Unenrolled: the agent is refused ...
    assert_eq!(
        lab.agent("c2", LedgerCommand::TaskCreate(create("second")))
            .await,
        Err(ResourceError::Conflict("ledger_not_enrolled"))
    );
    // ... while the owner still answers, cancels and completes.
    let answered = lab
        .owner("w1", respond(r1.id, 1, text("Main street 1")))
        .await
        .unwrap();
    assert!(answered.applied);
    let cancel = LedgerCommand::RequestCancel(RequestCancel {
        request_id: r2.id,
        reason: None,
        expected_request_revision: None,
    });
    assert!(lab.owner("x1", cancel).await.unwrap().applied);
    assert!(lab.owner("done", complete(task)).await.unwrap().applied);
    // The ledger rows stay; the agent still reads them, marked not enrolled.
    let snapshot = store
        .ledger_agent_snapshot(&lab.grant, &lab.c)
        .await
        .unwrap();
    assert!(!snapshot.enrolled);
    assert_eq!(snapshot.requests.len(), 2);
    // Owner writes need the owner's own browser session; reads take any.
    let r3 = {
        assert!(store
            .ledger_enroll(browser, owner, &lab.c, true)
            .await
            .unwrap());
        let other = lab.task("other").await;
        lab.open("ask-3", ask("iban", Some(other))).await
    };
    let answer = env("w2", respond(r3.id, 1, text("DE00")));
    assert_eq!(
        store.ledger_owner_command(machine, owner, &answer).await,
        Err(ResourceError::Unauthorized)
    );
    assert_eq!(
        store.ledger_enroll(machine, owner, &lab.c, false).await,
        Err(ResourceError::Unauthorized)
    );
    assert!(store.ledger_overview(machine, owner).await.is_ok());
    assert_eq!(
        store.ledger_enroll("wrong", owner, &lab.c, true).await,
        Err(ResourceError::Unauthorized)
    );
    let foreign = ConversationId(Uuid::new_v4());
    assert_eq!(
        store.ledger_enroll(browser, owner, &foreign, true).await,
        Err(ResourceError::NotFound)
    );
    lab.finish().await;
}

#[tokio::test]
async fn the_agent_grant_works_only_during_a_running_deep_turn_of_its_conversation() {
    let case = LedgerCase::new().await;
    let (store, token, owner) = (case.store(), case.browser(), case.owner());
    let c = case.conversation("Alpha").await;
    let other = case.conversation("Beta").await;
    let grant = case.grant(&c).await;
    let other_grant = case.grant(&other).await;
    for conversation in [&c, &other] {
        assert!(store
            .ledger_enroll(token, owner, conversation, true)
            .await
            .unwrap());
    }
    let create_task = |key: &str| {
        env(
            &format!("create-{key}"),
            LedgerCommand::TaskCreate(create(key)),
        )
    };
    // No running Deep turn: the grant does nothing.
    assert_eq!(
        store
            .ledger_agent_command(&grant, &c, &create_task("a"))
            .await,
        Err(ResourceError::Conflict("ledger_no_running_turn"))
    );
    assert_eq!(
        store.ledger_agent_snapshot(&grant, &c).await,
        Err(ResourceError::Conflict("ledger_no_running_turn"))
    );
    case.running_turn(&c, "turn-a").await;
    case.running_turn(&other, "turn-b").await;
    // A wrong grant, or another conversation's grant, is unauthorized.
    for wrong in ["0".repeat(64), "not-a-grant".into(), other_grant.clone()] {
        assert_eq!(
            store
                .ledger_agent_command(&wrong, &c, &create_task("a"))
                .await,
            Err(ResourceError::Unauthorized)
        );
    }
    let task = store
        .ledger_agent_command(&grant, &c, &create_task("a"))
        .await
        .unwrap()
        .task
        .unwrap()
        .id;
    let r = store
        .ledger_agent_command(
            &grant,
            &c,
            &env(
                "ask-1",
                LedgerCommand::RequestOpen(ask("address", Some(task))),
            ),
        )
        .await
        .unwrap()
        .request
        .unwrap();
    // The agent of another conversation does not see this task.
    let checkpoint = TaskCheckpoint {
        task_id: task,
        expected_revision: None,
        checkpoint: "x".into(),
        next_step: None,
    };
    assert_eq!(
        store
            .ledger_agent_command(
                &other_grant,
                &other,
                &env("cp", LedgerCommand::TaskCheckpoint(checkpoint))
            )
            .await,
        Err(ResourceError::NotFound)
    );
    // An agent never answers for the owner.
    assert_eq!(
        store
            .ledger_agent_command(
                &grant,
                &c,
                &env("w1", respond(r.id, 1, text("Main street 1")))
            )
            .await,
        Err(ResourceError::Unauthorized)
    );
    // The owner neither creates tasks nor opens requests in M1.
    let owner_env = env("o1", LedgerCommand::TaskCreate(create("b")));
    assert_eq!(
        store.ledger_owner_command(token, owner, &owner_env).await,
        Err(ResourceError::Invalid)
    );
    assert_eq!(
        store.ledger_owner_command("wrong", owner, &owner_env).await,
        Err(ResourceError::Unauthorized)
    );
    // A malformed envelope is invalid before any lookup.
    let blank = env("", LedgerCommand::TaskCreate(create("c")));
    assert_eq!(
        store.ledger_agent_command(&grant, &c, &blank).await,
        Err(ResourceError::Invalid)
    );
    // Unknown task: not found; nothing was written by the refusals.
    let unknown = complete(LedgerTaskId(Uuid::new_v4()));
    assert_eq!(
        store
            .ledger_owner_command(token, owner, &env("o2", unknown))
            .await,
        Err(ResourceError::NotFound)
    );
    let receipts: i64 = sqlx::query_scalar("SELECT count(*) FROM ledger_command_receipts")
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert_eq!(receipts, 2);
    case.finish().await;
}
