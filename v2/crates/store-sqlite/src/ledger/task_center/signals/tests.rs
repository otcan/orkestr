use super::*;
use crate::ledger::{tests_fixture::*, tests_task_center::seed_tasks};
use crate::production_runtime::ledger_fixture::LedgerCase;
use orkestr_v2_contracts::{
    ledger::*,
    task_center::{SignalKind::*, SignalScope, SignalState::*, TaskListQuery, ThreadListQuery},
    OwnerId,
};
use serde_json::json;
use uuid::Uuid;

#[path = "tests_runtime.rs"]
mod runtime;

async fn at(lab: &Lab, now: i64, cuts: &[String]) -> Vec<NeglectSignal> {
    let mut tx = lab.store().pool.begin().await.unwrap();
    list(
        &mut tx,
        &lab.case.owner().to_string(),
        now,
        &SignalListQuery {
            conversation: Some(lab.c.clone()),
            ..Default::default()
        },
        &cut_json(cuts).unwrap(),
    )
    .await
    .unwrap()
    .rows
}

async fn fields(lab: &Lab, task: LedgerTaskId, revision: i64, changes: serde_json::Value) {
    let mut value = json!({
        "kind":"work.fields.update","subject":{"kind":"task","id":task},
        "expected_revision":revision
    });
    value
        .as_object_mut()
        .unwrap()
        .extend(changes.as_object().unwrap().clone());
    assert!(
        lab.owner(
            &format!("fields-{revision}"),
            serde_json::from_value(value).unwrap()
        )
        .await
        .unwrap()
        .applied
    );
}

#[tokio::test]
async fn terminal_turn_only_flags_an_open_task_without_a_next_step() {
    let lab = Lab::new().await;
    let task = lab.task("finish-step").await;
    let task_id = task.to_string();
    assert!(at(&lab, lab_now(), &[]).await.is_empty());
    lab.case.finish_turn(&lab.c, "turn").await;
    let rows = at(&lab, lab_now(), &[]).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, AgentFinishedObjectiveOpen);
    assert_eq!(rows[0].scope, SignalScope::Task { id: task });
    assert_eq!(rows[0].state, Raised);
    let same = at(&lab, lab_now() + MINUTE, &[]).await;
    assert_eq!(rows[0].key, same[0].key);

    let task_page = lab
        .store()
        .task_center_tasks(
            lab.case.browser(),
            lab.case.owner(),
            &TaskListQuery::default(),
        )
        .await
        .unwrap();
    assert_eq!(task_page.rows[0].signals.rows, rows);
    let threads = lab
        .store()
        .task_center_threads(
            lab.case.browser(),
            lab.case.owner(),
            &ThreadListQuery::default(),
        )
        .await
        .unwrap();
    assert_eq!(
        threads
            .rows
            .iter()
            .find(|row| row.conversation.id == lab.c)
            .unwrap()
            .signals
            .raised_total,
        1
    );

    lab.owner("pause", control(task, TaskControlOp::Pause, None))
        .await
        .unwrap();
    let paused = at(&lab, lab_now(), &[]).await;
    assert_eq!(paused[0].state, Suppressed);
    assert_eq!(paused[0].key, rows[0].key);
    sqlx::query("UPDATE ledger_tasks SET next_step='Check the accepted report' WHERE id=?")
        .bind(task_id)
        .execute(&lab.store().pool)
        .await
        .unwrap();
    assert!(at(&lab, lab_now(), &[]).await.is_empty());
    lab.finish().await;
}

