use super::*;
use sqlx::Connection;

#[tokio::test]
async fn candidate_decode_errors_are_local_and_duplicate_evidence_has_a_stable_winner() {
    let mut conn = Conn::connect("sqlite::memory:").await.unwrap();
    let scope = Uuid::new_v4().to_string();
    let sql = format!(
        "WITH samples(generation,code,scope_id,source,source_id,source_ms,fields) AS (VALUES
          ('01','unknown_run',?1,'run','bad_sqlite_type','text',NULL),
          ('02','unknown_run','not-a-uuid','run','bad_scope',1,NULL),
          ('03','future_code',?1,'run','unknown_code',1,NULL),
          ('04','unknown_run',?1,'run','bad_fields',1,'{{'),
          ('05','unknown_run',?1,'future_pointer','unknown_evidence',1,NULL),
          ('06','unknown_run',?1,'run','bad_timestamp',9223372036854775807,NULL),
          ('07','unknown_run',?1,'run','z-run',1,NULL),
          ('07','unknown_run',?1,'run','a-run',1,NULL)
        ), candidates AS (
          SELECT *, 'task' AS scope, ?1 AS conversation_id,
            NULL AS extra_source, NULL AS extra_id, NULL AS extra_ms, NULL AS detail,
            0 AS paused, 0 AS future_wait, 0 AS continuation, 0 AS release_cut, 0 AS runnable,
            0 AS live_run, 0 AS timers_paused, 0 AS scheduled_timer, 0 AS pending_timer
          FROM samples
        )
        SELECT * FROM candidates a {CANDIDATE_ORDER}"
    );
    let mut rows = Vec::new();
    read_candidates(
        &mut conn,
        sqlx::query(&sql).bind(scope),
        "owner",
        1,
        |row| {
            rows.push(row);
            Ok(())
        },
    )
    .await
    .unwrap();
    assert_eq!(rows.len(), 5);
    for (row, reason) in rows.iter().zip([
        "Unknown signal code.",
        "Stored work fields could not be decoded.",
        "Unknown evidence kind.",
        "Evidence timestamp is outside the supported range.",
    ]) {
        assert_eq!(row.kind, StateUnverifiable);
        assert_eq!(row.rationale, reason);
        assert!(row.evidence.is_empty());
    }
    assert!(matches!(
        rows[4].evidence.as_slice(),
        [orkestr_v2_contracts::task_center::SignalEvidence::Work { evidence }]
            if evidence.source_id == "a-run"
    ));
    assert_eq!(
        read_candidates(
            &mut conn,
            sqlx::query("SELECT * FROM missing_table"),
            "owner",
            1,
            |_| Ok(())
        )
        .await,
        Err(ResourceError::Unavailable)
    );
}

#[tokio::test]
async fn malformed_work_fields_leave_task_thread_and_counter_reads_available() {
    let lab = Lab::new().await;
    let bad_syntax = lab.task("invalid-json").await;
    let bad_shape = lab.task("invalid-fields").await;
    let healthy = lab.task("healthy").await;
    let upstream = lab.task("upstream").await;
    for (key, task) in [
        ("syntax", bad_syntax),
        ("shape", bad_shape),
        ("healthy", healthy),
    ] {
        assert!(
            lab.agent(key, record(task, key, Some(upstream)))
                .await
                .unwrap()
                .applied
        );
    }
    let store = lab.store();
    let owner = lab.case.owner();
    let browser = lab.case.browser();
    let mut tx = store.pool.begin().await.unwrap();
    sqlx::query("PRAGMA ignore_check_constraints=ON")
        .execute(&mut *tx)
        .await
        .unwrap();
    for (task, fields) in [
        (bad_syntax, "{"),
        (
            bad_shape,
            r#"{"next_check":"unknown","wait":{"kind":"conditions","conditions":["oops",{"condition":"Bad actor","actor":{"kind":"future"},"reason":"Bad shape"}]}}"#,
        ),
    ] {
        sqlx::query("INSERT INTO ledger_work_fields(owner_id,conversation_id,task_id,fields) VALUES(?,?,?,?)")
            .bind(owner.to_string()).bind(lab.c.to_string()).bind(task.to_string())
            .bind(fields).execute(&mut *tx).await.unwrap();
    }
    sqlx::query(
        "INSERT INTO ledger_goals(id,owner_id,conversation_id,state,revision,last_actor)
         VALUES(?,?,?,json_object('status','active','objective','Malformed goal scope'),1,'owner')",
    )
    .bind("bad-scope-id-0000-0000-00000000000000")
    .bind(owner.to_string())
    .bind(lab.c.to_string())
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query("PRAGMA ignore_check_constraints=OFF")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let rows = at(&lab, lab_now(), &[]).await;
    assert_eq!(rows.len(), 3);
    for task in [bad_syntax, bad_shape] {
        assert!(rows
            .iter()
            .any(|row| row.scope == SignalScope::Task { id: task }
                && row.kind == StateUnverifiable
                && row.rationale.contains("work fields")));
    }
    assert!(rows
        .iter()
        .any(|row| row.scope == SignalScope::Task { id: healthy } && row.kind == WaitingOnAgent));

    let page = store
        .task_center_tasks(browser, owner, &TaskListQuery::default())
        .await
        .unwrap();
    assert_eq!((page.total, page.rows.len()), (4, 4));
    assert!(page
        .rows
        .iter()
        .all(|row| row.signals.raised_total == u64::from(row.task_id != upstream)));
    let threads = store
        .task_center_threads(browser, owner, &ThreadListQuery::default())
        .await
        .unwrap();
    let thread = threads
        .rows
        .iter()
        .find(|row| row.conversation.id == lab.c)
        .unwrap();
    assert_eq!(thread.signals.raised_total, 3);
    let counters = store
        .task_center_counters(browser, owner)
        .await
        .unwrap()
        .counters;
    assert!(counters.exact);
    assert_eq!(counters.total, 4);
    lab.finish().await;
}

