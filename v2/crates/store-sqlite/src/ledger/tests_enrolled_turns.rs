//! Only a Deep turn of a conversation enrolled in the task ledger learns the
//! ledger tool (ORK-887). Core reads the enrollment in the dispatch
//! transaction, so unenrolling removes the note from the next turn.
use super::tests_fixture::*;
use orkestr_v2_contracts::InputAuthor;

#[tokio::test]
async fn the_dispatch_reads_enrollment_for_each_deep_turn() {
    let lab = Lab::new().await;
    lab.case.finish_turn(&lab.c, "turn-1").await;
    lab.message("m-2", "Next step", Some(InputAuthor::Owner))
        .await;
    assert!(lab.case.start_turn_enrolled(&lab.c, "turn-2").await);
    // Unenrolled: the next turn no longer learns the tool.
    lab.case.finish_turn(&lab.c, "turn-2").await;
    assert!(lab
        .store()
        .ledger_enroll(lab.case.browser(), lab.case.owner(), &lab.c, false)
        .await
        .unwrap());
    lab.message("m-3", "Another step", Some(InputAuthor::Owner))
        .await;
    assert!(!lab.case.start_turn_enrolled(&lab.c, "turn-3").await);
    // A conversation that was never enrolled.
    let other = lab.case.conversation("Other").await;
    lab.case
        .message(&other, "o-1", "Hello", Some(InputAuthor::Owner), true)
        .await;
    assert!(!lab.case.start_turn_enrolled(&other, "other-1").await);
    lab.finish().await;
}

#[tokio::test]
async fn current_work_uses_an_exact_message_link_and_stays_in_its_conversation() {
    use super::*;
    let lab = Lab::new().await;
    let task = lab.task("current-work").await;
    let before = lab
        .store()
        .ledger_agent_snapshot(&lab.grant, &lab.c)
        .await
        .unwrap();
    let before = before.current_work.unwrap();
    assert!(before.current_task_id.is_none());
    let other = lab.case.conversation("Other-scope").await;
    let other_grant = lab.case.grant(&other).await;
    assert!(lab
        .store()
        .ledger_agent_snapshot(&other_grant, &lab.c)
        .await
        .is_err());

    let source = lab
        .message("work-link", "Inspect the sample", Some(InputAuthor::Owner))
        .await;
    let revision = lab
        .store()
        .ledger_agent_snapshot(&lab.grant, &lab.c)
        .await
        .unwrap()
        .tasks
        .into_iter()
        .find(|row| row.id == task)
        .unwrap()
        .revision;
    lab.agent(
        "link-work",
        LedgerCommand::TaskLinkMessage(TaskMessageLink {
            task_id: task,
            expected_revision: revision,
            message_id: source,
        }),
    )
    .await
    .unwrap();
    lab.case.finish_turn(&lab.c, "turn-1").await;
    let dispatch = lab.case.dispatch_next(&lab.c, "turn-2").await;
    let from_dispatch = dispatch.current_work().unwrap();
    assert_eq!(from_dispatch["state"], "available");
    assert_eq!(from_dispatch["current_task_id"], task.to_string());
    assert_eq!(from_dispatch["input_message_id"], source.to_string());
    assert_eq!(
        from_dispatch["tasks"][0]["acceptance"],
        "The report opens and has three sections"
    );
    assert!(from_dispatch["selected_goal_id"].is_null());
    let after = lab
        .store()
        .ledger_agent_snapshot(&lab.grant, &lab.c)
        .await
        .unwrap();
    let after = after.current_work.unwrap();
    assert_eq!(after.current_task_id, Some(task));
    assert_eq!(
        after.snapshot_sequence,
        from_dispatch["snapshot_sequence"].as_i64()
    );
    lab.finish().await;
}

#[tokio::test]
async fn enrolled_dispatch_with_a_revoked_grant_projects_no_ledger_facts() {
    let lab = Lab::new().await;
    lab.case.finish_turn(&lab.c, "turn-1").await;
    lab.store()
        .revoke_agent_timer_grant(lab.case.browser(), lab.case.owner(), &lab.c)
        .await
        .unwrap();
    lab.message("after-revocation", "Next input", Some(InputAuthor::Owner))
        .await;
    let dispatch = lab.case.dispatch_next(&lab.c, "turn-2").await;
    assert!(dispatch.current_work().is_none());
    assert!(lab
        .store()
        .ledger_agent_snapshot(&lab.grant, &lab.c)
        .await
        .is_err());
    lab.finish().await;
}
