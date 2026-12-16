use super::*;
use crate::history_import::timers::{
    authority::DurableTimerEnable, TimerEnableRequest, TimerImportRequest, TimerSchedule,
    TimerTarget,
};

#[tokio::test]
async fn ignored_split_suggestion_stays_quiet_through_the_next_real_timer() {
    let lab = Lab::new().await;
    let task = lab.task("synthetic-report").await;
    let mut draft = super::super::super::tests_binding::choice("split-report", Some(task));
    draft.question = "Split the synthetic report into separate review and formatting tasks?".into();
    draft.options[0].label = "Split the report".into();
    draft.options[1].label = "Keep one task".into();
    draft.blocking = false;
    let suggestion = lab
        .agent("propose-split", publish(draft.clone()))
        .await
        .unwrap()
        .request
        .unwrap();
    let presented = context(&lab, suggestion.id).await.source.unwrap();
    lab.store()
        .deliver_conversation_post(
            lab.case.adapter(),
            lab.case.owner(),
            &lab.c,
            presented.reference.id,
        )
        .await
        .unwrap();
    let ignore_key = Uuid::new_v4().to_string();
    owner_input(&lab, &ignore_key, "What is the weather in the sample city?").await;
    assert!(attention(&lab, suggestion.id).await.dormant);
    lab.case.next_turn(&lab.c, "ignore").await;
    lab.case.finish_turn(&lab.c, "ignore").await;

    let namespace = Uuid::new_v4();
    let timer = lab
        .store()
        .import_dormant_timer_for(
            lab.case.token(),
            lab.case.owner(),
            &TimerImportRequest {
                namespace,
                source_namespace: "synthetic".into(),
                source_timer_id: "report-check".into(),
                source_enabled: true,
                schedule: TimerSchedule::Interval { every_ms: 60_000 },
            },
            &TimerTarget {
                conversation_id: lab.c.clone(),
                label: "Check synthetic sample".into(),
                source_thread_id: "synthetic-thread".into(),
            },
        )
        .await
        .unwrap();
    lab.store()
        .enable_durable_timer(
            lab.case.token(),
            lab.case.owner(),
            &DurableTimerEnable {
                timer: TimerEnableRequest {
                    namespace,
                    expected_revision: timer.revision,
                    request_key: "enable-check".into(),
                    conversation_id: lab.c.clone(),
                },
                instruction: "Check the synthetic sample. Nothing changed in the source material."
                    .into(),
            },
        )
        .await
        .unwrap();
    sqlx::query("UPDATE dormant_timers SET next_due_ms=0 WHERE namespace=?")
        .bind(namespace.to_string())
        .execute(&lab.store().pool)
        .await
        .unwrap();
    let scheduler = lab.case.provider_supervisor();
    let issuer = scheduler
        .authorize_timer_scheduler(namespace)
        .await
        .unwrap();
    let fired = scheduler
        .admit_authorized_timer_turn(&issuer, namespace, false)
        .await
        .unwrap();
    assert!(!fired.duplicate);
    let dispatch = lab.case.dispatch_next(&lab.c, "scheduled-check").await;
    let snapshot = dispatch.work_context().snapshot.as_ref().unwrap();
    assert_eq!(snapshot.input_message_id, Some(fired.input.message_id.0));
    assert!(snapshot
        .requests
        .iter()
        .all(|request| request.id != suggestion.id));
    assert!(snapshot
        .current_work
        .as_ref()
        .unwrap()
        .requests
        .iter()
        .all(|request| request.id != suggestion.id));

    let resurface = |message_id| {
        transition(
            &suggestion,
            WorkAttentionChange::Resurface {
                reason: "Revisit the report split".into(),
                basis: WorkAttentionBasis::OwnerRequest { message_id },
            },
        )
    };
    assert_eq!(
        lab.agent(
            "resurface-from-timer",
            batch(
                &read(&lab).await,
                vec![resurface(fired.input.message_id.0)],
                None
            ),
        )
        .await,
        Err(ResourceError::Conflict("ledger_source_not_owner"))
    );
    assert!(attention(&lab, suggestion.id).await.dormant);
    draft.request_key = "split-report-retry".into();
    let retry = lab
        .agent("repeat-suggestion", publish(draft))
        .await
        .unwrap();
    assert!(!retry.applied);
    assert_eq!(retry.request.unwrap().id, suggestion.id);
    lab.case.finish_turn(&lab.c, "scheduled-check").await;

    let needs_you = lab
        .store()
        .ledger_needs_you(lab.case.browser(), lab.case.owner())
        .await
        .unwrap();
    assert_eq!(needs_you.total, 0);
    assert_eq!(
        lab.count("SELECT count(*) FROM conversation_posts").await,
        1
    );
    assert_eq!(lab.count("SELECT count(*) FROM ledger_responses").await, 0);
    assert_eq!(lab.count("SELECT count(*) FROM ledger_tasks").await, 1);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_continuations").await,
        0
    );

    let revisit_key = Uuid::new_v4().to_string();
    let owner = owner_input(&lab, &revisit_key, "Please revisit R-1 with me.").await;
    lab.case.dispatch_next(&lab.c, "revisit").await;
    let applied = lab
        .agent(
            "direct-request",
            batch(&read(&lab).await, vec![resurface(owner)], None),
        )
        .await
        .unwrap();
    assert!(applied.applied);
    let refreshed = lab
        .store()
        .ledger_agent_snapshot(&lab.grant, &lab.c)
        .await
        .unwrap();
    assert_eq!(refreshed.requests[0].id, suggestion.id);
    assert_eq!(refreshed.requests[0].revision, suggestion.revision);
    assert!(!attention(&lab, suggestion.id).await.dormant);
    lab.finish().await;
}