#[tokio::test]
async fn missing_owner_card_requires_structured_verified_evidence_and_recovers_on_card() {
    let lab = Lab::new().await;
    let task = lab.task("owner-question").await;
    let request = ask("required", Some(task));
    lab.agent("prose-only", record(task, "owner-language", None))
        .await
        .unwrap();
    assert!(at(&lab, lab_now(), &[]).await.is_empty());
    let seq = sqlx::query_scalar("SELECT min(sequence) FROM ledger_events WHERE entity_id=?")
        .bind(task.to_string())
        .fetch_one(&lab.store().pool)
        .await
        .unwrap();
    let subject = WorkSubject::Task { id: task };
    let evidence = lab
        .owner(
            "verify-condition",
            LedgerCommand::WorkEvidenceRecord(WorkEvidenceRecord {
                subject,
                expected_revision: 2,
                evidence: EvidenceInput {
                    kind: WorkEvidenceKind::Run,
                    source_id: lab.run.to_string(),
                    source_ms: lab_now(),
                    reason: "Synthetic evidence for the recorded question".into(),
                    verification: Verification::Verified {
                        receipt: EvidenceReceipt::LedgerEvent { sequence: seq },
                    },
                },
            }),
        )
        .await
        .unwrap()
        .work
        .unwrap()
        .evidence_id
        .unwrap();
    fields(
        &lab,
        task,
        3,
        json!({"wait":{"kind":"conditions","conditions":[{
            "condition":request.question,"reason":"Owner decision is required",
            "actor":{"kind":"owner"},"evidence_ids":[evidence]
        }]}}),
    )
    .await;
    let found = at(&lab, lab_now(), &[]).await;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].kind, OwnerRequestWithoutCard);
    assert_eq!(found[0].evidence.len(), 2);
    assert_eq!(lab.count("SELECT count(*) FROM ledger_requests").await, 0);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_continuations").await,
        0
    );
    lab.open("real-card", request).await;
    assert!(at(&lab, lab_now(), &[]).await.is_empty());
    assert_eq!(lab.count("SELECT count(*) FROM ledger_requests").await, 1);
    lab.finish().await;
}

#[tokio::test]
async fn exact_ask_and_m2_have_independent_outcomes() {
    let lab = Lab::new().await;
    let task = lab.task("blocked").await;
    let upstream = lab.task("upstream").await;
    lab.agent("dependency", record(task, "upstream", Some(upstream)))
        .await
        .unwrap();
    let target = lab.case.conversation("Synthetic asking target").await;
    lab.case.thread_ask(&lab.c, &target).await.unwrap();
    let id: String = sqlx::query_scalar("SELECT id FROM thread_asks WHERE owner_id=?")
        .bind(lab.case.owner().to_string())
        .fetch_one(&lab.store().pool)
        .await
        .unwrap();
    let evidence = lab
        .agent(
            "attach-ask",
            LedgerCommand::WorkEvidenceRecord(WorkEvidenceRecord {
                subject: WorkSubject::Task { id: task },
                expected_revision: 2,
                evidence: EvidenceInput {
                    kind: WorkEvidenceKind::ThreadAsk,
                    source_id: id.clone(),
                    source_ms: lab_now(),
                    reason: "Exact synthetic ask".into(),
                    verification: Verification::Reported,
                },
            }),
        )
        .await
        .unwrap()
        .work
        .unwrap()
        .evidence_id
        .unwrap();
    fields(
        &lab,
        task,
        3,
        json!({"wait":{"kind":"conditions","conditions":[{
            "condition":"The synthetic condition upstream holds","reason":"Await the target",
            "actor":{"kind":"thread","conversation_id":target},"evidence_ids":[evidence]
        }]}}),
    )
    .await;
    let before = at(&lab, lab_now(), &[]).await;
    assert_eq!(before.len(), 2);
    assert!(before
        .iter()
        .all(|row| row.kind == WaitingOnAgent && row.state == Raised));
    sqlx::query(
        "UPDATE thread_asks SET outcome='failed',settled_ms=?2,return_path='tool_result',
        collected_run_id=?3,returned_ms=?2 WHERE id=?1",
    )
    .bind(id)
    .bind(lab_now())
    .bind(lab.run.to_string())
    .execute(&lab.store().pool)
    .await
    .unwrap();
    let returned = at(&lab, lab_now(), &[]).await;
    assert_eq!(returned.len(), 1);
    assert_eq!(returned[0].evidence.len(), 2);
    assert!(before.iter().any(|row| row.key == returned[0].key));
    lab.agent("finish-upstream", complete(upstream))
        .await
        .unwrap();
    lab.agent("confirm-outcome", satisfy(task, "upstream"))
        .await
        .unwrap();
    assert!(at(&lab, lab_now(), &[]).await.is_empty());
    lab.finish().await;
}

