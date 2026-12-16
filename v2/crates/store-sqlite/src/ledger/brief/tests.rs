use super::*;
use crate::ledger::tests_fixture::*;
use serde_json::json;

mod tracking_disabled;

fn goal() -> LedgerGoal {
    serde_json::from_value(json!({
            "id":Uuid::new_v4(),"title":"Improve sample accuracy","status":"active","owner":"agent",
            "progress":"Scanned inputs","next_recommendation":"Check the next batch",
            "evidence":[],"blockers":["Routine checks"],"linked_task_ids":[],"revision":1,"last_actor":"agent"
        })).unwrap()
}
#[test]
fn recommendations_do_not_prove_progress_or_execution() {
    let mut g = goal();
    let view = project("thread", 42, Some(&g), None, None);
    assert!(!view.attention);
    assert_eq!(view.state, "Needs follow-up");
    assert_eq!(view.verified_ms, None);
    g.state.status = GoalStatus::Paused;
    let view = project("thread", 42, Some(&g), None, None);
    assert_eq!(view.state, "Paused");
    assert!(!view.attention && view.next.is_none());
}
#[test]
fn review_and_external_wait_are_distinct_from_internal_repair() {
    let mut g = goal();
    g.work_fields.next_check = AdvisoryCheck::Date {
        date: "2099-12-01".into(),
        timezone: "UTC".into(),
        note: None,
    };
    let view = project("thread", 42, Some(&g), None, None);
    assert!(!view.attention);
    assert_eq!(view.state, "Review scheduled");
    let overdue = project("thread", 4_133_980_800_000, Some(&g), None, None);
    assert!(overdue.attention);
    assert_eq!(overdue.state, "Review overdue");
    g.work_fields.next_check = AdvisoryCheck::Unknown;
    for (actor, attention) in [
        (
            ResponsibleParty::External {
                label: "Reviewer".into(),
            },
            false,
        ),
        (
            ResponsibleParty::Agent {
                conversation_id: ConversationId(Uuid::new_v4()),
            },
            true,
        ),
    ] {
        g.work_fields.wait = RecordedWait::Conditions {
            conditions: vec![RecordedCondition {
                actor,
                condition: "Validation passes".into(),
                reason: "Format changed".into(),
                evidence_ids: vec![],
            }],
        };
        let view = project("thread", 42, Some(&g), None, None);
        assert_eq!(view.attention, attention);
        assert!(view.owner_action.is_none());
        assert_eq!(view.next.as_deref(), Some("Validation passes"));
    }
}
#[test]
fn no_recent_evidence_is_reviewable_but_scheduled_work_is_not_stalled() {
    let task = || Focus {
        control: "enabled".into(),
        created_ms: 1,
        ..Default::default()
    };
    let now = 9 * 86_400_000;
    assert!(project("a", now, None, Some(task()), None).attention);
    assert!(!project("a", now, None, Some(task()), Some(("Verified".into(), now))).attention);
    let mut future = task();
    future.until_ms = Some(now + 10_000);
    assert!(!project("a", now, None, Some(future), None).attention);
}
#[tokio::test]
async fn scoped_views_agree_and_never_admit_work() {
    let lab = Lab::named("sample-planning").await;
    let id = lab.task("sample").await;
    let here = lab
        .store()
        .task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c)
        .await
        .unwrap();
    let brief = here.brief.unwrap();
    let status = lab
        .store()
        .ledger_whatsapp_status(lab.case.adapter(), lab.case.owner(), &lab.c)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(status, brief.lines().join("\n"));
    assert!(lab
        .store()
        .ledger_whatsapp_status(lab.case.browser(), lab.case.owner(), &lab.c)
        .await
        .is_err());
    let mut optional = ask("review", Some(id));
    optional.blocking = false;
    lab.open("optional", optional).await;
    assert!(lab
        .store()
        .task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c)
        .await
        .unwrap()
        .brief
        .unwrap()
        .owner_action
        .is_none());
    lab.open("required", ask("decision", Some(id))).await;
    let status = lab
        .store()
        .ledger_whatsapp_status(lab.case.adapter(), lab.case.owner(), &lab.c)
        .await
        .unwrap()
        .unwrap();
    assert!(status.contains("Needs you"));
    assert!(!status.contains("Which value"));
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_system_continuations")
            .await,
        0
    );
    lab.finish().await;
}