#[tokio::test]
async fn filtered_signals_return_not_found_for_ineligible_conversations() {
    let lab = Lab::new().await;
    let store = lab.store();
    let owner = lab.case.owner();
    let browser = lab.case.browser();
    let unenrolled = lab.case.conversation("Unenrolled").await;
    let opted_out = lab.case.conversation("Opted-out").await;
    let restricted = lab.case.conversation("Restricted").await;
    for conversation in [&opted_out, &restricted] {
        store
            .ledger_enroll(browser, owner, conversation, true)
            .await
            .unwrap();
    }
    sqlx::query(
        "INSERT INTO ledger_enrollment_policy VALUES(?,?,1,'manual','off',0,0,1,'synthetic')",
    )
    .bind(owner.to_string())
    .bind(opted_out.to_string())
    .execute(&store.pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO restricted_threads(conversation_id,owner_id,enabled,revision,policy_json,session_id,updated_at_ms)
        VALUES(?,?,1,1,'{}','synthetic-restricted',0)")
        .bind(restricted.to_string()).bind(owner.to_string())
        .execute(&store.pool).await.unwrap();
    for conversation in [
        unenrolled,
        opted_out,
        restricted,
        orkestr_v2_contracts::ConversationId(Uuid::new_v4()),
    ] {
        let query = SignalListQuery {
            conversation: Some(conversation),
            ..Default::default()
        };
        assert_eq!(
            store.task_center_signals(browser, owner, &query, &[]).await,
            Err(ResourceError::NotFound)
        );
    }
    assert!(at(&lab, lab_now(), &[]).await.is_empty());
    lab.finish().await;
}

#[tokio::test]
async fn time_only_suppression_changes_stale_cursors_and_refresh_the_watch_digest() {
    let lab = Lab::new().await;
    let until = lab_now() + HOUR;
    for key in ["one", "two"] {
        let task = lab.task(key).await;
        assert!(
            lab.agent(&format!("wait-{key}"), wait(task, until))
                .await
                .unwrap()
                .applied
        );
    }
    let early = until + OCCURRENCE_GRACE_MS;
    let store = lab.store();
    let changes = store.changes();
    let owner = lab.case.owner().to_string();
    let revision = changes.revision();
    let cache = changes.raised_signals();
    let mut tx = store.pool.begin().await.unwrap();
    let query = SignalListQuery {
        limit: Some(1),
        ..Default::default()
    };
    let first = list(&mut tx, &owner, early, &query, "[]").await.unwrap();
    assert_eq!(first.total, 2);
    assert_eq!(first.rows[0].state, Suppressed);
    let next = SignalListQuery {
        cursor: first.next_cursor,
        ..query
    };
    assert_eq!(
        list(&mut tx, &owner, early + 1, &next, "[]").await,
        Err(crate::ledger::task_center::page::STALE)
    );
    let suppressed = cache
        .digest(&mut tx, changes, revision, &owner, early, "[]")
        .await
        .unwrap();
    assert_eq!(
        cache
            .digest(&mut tx, changes, revision, &owner, early + 1, "[]")
            .await
            .unwrap(),
        suppressed
    );
    let late = early + 10_000;
    let raised = cache
        .digest(&mut tx, changes, revision, &owner, late, "[]")
        .await
        .unwrap();
    assert_ne!(raised, suppressed);
    assert_eq!(
        raised,
        raised_digest(&mut tx, &owner, late, "[]").await.unwrap()
    );
    tx.commit().await.unwrap();
    sqlx::query("UPDATE ledger_tasks SET control='paused',paused_by='owner'")
        .execute(&store.pool)
        .await
        .unwrap();
    let mut tx = store.pool.begin().await.unwrap();
    assert_eq!(
        cache
            .digest(&mut tx, changes, changes.revision(), &owner, late, "[]")
            .await
            .unwrap(),
        suppressed
    );
    tx.commit().await.unwrap();
    lab.finish().await;
}

async fn seed_worker(lab: &Lab, label: &str) -> String {
    let run = Uuid::new_v4().to_string();
    let binding = Uuid::new_v4().to_string();
    let delegation = Uuid::new_v4().to_string();
    let parent = lab.run.to_string();
    let mut tx = lab.store().pool.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO session_bindings(id,owner_id,conversation_id,role,provider_kind,
        parent_session_id,state,request_key,request_digest)
        SELECT ?2,owner_id,conversation_id,'worker',provider_kind,session_id,'lost',?3,input_digest
        FROM production_runs WHERE id=?1",
    )
    .bind(&parent)
    .bind(&binding)
    .bind(label)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query("INSERT INTO worker_provider_delegations(id,owner_id,conversation_id,parent_run_id,
        parent_session_id,context_id,incarnation_id,parent_binding_generation,parent_lease_generation,
        parent_dispatch_fence,parent_deadline_ms,worker_session_id,worker_binding_generation,
        source_message_id,source_event_id,request_key,input_digest,requested_lifetime_ms,expires_at_ms,state)
        SELECT ?2,owner_id,conversation_id,id,session_id,context_id,incarnation_id,binding_generation,
        lease_generation,dispatch_fence,lease_deadline_ms,?3,1,message_id,event_id,?4,input_digest,1000,lease_deadline_ms,'blocked'
        FROM production_runs WHERE id=?1")
        .bind(&parent).bind(&delegation).bind(&binding).bind(label).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO production_runs(id,context_id,incarnation_id,owner_id,conversation_id,
        session_id,native_session_id,provider_kind,binding_generation,message_id,event_id,scope_sequence,
        claim_generation,request_key,input_digest,lease_generation,dispatch_fence,lease_deadline_ms,
        attempt,state,dispatch_state,role,parent_session_id,worker_delegation_id)
        SELECT ?2,context_id,incarnation_id,owner_id,conversation_id,?3,?3,provider_kind,1,message_id,
        event_id,scope_sequence,0,?5,input_digest,1,dispatch_fence,lease_deadline_ms,1,
        'failed','delivery_unknown','worker',session_id,?4 FROM production_runs WHERE id=?1")
        .bind(&parent).bind(&run).bind(&binding).bind(&delegation).bind(label).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    run
}

