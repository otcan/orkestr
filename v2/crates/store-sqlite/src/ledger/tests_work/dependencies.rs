use super::*;

#[tokio::test]
async fn detail_reads_m2_and_request_provenance_without_side_effects() {
    let lab = Lab::new().await;
    let task = lab.task("notes").await;
    let upstream = lab.task("data").await;
    let id = goal(&lab).await;
    lab.owner(
        "link",
        fields(
            task_subject(task),
            1,
            json!({"goal":{"kind":"linked","goal_id":id}}),
        ),
    )
    .await
    .unwrap();
    lab.agent("outcome", record(task, "data", Some(upstream)))
        .await
        .unwrap();
    lab.agent("wait", wait(task, lab_now() + 3_600_000))
        .await
        .unwrap();
    lab.agent("fact", record(upstream, "fact", None))
        .await
        .unwrap();
    lab.agent("satisfied", satisfy(upstream, "fact"))
        .await
        .unwrap();
    let request = lab
        .open("owner-input", ask("missing-number", Some(task)))
        .await;
    let writes = lab.count("SELECT count(*) FROM ledger_events").await;

    let detail = inspect(&lab, WorkSubject::Goal { id }).await.dependencies;
    assert_eq!(detail.total, 4);
    assert_eq!(detail.blockers, BlockerKnowledge::Waiting);
    assert!(detail.rows.iter().any(|row| matches!(row.source,
        WorkDependencySource::Request { id, blocking: true, .. } if id == request.id)));
    assert!(detail.rows.iter().any(|row| matches!(&row.source,
        WorkDependencySource::M2 { dependency } if dependency.kind == DependencyKind::ScheduledTime)));
    assert!(detail.rows.iter().any(|row| matches!(&row.source,
        WorkDependencySource::M2 { dependency } if dependency.state == DependencyState::Satisfied
            && dependency.satisfied_run_id == Some(lab.run) && !dependency.evidence.is_empty())));
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_events").await,
        writes
    );
    lab.finish().await;
}

#[tokio::test]
async fn task_outcome_cycles_terminate_and_keep_exact_discovered_totals() {
    let lab = Lab::new().await;
    let a = lab.task("a").await;
    let b = lab.task("b").await;
    lab.agent("first-edge", record(a, "b", Some(b)))
        .await
        .unwrap();
    // Simulate older/corrupt or imported data by bypassing M2's write-time cycle check.
    sqlx::query(
        "INSERT INTO ledger_dependencies(id,owner_id,conversation_id,task_id,
        dependency_key,kind,description,upstream_task_id,state,created_ms,updated_ms)
        VALUES(?,?,?,?,'a','task_outcome','Wait for A',?,'waiting',1,1)",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(lab.case.owner().to_string())
    .bind(lab.c.to_string())
    .bind(b.to_string())
    .bind(a.to_string())
    .execute(&lab.store().pool)
    .await
    .unwrap();
    let detail = inspect(&lab, task_subject(a)).await.dependencies;
    assert!(detail.cycle_detected);
    assert!(!detail.traversal_truncated);
    assert_eq!(detail.total, 2);
    lab.finish().await;
}

#[tokio::test]
async fn thread_asks_need_an_exact_receipt_and_remain_inferred() {
    let lab = Lab::new().await;
    let task = lab.task("notes").await;
    let target = lab.case.conversation("Synthetic-target-thread").await;
    lab.case.thread_ask(&lab.c, &target).await.unwrap();
    let id: String = sqlx::query_scalar("SELECT id FROM thread_asks WHERE owner_id=?")
        .bind(lab.case.owner().to_string())
        .fetch_one(&lab.store().pool)
        .await
        .unwrap();
    let subject = task_subject(task);
    let record = |reference| {
        LedgerCommand::WorkEvidenceRecord(WorkEvidenceRecord {
            subject,
            expected_revision: 1,
            evidence: evidence(WorkEvidenceKind::ThreadAsk, reference),
        })
    };
    let before = inspect(&lab, subject).await;
    assert_eq!(before.dependencies.total, 0);
    assert_eq!(before.dependencies.blockers, BlockerKnowledge::Unknown);
    assert_eq!(
        lab.agent("wrong-ask", record(Uuid::new_v4().to_string()))
            .await,
        Err(ResourceError::NotFound)
    );
    let attach = lab.agent("exact-ask", record(id.clone())).await.unwrap();
    let row = inspect(&lab, subject).await.dependencies;
    assert_eq!(row.total, 1);
    assert_eq!(row.blockers, BlockerKnowledge::Unknown);
    assert!(row.rows[0].inferred);
    assert_eq!(
        row.rows[0].evidence[0].id,
        attach.work.unwrap().evidence_id.unwrap()
    );
    assert!(
        matches!(&row.rows[0].source, WorkDependencySource::ThreadAsk { id: ask_id, .. }
        if ask_id.to_string() == id)
    );
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_dependencies").await,
        0
    );
    lab.finish().await;
}

#[tokio::test]
async fn thread_dependency_totals_include_rows_past_the_preview_cap() {
    let lab = Lab::new().await;
    let task = lab.task("notes").await;
    for idx in 0..7 {
        let key = format!("condition-{idx}");
        lab.agent(&key, record(task, &key, None)).await.unwrap();
    }
    let page = lab
        .store()
        .task_center_threads(
            lab.case.browser(),
            lab.case.owner(),
            &ThreadListQuery::default(),
        )
        .await
        .unwrap();
    let row = page
        .rows
        .iter()
        .find(|row| row.conversation.id == lab.c)
        .unwrap();
    assert_eq!(row.counters.total, 1);
    assert_eq!(row.dependencies.total, 7);
    assert_eq!(row.dependencies.rows.len(), 4);
    assert!(row.dependencies.rows_truncated);
    lab.finish().await;
}

