use super::*;
use crate::ledger::tests_fixture::*;
use orkestr_v2_contracts::{
    ledger::*,
    task_center::{
        GoalThreadFilter, SignalKind::*, SignalScope, SignalState::*, TaskListQuery,
        ThreadListQuery,
    },
    OwnerId,
};
use serde_json::json;
use uuid::Uuid;

#[path = "tests_links.rs"]
mod links;
#[path = "tests_perf.rs"]
mod perf;
#[path = "tests_review.rs"]
mod review;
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
    let accepted: i64 = sqlx::query_scalar(&format!(
        "SELECT {} FROM production_acceptances a JOIN events e ON e.id=a.event_id
         WHERE a.run_id=?",
        occurred_ms("e")
    ))
    .bind(lab.run.to_string())
    .fetch_one(&lab.store().pool)
    .await
    .unwrap();
    let due = accepted + OCCURRENCE_GRACE_MS;
    assert!(at(&lab, due - 1, &[]).await.is_empty());
    let rows = at(&lab, due, &[]).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, AgentFinishedObjectiveOpen);
    assert_eq!(rows[0].scope, SignalScope::Task { id: task });
    assert_eq!(rows[0].state, Raised);
    let same = at(&lab, due + MINUTE, &[]).await;
    assert_eq!(rows[0].key, same[0].key);

    let owner = lab.case.owner().to_string();
    let mut tx = lab.store().pool.begin().await.unwrap();
    let task_page =
        super::super::tasks::list(&mut tx, &owner, due, &TaskListQuery::default(), "[]")
            .await
            .unwrap();
    assert_eq!(task_page.rows[0].signals.rows, rows);
    for goals in [None, Some(GoalThreadFilter::All)] {
        let query = ThreadListQuery {
            goals,
            ..Default::default()
        };
        let threads = super::super::threads::list(&mut tx, &owner, due, &query, "[]", None)
            .await
            .unwrap();
        let preview = &threads
            .rows
            .iter()
            .find(|row| row.conversation.id == lab.c)
            .unwrap()
            .signals;
        assert_eq!(preview.raised_total, 1);
        assert_eq!(preview.rows, rows);
    }
    tx.commit().await.unwrap();

    lab.owner("pause", control(task, TaskControlOp::Pause, None))
        .await
        .unwrap();
    let paused = at(&lab, due, &[]).await;
    assert_eq!(paused[0].state, Suppressed);
    assert_eq!(paused[0].key, rows[0].key);
    sqlx::query("UPDATE ledger_tasks SET next_step='Check the accepted report' WHERE id=?")
        .bind(task_id)
        .execute(&lab.store().pool)
        .await
        .unwrap();
    assert!(at(&lab, due, &[]).await.is_empty());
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
                expected_revision: 1,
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
        2,
        json!({"wait":{"kind":"conditions","conditions":[{
            "condition":request.question,"reason":"Owner decision is required",
            "actor":{"kind":"owner"},"evidence_ids":[evidence]
        }]}}),
    )
    .await;
    let recorded: i64 = sqlx::query_scalar(
        "SELECT max(r.recorded_ms, (
           SELECT max(e.occurred_ms) FROM ledger_events e
           WHERE e.entity_id=r.task_id AND e.event='work.fields.update'))
         FROM ledger_evidence_refs r WHERE r.id=?",
    )
    .bind(evidence.to_string())
    .fetch_one(&lab.store().pool)
    .await
    .unwrap();
    let due = recorded + OCCURRENCE_GRACE_MS;
    assert!(at(&lab, due - 1, &[]).await.is_empty());
    let found = at(&lab, due, &[]).await;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].kind, OwnerRequestWithoutCard);
    assert_eq!(found[0].evidence.len(), 2);
    assert_eq!(lab.count("SELECT count(*) FROM ledger_requests").await, 0);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_continuations").await,
        0
    );
    lab.open("real-card", request).await;
    assert!(at(&lab, due, &[]).await.is_empty());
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
    let target = lab.case.conversation("Synthetic-asking-target").await;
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
                expected_revision: 1,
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
        2,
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
        1,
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
    let store = lab.store();
    let browser = lab.case.browser();
    let owner = lab.case.owner();
    let filtered = SignalListQuery {
        conversation: Some(lab.c.clone()),
        ..Default::default()
    };
    assert_eq!(
        store
            .task_center_signals(browser, owner, &filtered, &[])
            .await,
        Err(ResourceError::NotFound)
    );
    assert_eq!(
        store
            .task_center_signals(browser, owner, &SignalListQuery::default(), &[])
            .await
            .unwrap()
            .total,
        0
    );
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
    let foreign_conversation = Uuid::new_v4().to_string();
    let mut tx = lab.store().pool.begin().await.unwrap();
    sqlx::query("PRAGMA ignore_check_constraints=ON")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("INSERT INTO owners(id,username,password_hash,singleton) VALUES(?,'synthetic-other','synthetic',2)")
        .bind(invalid_owner.to_string()).execute(&mut *tx).await.unwrap();
    sqlx::query("PRAGMA ignore_check_constraints=OFF")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("INSERT INTO conversations(id,owner_id) VALUES(?,?)")
        .bind(&foreign_conversation)
        .bind(invalid_owner.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("INSERT INTO ledger_enrollments VALUES(?,?,1)")
        .bind(invalid_owner.to_string())
        .bind(&foreign_conversation)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO ledger_goals(id,owner_id,conversation_id,state,revision,last_actor)
        VALUES(?,?,?,json_object('status','active','objective','Other owner objective'),1,'owner')",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(invalid_owner.to_string())
    .bind(foreign_conversation)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let scoped = lab
        .store()
        .task_center_signals(lab.case.browser(), lab.case.owner(), &query, &[])
        .await
        .unwrap();
    assert_eq!(scoped.rows, page);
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