async fn seed_acceptance(lab: &Lab, run: &str) {
    let mut tx = lab.store().pool.begin().await.unwrap();
    let conversation = lab.c.to_string();
    let owner = lab.case.owner().to_string();
    let completion = Uuid::new_v4().to_string();
    let receipt = Uuid::new_v4().to_string();
    for (event, kind, schema) in [
        (&completion, "provider_observed", 5),
        (&receipt, "execution_accepted", 9),
    ] {
        sqlx::query(
            "INSERT INTO events(id,owner_id,conversation_id,sequence,kind,schema_version)
            SELECT ?1,?2,?3,max(sequence)+1,?4,?5 FROM events WHERE conversation_id=?3",
        )
        .bind(event)
        .bind(&owner)
        .bind(&conversation)
        .bind(kind)
        .bind(schema)
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    sqlx::query("INSERT INTO production_observations(event_id,run_id,run_sequence,semantic_digest,
        kind,lease_generation,dispatch_fence,receipt_state)
        SELECT ?2,id,99,input_digest,'completed_proposal',lease_generation,dispatch_fence,'awaiting_acceptance'
        FROM production_runs WHERE id=?1")
        .bind(run).bind(&completion).execute(&mut *tx).await.unwrap();
    sqlx::query("UPDATE production_runs SET state='succeeded' WHERE id=?")
        .bind(run)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("INSERT INTO production_acceptances VALUES(?,?,?,?,?,?,1,2)")
        .bind(run)
        .bind(owner)
        .bind(conversation)
        .bind(completion)
        .bind(receipt)
        .bind(format!("synthetic-accept-{run}"))
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn unlinked_worker_failures_expire_and_clear_on_worker_or_parent_acceptance() {
    for accepted_role in ["worker", "parent"] {
        let lab = Lab::new().await;
        let worker = seed_worker(&lab, "failed-worker").await;
        let pool = &lab.store().pool;
        sqlx::query("UPDATE production_runs SET state='blocked' WHERE id=?")
            .bind(lab.run.to_string())
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("UPDATE ledger_enrollments SET enrolled_ms=1 WHERE conversation_id=?")
            .bind(lab.c.to_string())
            .execute(pool)
            .await
            .unwrap();
        // Keep the underlying input as a retained fact, outside the live queue.
        sqlx::query("UPDATE reasoning_inbox SET state='consumed' WHERE conversation_id=?")
            .bind(lab.c.to_string())
            .execute(pool)
            .await
            .unwrap();
        let failed_ms: i64 = sqlx::query_scalar(&format!(
            "SELECT {} FROM production_runs r JOIN events e ON e.id=r.event_id WHERE r.id=?",
            occurred_ms("e")
        ))
        .bind(&worker)
        .fetch_one(pool)
        .await
        .unwrap();
        let expires = failed_ms + WORKER_FAILURE_HORIZON_MS;
        let before = at(&lab, expires - 1, &[]).await;
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].kind, ExecutionFailed);
        assert_eq!(before[0].state, Raised);
        assert_eq!(
            before[0].scope,
            SignalScope::Conversation { id: lab.c.clone() }
        );
        assert!(at(&lab, expires, &[]).await.is_empty());

        let accepted = if accepted_role == "worker" {
            seed_worker(&lab, "replacement-worker").await
        } else {
            lab.run.to_string()
        };
        seed_acceptance(&lab, &accepted).await;
        assert!(at(&lab, lab_now(), &[]).await.is_empty());
        lab.finish().await;
    }
}