#[tokio::test]
async fn stale_next_step_prompts_review_without_replaying_completed_work() {
    let lab = Lab::named("finished").await;
    let id = lab.task("report").await;
    lab.agent(
        "cp",
        LedgerCommand::TaskCheckpoint(TaskCheckpoint {
            task_id: id,
            expected_revision: Some(1),
            checkpoint: "First section".into(),
            next_step: Some("Repeat a costly action".into()),
        }),
    )
    .await
    .unwrap();
    lab.agent("published", complete(id)).await.unwrap();
    for _ in 0..2 {
        let view = lab
            .store()
            .task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c)
            .await
            .unwrap()
            .brief
            .unwrap();
        assert_eq!(view.state, "Check follow-up");
        assert!(view.attention && view.owner_action.is_none());
        let reply = lab
            .store()
            .ledger_whatsapp_status(lab.case.adapter(), lab.case.owner(), &lab.c)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply, view.lines().join("\n"));
        assert!(!reply.contains("Repeat a costly action"));
    }
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_system_continuations")
            .await,
        0
    );
    lab.finish().await;
}

#[test]
fn internal_wait_is_visible_behind_task_or_goal_external_conditions() {
    let here = ConversationId(Uuid::new_v4());
    let condition = |actor, reason: &str| RecordedCondition {
        actor,
        reason: reason.into(),
        condition: format!("Resolve {reason}"),
        evidence_ids: vec![],
    };
    let vendor = condition(
        ResponsibleParty::External {
            label: "Provider".into(),
        },
        "vendor response",
    );
    let agent = condition(
        ResponsibleParty::Agent {
            conversation_id: here.clone(),
        },
        "check account",
    );
    let other = condition(
        ResponsibleParty::Thread {
            conversation_id: ConversationId(Uuid::new_v4()),
        },
        "verify source",
    );
    let mut g = goal();
    let focus = |conditions| Focus {
        control: "enabled".into(),
        fields: Some(
            serde_json::to_string(&WorkFields {
                wait: RecordedWait::Conditions { conditions },
                ..Default::default()
            })
            .unwrap(),
        ),
        ..Default::default()
    };
    let task = focus(vec![vendor.clone()]);
    let ordinary = project(&here.to_string(), 0, Some(&g), Some(task), None);
    assert!(!ordinary.attention);
    assert_eq!(ordinary.actor.as_deref(), Some("Provider"));
    g.work_fields.wait = RecordedWait::Conditions {
        conditions: vec![vendor.clone(), other],
    };
    for (conditions, who, why) in [
        (vec![vendor.clone()], "Another thread", "verify source"),
        (vec![vendor, agent], "This thread", "check account"),
    ] {
        let view = project(
            &here.to_string(),
            0,
            Some(&g),
            Some(focus(conditions)),
            None,
        );
        assert!(view.attention);
        assert_eq!(view.state, "Internal blocker");
        assert_eq!(view.actor.as_deref(), Some(who));
        assert_eq!(view.reason.as_deref(), Some(why));
        assert_eq!(view.next, Some(format!("Resolve {why}")));
    }
}

#[tokio::test]
async fn advisory_waits_do_not_override_a_linked_run_or_an_owner_decision() {
    let lab = Lab::named("two-waits").await;
    let repair = lab.task("repair").await;
    let supplier = lab.task("supplier").await;
    for (key, id, actor) in [
        (
            "repair-wait",
            repair,
            json!({"kind":"agent","conversation_id":lab.c}),
        ),
        (
            "supplier-wait",
            supplier,
            json!({"kind":"external","label":"Supplier"}),
        ),
    ] {
        let update = serde_json::from_value(json!({
            "kind":"work.fields.update", "expected_revision":1,
            "subject":WorkSubject::Task { id },
            "wait":{"kind":"conditions","conditions":[{
                "reason":key, "condition":"The report is available", "actor":actor
            }]}
        }))
        .unwrap();
        lab.agent(key, update).await.unwrap();
    }
    // Force a deterministic tie-breaker even when both commands ran in one millisecond.
    sqlx::query("UPDATE ledger_tasks SET updated_ms=updated_ms+1 WHERE id=?")
        .bind(supplier.to_string())
        .execute(&lab.store().pool)
        .await
        .unwrap();
    let snapshot = || async {
        lab.store()
            .task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c)
            .await
            .unwrap()
            .brief
            .unwrap()
    };
    let view = snapshot().await;
    assert_eq!(view.state, "Working");
    assert_eq!(
        view.reason.as_deref(),
        Some("Linked run is starting or running")
    );
    lab.open("required", ask("decision", Some(supplier))).await;
    assert!(snapshot().await.owner_action.is_some());
    lab.finish().await;
}

