use super::*;

#[tokio::test]
async fn progress_needs_two_late_lease_observations_and_a_verified_mark_resets_it() {
    let lab = Lab::new().await;
    let task = lab.task("long-experiment").await;
    let run = lab.run.to_string();
    let since = lab_now();
    let after_threshold = since + CODEX_RUNNING_MS + 10 * MINUTE;
    let pool = &lab.store().pool;
    sqlx::query("UPDATE production_runs SET state='running',lease_deadline_ms=?2 WHERE id=?1")
        .bind(&run)
        .bind(after_threshold + MINUTE)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE production_run_leases SET lease_deadline_ms=?2,
        dispatch_fence=(SELECT dispatch_fence FROM production_runs WHERE id=?1) WHERE run_id=?1 AND generation=1")
        .bind(&run).bind(since+MINUTE).execute(pool).await.unwrap();
    let first = at(&lab, after_threshold, &[]).await;
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].kind, RunningWithoutVerifiedProgress);
    assert_eq!(first[0].state, Suppressed);

    for (generation, deadline) in [
        (2, after_threshold - 3 * MINUTE),
        (3, after_threshold + MINUTE),
    ] {
        sqlx::query(
            "INSERT INTO production_run_leases(run_id,generation,lease_deadline_ms,dispatch_fence)
            SELECT id,?2,?3,dispatch_fence FROM production_runs WHERE id=?1",
        )
        .bind(&run)
        .bind(generation)
        .bind(deadline)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE production_runs SET lease_generation=?2,lease_deadline_ms=?3 WHERE id=?1",
        )
        .bind(&run)
        .bind(generation)
        .bind(deadline)
        .execute(pool)
        .await
        .unwrap();
        let seen = at(&lab, deadline - 1, &[]).await;
        assert_eq!(seen[0].key, first[0].key);
        assert_eq!(
            seen[0].state,
            if generation == 2 { Suppressed } else { Raised }
        );
    }

    let evidence = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO ledger_evidence_refs(id,owner_id,conversation_id,task_id,kind,source_id,source_ms,
        reason,receipt_sequence,recorded_by,recorded_ms,command_id)
        SELECT ?1,t.owner_id,t.conversation_id,t.id,'run',?3,?4,'Synthetic checkpoint',
           (SELECT min(sequence) FROM ledger_events WHERE entity_id=t.id),'owner',?4,'synthetic-checkpoint'
        FROM ledger_tasks t WHERE t.id=?2")
        .bind(&evidence).bind(task.to_string()).bind(&run).bind(after_threshold).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO ledger_progress_marks(owner_id,conversation_id,subject_kind,subject_id,evidence_id,
        kind,fingerprint,verified,occurred_ms,summary)
        SELECT owner_id,conversation_id,'task',task_id,id,'checkpoint',?2,1,?3,'Progress verified'
        FROM ledger_evidence_refs WHERE id=?1")
        .bind(evidence).bind("d".repeat(64)).bind(after_threshold).execute(pool).await.unwrap();
    assert!(at(&lab, after_threshold, &[]).await.is_empty());
    lab.finish().await;
}

#[tokio::test]
async fn linked_failure_recovers_when_a_replacement_is_live() {
    let mut lab = Lab::new().await;
    let task = lab.task("execution").await;
    sqlx::query("UPDATE ledger_enrollments SET enrolled_ms=1 WHERE conversation_id=?")
        .bind(lab.c.to_string())
        .execute(&lab.store().pool)
        .await
        .unwrap();
    assert!(at(&lab, lab_now(), &[]).await.is_empty());
    lab.case.fail_turn(&lab.c).await;
    let rows = at(&lab, lab_now(), &[]).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, ExecutionFailed);
    assert_eq!(rows[0].state, Raised);
    assert_eq!(rows[0].scope, SignalScope::Task { id: task });
    lab.case.running_turn(&lab.c, "replacement").await;
    (lab.run, lab.input) = lab.case.running_run(&lab.c).await;
    sqlx::query("INSERT INTO ledger_task_runs(task_id,owner_id,run_id,linked_ms) VALUES(?,?,?,?)")
        .bind(task.to_string())
        .bind(lab.case.owner().to_string())
        .bind(lab.run.to_string())
        .bind(lab_now() + MINUTE)
        .execute(&lab.store().pool)
        .await
        .unwrap();
    assert!(at(&lab, lab_now(), &[]).await.is_empty());
    lab.finish().await;
}