#[tokio::test]
async fn goal_finished_grace_starts_at_acceptance() {
    let lab = Lab::new().await;
    let goal = LedgerGoalId(Uuid::new_v4());
    let owner = lab.case.owner().to_string();
    let conversation = lab.c.to_string();
    let approved = lab_now() - HOUR;
    let pool = &lab.store().pool;
    sqlx::query("UPDATE ledger_enrollments SET enrolled_ms=?2 WHERE conversation_id=?1")
        .bind(&conversation)
        .bind(approved)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO ledger_goals(id,owner_id,conversation_id,state,revision,last_actor,last_agent_run_id)
        VALUES(?,?,?,json_object('status','active','objective','Synthetic long-running objective'),1,'agent',?)")
        .bind(goal.to_string()).bind(&owner).bind(&conversation).bind(lab.run.to_string())
        .execute(pool).await.unwrap();
    sqlx::query("INSERT INTO ledger_goal_events(owner_id,conversation_id,goal_id,goal_revision,event,actor,occurred_ms)
        VALUES(?,?,?,1,'goal.approved','owner',?)")
        .bind(&owner).bind(&conversation).bind(goal.to_string()).bind(approved)
        .execute(pool).await.unwrap();
    lab.case.finish_turn(&lab.c, "goal-finished").await;
    let accepted: i64 = sqlx::query_scalar(&format!(
        "SELECT {} FROM production_acceptances a JOIN events e ON e.id=a.event_id
         WHERE a.run_id=?",
        occurred_ms("e")
    ))
    .bind(lab.run.to_string())
    .fetch_one(pool)
    .await
    .unwrap();
    let due = accepted + OCCURRENCE_GRACE_MS;
    assert!(!at(&lab, due - 1, &[])
        .await
        .iter()
        .any(|row| row.kind == AgentFinishedObjectiveOpen));
    assert!(at(&lab, due, &[])
        .await
        .iter()
        .any(|row| row.kind == AgentFinishedObjectiveOpen
            && row.scope == SignalScope::Goal { id: goal }
            && row.state == Raised));
    lab.finish().await;
}