#[tokio::test]
async fn scoped_reads_and_evidence_refuse_existing_foreign_rows() {
    let lab = Lab::new().await;
    let task = lab.task("notes").await;
    let owner = Uuid::new_v4().to_string();
    let other_conversation = Uuid::new_v4().to_string();
    let other_task = Uuid::new_v4().to_string();
    // This fixture alone relaxes the singleton constraint to exercise a
    // different owner in the same store. Foreign keys remain enforced.
    let mut tx = lab
        .store()
        .pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .unwrap();
    sqlx::query("PRAGMA ignore_check_constraints=ON")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("INSERT INTO owners(id,username,password_hash,singleton) VALUES(?,'test-other','synthetic',2)")
        .bind(&owner).execute(&mut *tx).await.unwrap();
    sqlx::query("PRAGMA ignore_check_constraints=OFF")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("INSERT INTO conversations(id,owner_id) VALUES(?,?)")
        .bind(&other_conversation)
        .bind(&owner)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO ledger_tasks(id,owner_id,conversation_id,number,task_key,title,outcome,
      acceptance,lifecycle,control,priority,revision,created_by,created_ms,updated_ms)
      VALUES(?,?,?,1,'key','Foreign task','Outcome','Result','active','enabled',1,1,'agent',1,1)",
    )
    .bind(&other_task)
    .bind(&owner)
    .bind(&other_conversation)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let id = LedgerTaskId(Uuid::parse_str(&other_task).unwrap());
    assert_eq!(
        lab.store()
            .task_center_work(lab.case.browser(), lab.case.owner(), task_subject(id))
            .await,
        Err(ResourceError::NotFound)
    );
    let entry = LedgerCommand::WorkEvidenceRecord(WorkEvidenceRecord {
        subject: task_subject(task),
        expected_revision: 1,
        evidence: evidence(WorkEvidenceKind::Task, other_task),
    });
    assert_eq!(
        lab.owner("cross-owner", entry).await,
        Err(ResourceError::NotFound)
    );
    assert_eq!(
        lab.agent("foreign-dependency", record(task, "cross-owner", Some(id)))
            .await,
        Err(ResourceError::NotFound)
    );
    lab.finish().await;
}

#[tokio::test]
async fn a_large_dependency_graph_returns_a_bounded_lower_bound() {
    let lab = Lab::new().await;
    super::super::tests_task_center::seed_tasks(&lab.case, &lab.c, 1, 140).await;
    sqlx::query(
        "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<139)
         INSERT INTO ledger_dependencies(id,owner_id,conversation_id,task_id,dependency_key,
             kind,description,upstream_task_id,state,created_ms,updated_ms)
         SELECT printf('20000000-0000-4000-8000-%012d',i),?1,?2,
             printf('10000000-0000-4000-8000-%012d',i),'next','task_outcome','Next result',
             printf('10000000-0000-4000-8000-%012d',i+1),'waiting',1,1 FROM n",
    )
    .bind(lab.case.owner().to_string())
    .bind(lab.c.to_string())
    .execute(&lab.store().pool)
    .await
    .unwrap();
    let first = LedgerTaskId(Uuid::parse_str("10000000-0000-4000-8000-000000000001").unwrap());
    let projection = inspect(&lab, task_subject(first)).await.dependencies;
    assert!(projection.traversal_truncated);
    assert!(projection.rows_truncated);
    assert!(!projection.cycle_detected);
    assert_eq!(projection.total, 128);
    assert_eq!(projection.rows.len(), 50);
    lab.finish().await;
}

#[tokio::test]
async fn bounded_traversal_visits_branches_in_task_id_order() {
    let lab = Lab::new().await;
    super::super::tests_task_center::seed_tasks(&lab.case, &lab.c, 1, 129).await;
    sqlx::query(
        "WITH RECURSIVE n(i) AS (VALUES(129) UNION ALL SELECT i-1 FROM n WHERE i>2)
         INSERT INTO ledger_dependencies(id,owner_id,conversation_id,task_id,dependency_key,
             kind,description,upstream_task_id,state,created_ms,updated_ms)
         SELECT printf('20000000-0000-4000-8000-%012d',i),?1,?2,
             printf('10000000-0000-4000-8000-%012d',min(i-1,126)),printf('branch-%03d',129-i),
             'task_outcome','Next result',printf('10000000-0000-4000-8000-%012d',i),
             'waiting',1,1 FROM n",
    )
    .bind(lab.case.owner().to_string())
    .bind(lab.c.to_string())
    .execute(&lab.store().pool)
    .await
    .unwrap();
    let task =
        |i| LedgerTaskId(Uuid::parse_str(&format!("10000000-0000-4000-8000-{i:012}")).unwrap());
    lab.agent("included", record(task(127), "included", None))
        .await
        .unwrap();
    lab.agent("excluded-first", record(task(129), "excluded-first", None))
        .await
        .unwrap();
    lab.agent(
        "excluded-second",
        record(task(129), "excluded-second", None),
    )
    .await
    .unwrap();
    let detail = inspect(&lab, task_subject(task(1))).await.dependencies;
    assert!(detail.traversal_truncated);
    assert_eq!(detail.total, 129);
    lab.finish().await;
}