#[tokio::test]
async fn external_date_ends_at_local_midnight_and_timed_wait_honors_pause() {
    let lab = Lab::new().await;
    let external = lab.task("vendor").await;
    let timed = lab.task("scheduled").await;
    let date = jiff::Timestamp::from_millisecond(lab_now())
        .unwrap()
        .to_zoned(jiff::tz::TimeZone::UTC)
        .date();
    let midnight = format!("{date}T00:00:00Z")
        .parse::<jiff::Timestamp>()
        .unwrap()
        .as_millisecond();
    lab.agent("vendor-condition", record(external, "vendor", None))
        .await
        .unwrap();
    fields(
        &lab,
        external,
        2,
        json!({
            "responsible":{"kind":"external","label":"Synthetic vendor"},
            "next_check":{"kind":"date","date":date.to_string(),"timezone":"America/New_York"}
        }),
    )
    .await;
    let until = lab_now() + HOUR;
    lab.agent("timed-check", wait(timed, until)).await.unwrap();
    let early = at(&lab, midnight + 24 * HOUR, &[]).await;
    assert!(early.iter().any(|row| row.kind == ExternalResponseOverdue
        && row.scope == (SignalScope::Task { id: external })
        && row.state == Suppressed));
    let late = (midnight + 30 * HOUR).max(until + OCCURRENCE_GRACE_MS + 1);
    let rows = at(&lab, late, &[]).await;
    assert_eq!(rows.len(), 2);
    assert!(rows
        .iter()
        .all(|row| row.kind == ExternalResponseOverdue && row.state == Raised));
    sqlx::query("INSERT INTO conversation_timer_pauses VALUES(?,?,?,?)")
        .bind(lab.case.owner().to_string())
        .bind(lab.c.to_string())
        .bind(late + HOUR)
        .bind(lab_now())
        .execute(&lab.store().pool)
        .await
        .unwrap();
    assert!(at(&lab, late, &[])
        .await
        .iter()
        .all(|row| row.state == Suppressed));
    lab.agent("vendor-answered", satisfy(external, "vendor"))
        .await
        .unwrap();
    lab.agent("scheduled-complete", complete(timed))
        .await
        .unwrap();
    assert!(at(&lab, late, &[]).await.is_empty());
    lab.finish().await;
}

#[tokio::test]
async fn open_objective_gap_is_once_per_approval_and_needs_enrollment() {
    let lab = Lab::new().await;
    let goal = Uuid::new_v4().to_string();
    let owner = lab.case.owner().to_string();
    let c = lab.c.to_string();
    let now = lab_now() + OBJECTIVE_GRACE_MS + HOUR;
    sqlx::query("INSERT INTO ledger_goals(id,owner_id,conversation_id,state,revision,last_actor)
        VALUES(?,?,?,json_object('status','active','objective','Synthetic approved work'),1,'owner')")
        .bind(&goal).bind(&owner).bind(&c).execute(&lab.store().pool).await.unwrap();
    let unknown = at(&lab, now, &[]).await;
    assert_eq!(unknown[0].kind, StateUnverifiable);
    sqlx::query("INSERT INTO ledger_goal_events(owner_id,conversation_id,goal_id,goal_revision,event,actor,occurred_ms)
          VALUES(?,?,?,1,'goal.approved','owner',?)")
        .bind(&owner).bind(&c).bind(&goal).bind(lab_now()).execute(&lab.store().pool).await.unwrap();
    let live = at(&lab, now, &[]).await;
    assert_eq!(live[0].kind, NoActiveTaskObjectiveOpen);
    assert_eq!(live[0].state, Suppressed);
    lab.case.finish_turn(&lab.c, "objective-turn").await;
    let found = at(&lab, now, &[]).await;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].key, live[0].key);
    assert_eq!(found[0].state, Raised);
    sqlx::query("UPDATE ledger_goals SET state=json_set(state,'$.status','paused'),revision=revision+1 WHERE id=?")
        .bind(&goal).execute(&lab.store().pool).await.unwrap();
    assert_eq!(at(&lab, now, &[]).await[0].state, Suppressed);
    assert!(lab
        .store()
        .ledger_enroll(lab.case.browser(), lab.case.owner(), &lab.c, false)
        .await
        .unwrap());
    assert!(at(&lab, now, &[]).await.is_empty());
    lab.finish().await;
}

