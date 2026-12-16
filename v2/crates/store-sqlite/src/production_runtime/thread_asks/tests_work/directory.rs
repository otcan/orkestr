use super::*;

#[tokio::test]
async fn thread_work_reads_are_bounded_scoped_and_do_not_send_or_dispatch() {
    let f = Fixture::new().await;
    for n in 0..4 {
        f.case
            .store()
            .ledger_owner_command(
                f.case.browser(),
                f.case.owner(),
                &envelope(
                    &format!("goal-{n}"),
                    LedgerCommand::GoalSet(GoalSet {
                        target: GoalSetTarget::Create {
                            conversation_id: f.target.clone(),
                        },
                        fields: GoalFields {
                            title: format!("Purpose {n}"),
                            objective: "Read the relevant synthetic evidence".into(),
                            status: GoalStatus::Active,
                            progress: None,
                            next_step: None,
                        },
                        position: None,
                        tell_thread: false,
                    }),
                ),
            )
            .await
            .unwrap();
        f.case
            .store()
            .ledger_owner_command(
                f.case.browser(),
                f.case.owner(),
                &envelope(
                    &format!("task-{n}"),
                    LedgerCommand::TaskOwnerCreate(TaskOwnerCreate {
                        conversation_id: f.target.clone(),
                        title: format!("Task {n}"),
                        done_when: "Report ready".into(),
                        due_ms: None,
                        goal_id: None,
                        source_message_ids: vec![],
                        origin: TaskLinkOrigin::Owner,
                        start_now: false,
                    }),
                ),
            )
            .await
            .unwrap();
    }
    f.case
        .message(
            &f.target,
            "private-history",
            "Synthetic raw chat history must not be included",
            Some(orkestr_v2_contracts::InputAuthor::Owner),
            true,
        )
        .await;
    let before = f.counts().await;
    let directory = f
        .case
        .store()
        .thread_work_directory(&f.source_grant, &f.source, None, 1)
        .await
        .unwrap();
    assert_eq!(directory.threads.len(), 1);
    assert_eq!(directory.threads[0].conversation_id, f.target);
    assert_eq!(directory.threads[0].purpose.as_deref(), Some("Purpose 0"));
    assert!(directory.next_after.is_none());
    let brief = f
        .case
        .store()
        .thread_work_brief(&f.source_grant, &f.source, &f.target)
        .await
        .unwrap();
    assert_eq!((brief.tasks.len(), brief.goals.len()), (3, 3));
    assert!(brief.more_tasks && brief.more_goals);
    assert!(!serde_json::to_string(&brief)
        .unwrap()
        .contains("raw chat history"));
    assert_eq!(f.counts().await, before);
    assert_eq!(
        f.case
            .store()
            .thread_work_brief(&f.source_grant, &f.source, f.case.home())
            .await,
        Err(ResourceError::Conflict("thread_ask_target_not_allowed"))
    );
    assert_eq!(
        f.case
            .store()
            .thread_work_directory(&f.source_grant, &f.target, None, 20)
            .await,
        Err(ResourceError::Unauthorized)
    );
    assert_eq!(
        f.case
            .store()
            .thread_work_directory(&f.source_grant, &f.source, None, 51)
            .await,
        Err(ResourceError::Invalid)
    );
    f.case.finish().await;
}

#[tokio::test]
async fn thread_directory_filters_permissions_before_the_page_limit() {
    let f = Fixture::new().await;
    let mut candidates = vec![f.target.clone()];
    for n in 0..8 {
        candidates.push(f.case.conversation(&format!("unrelated-{n}")).await);
    }
    candidates.sort_by_key(|id| id.to_string());
    let allowed = candidates[candidates.len() - 2..].to_vec();
    let grant = f
        .case
        .store()
        .issue_thread_ask_grant(
            f.case.token(),
            f.case.owner(),
            &f.source,
            &ThreadAskGrantRequest {
                targets: Some(allowed.clone()),
            },
        )
        .await
        .unwrap()
        .grant;
    let first = f
        .case
        .store()
        .thread_work_directory(&grant, &f.source, None, 1)
        .await
        .unwrap();
    assert_eq!(first.threads[0].conversation_id, allowed[0]);
    assert_eq!(first.next_after, Some(allowed[0].clone()));
    let second = f
        .case
        .store()
        .thread_work_directory(&grant, &f.source, first.next_after.as_ref(), 1)
        .await
        .unwrap();
    assert_eq!(second.threads[0].conversation_id, allowed[1]);
    assert!(second.next_after.is_none());
    f.case
        .store()
        .revoke_thread_ask_grant(f.case.token(), f.case.owner(), &f.source)
        .await
        .unwrap();
    assert_eq!(
        f.case
            .store()
            .thread_work_directory(&grant, &f.source, None, 1)
            .await,
        Err(ResourceError::Unauthorized)
    );
    f.case.finish().await;
}

#[tokio::test]
async fn even_an_unrestricted_thread_grant_cannot_read_another_owner() {
    let f = Fixture::new().await;
    let owner = Uuid::new_v4();
    let foreign = ConversationId(Uuid::new_v4());
    let mut conn = f.case.store().pool.acquire().await.unwrap();
    sqlx::query("PRAGMA ignore_check_constraints=ON")
        .execute(&mut *conn)
        .await
        .unwrap();
    sqlx::query("INSERT INTO owners(id,username,password_hash,singleton) VALUES(?,'synthetic-other-owner','synthetic-hash',2)")
        .bind(owner.to_string()).execute(&mut *conn).await.unwrap();
    sqlx::query("PRAGMA ignore_check_constraints=OFF")
        .execute(&mut *conn)
        .await
        .unwrap();
    sqlx::query("INSERT INTO conversations(id,owner_id) VALUES(?,?)")
        .bind(foreign.to_string())
        .bind(owner.to_string())
        .execute(&mut *conn)
        .await
        .unwrap();
    drop(conn);
    let grant = f
        .case
        .store()
        .issue_thread_ask_grant(
            f.case.token(),
            f.case.owner(),
            &f.source,
            &ThreadAskGrantRequest { targets: None },
        )
        .await
        .unwrap()
        .grant;
    assert_eq!(
        f.case
            .store()
            .thread_work_brief(&grant, &f.source, &foreign)
            .await,
        Err(ResourceError::NotFound)
    );
    let page = f
        .case
        .store()
        .thread_work_directory(&grant, &f.source, None, 50)
        .await
        .unwrap();
    assert!(!page
        .threads
        .iter()
        .any(|item| item.conversation_id == foreign));
    f.case.finish().await;
}