#[tokio::test]
async fn issues_include_a_blocking_dependency_but_not_an_ordinary_schedule() {
    let lab = Lab::named("dependency-attention").await;
    let snapshot = || async {
        lab.store()
            .task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c)
            .await
            .unwrap()
            .brief
            .unwrap()
    };
    let scheduled = lab.task("scheduled").await;
    lab.agent("scheduled-check", wait(scheduled, lab_now() + 3_600_000))
        .await
        .unwrap();
    lab.case.finish_turn(&lab.c, "scheduled").await;
    let before = snapshot().await;
    assert!(!before.attention);
    assert_eq!(before.work[0].state, ThreadWorkState::Waiting);
    lab.case.running_turn(&lab.c, "blocked-turn").await;
    let blocked = lab.task("blocked").await;
    lab.agent("missing-data", record(blocked, "missing-input", None))
        .await
        .unwrap();
    lab.case.finish_turn(&lab.c, "blocked").await;
    let after = snapshot().await;
    assert!(after
        .work
        .iter()
        .any(|work| work.state == ThreadWorkState::Waiting
            && work
                .detail
                .as_deref()
                .is_some_and(|text| text.contains("missing-input"))));
    assert!(after.attention);
    lab.finish().await;
}

#[tokio::test]
async fn an_idle_task_has_one_counter_one_filter_and_the_same_overview_and_footer_label() {
    use orkestr_v2_contracts::task_center::{TaskCenterState as S, TaskListQuery};
    let lab = Lab::named("idle-sample").await;
    let created = lab
        .owner(
            "idle-task",
            LedgerCommand::TaskOwnerCreate(TaskOwnerCreate {
                conversation_id: lab.c.clone(),
                title: "Check sample".into(),
                done_when: "Record the sample result".into(),
                due_ms: None,
                goal_id: None,
                source_message_ids: vec![],
                origin: TaskLinkOrigin::Owner,
                start_now: true,
            }),
        )
        .await
        .unwrap()
        .task
        .unwrap();
    sqlx::query("UPDATE ledger_tasks SET next_step='Check page two' WHERE id=?")
        .bind(created.id.to_string())
        .execute(&lab.store().pool)
        .await
        .unwrap();
    let (store, owner) = (lab.store(), lab.case.owner());
    let browser = lab.case.browser();
    let label = "Idle · next: Check page two";
    let counts = store
        .task_center_counters(browser, owner)
        .await
        .unwrap()
        .counters;
    assert_eq!(
        (
            counts.idle,
            counts.total,
            counts.waiting,
            counts.working,
            counts.unknown
        ),
        (1, 1, 0, 0, 0)
    );
    for state in [
        S::NeedsYou,
        S::Working,
        S::Waiting,
        S::Idle,
        S::ReadyForReview,
        S::Stalled,
        S::Completed,
        S::Unknown,
    ] {
        let page = store
            .task_center_tasks(
                browser,
                owner,
                &TaskListQuery {
                    status: Some(state),
                    conversation: Some(lab.c.clone()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(page.total, u64::from(state == S::Idle), "{state:?}");
        if let Some(row) = page.rows.first() {
            assert_eq!(row.display, Some(DisplayState::Idle));
            assert_eq!(
                orkestr_v2_contracts::task_center::idle_task_label(row.next_action.as_deref()),
                label
            );
        }
    }
    let snapshot = || async {
        store
            .task_center_goals(browser, owner, &lab.c)
            .await
            .unwrap()
            .brief
            .unwrap()
    };
    let overview = snapshot().await;
    assert_eq!(overview.state, label);
    assert!(overview.attention);
    let tasks = store
        .ledger_whatsapp_tasks(lab.case.adapter(), owner, &lab.c)
        .await
        .unwrap();
    assert_eq!(tasks.idle_count, 1);
    assert_eq!(tasks.tasks[0].status_label.as_deref(), Some(label));
    let footer = store
        .ledger_whatsapp_status(lab.case.adapter(), owner, &lab.c)
        .await
        .unwrap()
        .unwrap();
    assert!(footer.contains(label));
    sqlx::query("UPDATE ledger_tasks SET next_step=NULL WHERE id=?")
        .bind(created.id.to_string())
        .execute(&store.pool)
        .await
        .unwrap();
    let missing = snapshot().await;
    assert!(missing.attention);
    assert_eq!(missing.state, "Idle · no next action recorded");
    lab.finish().await;
}