#[tokio::test]
async fn cut_retry_decision_and_failed_open_are_distinct_and_retirement_clears_them() {
    let lab = Lab::new().await;
    let pool = &lab.store().pool;
    let c = lab.c.to_string();
    let owner = lab.case.owner().to_string();
    let input = lab
        .message("timer-retry", "Synthetic scheduled check", None)
        .await
        .to_string();
    let (event, seq): (String, i64) =
        sqlx::query_as("SELECT event_id,sequence FROM reasoning_inbox WHERE message_id=?")
            .bind(&input)
            .fetch_one(pool)
            .await
            .unwrap();
    let claim = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO dormant_timers(owner_id,namespace,source_namespace,source_timer_id,source_enabled,
         source_digest,schedule_json,state,revision,generation,conversation_id,next_due_ms)
         VALUES(?,'synthetic-timer','synthetic','test-timer',1,'digest','{}','enabled',1,1,?,?)")
        .bind(&owner).bind(&c).bind(lab_now()+HOUR).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO dormant_timer_input_guards(owner_id,namespace,generation,conversation_id,stop_sequence,request_key)
        VALUES(?,'synthetic-timer',1,?,0,'synthetic-timer-guard')")
        .bind(&owner).bind(&c).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO dormant_timer_claims(owner_id,namespace,request_key,generation,due_ms,claim_id,
        conversation_id,source_digest) VALUES(?,'synthetic-timer','synthetic-claim',1,?,?,?,'digest')")
        .bind(&owner).bind(lab_now()).bind(&claim).bind(&c).execute(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO dormant_timer_inputs(claim_id,owner_id,namespace,generation,input_digest,
        message_id,event_id,scope_sequence) VALUES(?,?,'synthetic-timer',1,'digest',?,?,?)",
    )
    .bind(&claim)
    .bind(&owner)
    .bind(&input)
    .bind(&event)
    .bind(seq)
    .execute(pool)
    .await
    .unwrap();

    let window = Uuid::new_v4().to_string();
    let failure = Uuid::new_v4().to_string();
    let cut = Uuid::new_v4().to_string();
    let now = lab_now();
    sqlx::query("INSERT INTO execution_windows(id,owner_id,conversation_id,generation,state,input_message_id,
       input_event_id,opened_at_ms,work_deadline_ms,expires_at_ms)
       VALUES(?1,?2,?3,1,'closed',?4,?5,?6,?6+870000,?6+900000)")
        .bind(&window).bind(&owner).bind(&c).bind(&input).bind(&event).bind(now).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO execution_window_open_failures(id,window_id,owner_id,conversation_id,generation,
        actor,decision,cause,hard_deadline_passed,reconciled_at_ms)
        VALUES(?,?,?, ?,1,'owner','abandon_unaccepted','credential_unbound',0,?)")
        .bind(&failure).bind(&window).bind(&owner).bind(&c).bind(now).execute(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO execution_window_open_failure_inputs(event_id,failure_id,window_id,owner_id,
        conversation_id,request_key,semantic_digest,message_id,input_request_key,receipt_json)
        VALUES(?,?,?,?,?,'synthetic-window','synthetic',?,'synthetic-input','{}')",
    )
    .bind(&event)
    .bind(&failure)
    .bind(&window)
    .bind(&owner)
    .bind(&c)
    .bind(&input)
    .execute(pool)
    .await
    .unwrap();

    lab.case.finish_turn(&lab.c, "before-cut").await;
    let before = at(&lab, now, &[]).await;
    assert_eq!(before[0].reason, "Execution window failed to open");
    assert_eq!(before[0].state, Raised);
    sqlx::query(
        "INSERT INTO events(id,owner_id,conversation_id,sequence,kind,schema_version)
        VALUES(?,?,?,999,'cancellation_requested',6)",
    )
    .bind(&cut)
    .bind(&owner)
    .bind(&c)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO production_cancellations(run_id,event_id,request_key,lease_generation,
        dispatch_fence,lease_deadline_ms,receipt_state,inflight_status,request_revision,receipt_revision)
        SELECT r.id,?2,'release-synthetic',lease_generation,dispatch_fence,lease_deadline_ms,
        'cancelled','not_dispatched',1,2 FROM production_runs r WHERE r.id=?1")
        .bind(lab.run.to_string()).bind(&cut).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO production_stop_boundaries(event_id,owner_id,conversation_id,run_id,through_scope_sequence)
        VALUES(?,?,?,?,?)").bind(&cut).bind(&owner).bind(&c).bind(lab.run.to_string()).bind(seq)
        .execute(pool).await.unwrap();
    sqlx::query("INSERT INTO production_held_inputs(event_id,conversation_id,scope_sequence,message_id,boundary_event_id,reason)
        VALUES(?,?,?,?,?,'stop_boundary')").bind(&event).bind(&c).bind(seq).bind(&input).bind(&cut)
        .execute(pool).await.unwrap();
    assert_eq!(at(&lab, now, &[]).await[0].state, Suppressed);
    let elapsed = now + CUT_RELEASE_SLACK_MS + HOUR;
    assert_eq!(
        at(&lab, elapsed, std::slice::from_ref(&cut)).await[0].state,
        Suppressed
    );
    assert_eq!(at(&lab, elapsed, &[]).await[0].state, Raised);
    sqlx::query(
        "UPDATE production_cancellations SET request_key='owner-explicit-stop' WHERE event_id=?",
    )
    .bind(&cut)
    .execute(pool)
    .await
    .unwrap();
    assert!(at(&lab, elapsed, &[]).await.is_empty());
    sqlx::query(
        "UPDATE production_cancellations SET request_key='release-synthetic' WHERE event_id=?",
    )
    .bind(&cut)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("DELETE FROM production_held_inputs WHERE event_id=?")
        .bind(&event)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO execution_window_queue(owner_id,conversation_id,request_key,semantic_digest,
        message_id,event_id,input_request_key,state,queued_at_ms)
        VALUES(?,?,?,'test-digest',?,?,?,'queued',?)",
    )
    .bind(&owner)
    .bind(&c)
    .bind(format!("cut-retry:{cut}:{claim}"))
    .bind(&input)
    .bind(&event)
    .bind(format!("timer:{claim}"))
    .bind(now)
    .execute(pool)
    .await
    .unwrap();
    let queued = at(&lab, elapsed, &[]).await;
    assert_eq!(queued[0].reason, "Release-cut retry recorded");
    assert_eq!(queued[0].state, Suppressed);
    assert_ne!(queued[0].key, before[0].key);

    sqlx::query("UPDATE execution_window_queue SET state='withdrawn',withdrawal='admission_refused' WHERE event_id=?")
        .bind(&event).execute(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO cut_timer_retry_dispositions(event_id,reason) VALUES(?,'synthetic refusal')",
    )
    .bind(&event)
    .execute(pool)
    .await
    .unwrap();
    let refused = at(&lab, elapsed, &[]).await;
    assert_eq!(refused[0].reason, "Release-cut retry was refused");
    assert_eq!(refused[0].state, Raised);
    assert_ne!(queued[0].key, refused[0].key);
    assert_eq!(refused, at(&lab, elapsed, &[]).await);
    sqlx::query("INSERT INTO owner_input_retirements(id,owner_id,conversation_id,message_id,event_id,scope_sequence,
         request_key,reason,retired_at_ms,receipt_json) VALUES(?,?,?,?,?,?,'retired-test','Synthetic retirement',?,'{}')")
        .bind(Uuid::new_v4().to_string()).bind(&owner).bind(&c).bind(&input).bind(&event).bind(seq).bind(elapsed)
        .execute(pool).await.unwrap();
    sqlx::query("UPDATE reasoning_inbox SET state='retired' WHERE event_id=?")
        .bind(&event)
        .execute(pool)
        .await
        .unwrap();
    assert!(at(&lab, elapsed, &[]).await.is_empty());
    assert_eq!(
        lab.count("SELECT count(*) FROM cut_timer_retry_dispositions")
            .await,
        1
    );
    lab.finish().await;
}