#[tokio::test]
async fn unverifiable_links_recover_on_exact_receipt_and_require_owner_session() {
    let lab = Lab::new().await;
    let task = lab.task("unmatched").await;
    let wrong = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO ledger_task_runs(task_id,owner_id,run_id,linked_ms) VALUES(?,?,?,?)")
        .bind(task.to_string())
        .bind(lab.case.owner().to_string())
        .bind(&wrong)
        .bind(lab_now())
        .execute(&lab.store().pool)
        .await
        .unwrap();
    let page = at(&lab, lab_now(), &[]).await;
    assert_eq!(page[0].kind, StateUnverifiable);
    assert_eq!(page[0].state, Raised);
    let query = SignalListQuery::default();
    let invalid_owner = OwnerId(Uuid::new_v4());
    assert_eq!(
        lab.store()
            .task_center_signals(lab.case.browser(), &invalid_owner, &query, &[])
            .await,
        Err(ResourceError::Unauthorized)
    );
    assert_eq!(
        lab.store()
            .task_center_signals(lab.case.adapter(), lab.case.owner(), &query, &[])
            .await,
        Err(ResourceError::Unauthorized)
    );
    sqlx::query("DELETE FROM ledger_task_runs WHERE run_id=?")
        .bind(wrong)
        .execute(&lab.store().pool)
        .await
        .unwrap();
    assert!(at(&lab, lab_now(), &[]).await.is_empty());
    lab.finish().await;
}

#[tokio::test]
async fn signal_pages_count_past_preview_caps_using_task_and_dependency_indexes() {
    let case = LedgerCase::new().await;
    let conversation = case.conversation("Synthetic neglect planning").await;
    let owner = case.owner().to_string();
    let c = conversation.to_string();
    case.store()
        .ledger_enroll(case.browser(), case.owner(), &conversation, true)
        .await
        .unwrap();
    seed_tasks(&case, &conversation, 1, 5_017).await;
    sqlx::query("INSERT INTO ledger_dependencies(id,owner_id,conversation_id,task_id,dependency_key,kind,
        description,upstream_task_id,state,created_ms,updated_ms)
        SELECT printf('80000000-0000-4000-8000-%012d',number),owner_id,conversation_id,id,'synthetic',
          'Wait for upstream','10000000-0000-4000-8000-000000000001','waiting',100,100
        FROM ledger_tasks WHERE conversation_id=? AND number>1")
        .bind(&c).execute(&case.store().pool).await.unwrap();
    let now = lab_now();
    let mut tx = case.store().pool.begin().await.unwrap();
    let plan: Vec<String> = sqlx::query_as::<_, (i64, i64, i64, String)>(&format!(
        "EXPLAIN QUERY PLAN {}",
        statement()
    ))
    .bind(&owner)
    .bind(now)
    .bind(Option::<&str>::None)
    .bind(Option::<&str>::None)
    .bind(CUT_RELEASE_SLACK_MS)
    .bind(OCCURRENCE_GRACE_MS)
    .bind(OBJECTIVE_GRACE_MS)
    .bind(STARTING_MS)
    .bind(CODEX_RUNNING_MS)
    .bind(CLAUDE_RUNNING_MS)
    .bind(OBSERVATION_SPACING_MS)
    .bind("[]")
    .bind(STALE_ARCHIVE_MS)
    .fetch_all(&mut *tx)
    .await
    .unwrap()
    .into_iter()
    .map(|plan| plan.3)
    .collect();
    for index in [
        "ledger_tasks_by_conversation",
        "ledger_dependencies_by_task",
        "reasoning_inbox_active_sequence",
    ] {
        assert!(
            plan.iter().any(|step| step.contains(index)),
            "missing {index}: {plan:?}"
        );
    }
    let query = SignalListQuery {
        limit: Some(2),
        ..Default::default()
    };
    let start = std::time::Instant::now();
    let first = list(&mut tx, &owner, now, &query, "[]").await.unwrap();
    let elapsed = start.elapsed();
    eprintln!("5,017 tasks with 5,016 signals: {elapsed:?}");
    assert!(elapsed < std::time::Duration::from_secs(5), "{elapsed:?}");
    assert_eq!((first.total, first.rows.len()), (5_016, 2));
    let next = SignalListQuery {
        cursor: first.next_cursor.clone(),
        ..query
    };
    let second = list(&mut tx, &owner, now, &next, "[]").await.unwrap();
    assert_ne!(first.rows[1].key, second.rows[0].key);
    assert_eq!(first.total, second.total);
    tx.commit().await.unwrap();
    sqlx::query("UPDATE ledger_tasks SET control='paused',paused_by='owner' WHERE number=2")
        .execute(&case.store().pool)
        .await
        .unwrap();
    let mut tx = case.store().pool.begin().await.unwrap();
    assert_eq!(
        list(&mut tx, &owner, now, &next, "[]").await,
        Err(super::super::page::STALE)
    );
    tx.commit().await.unwrap();
    case.finish().await;
}
