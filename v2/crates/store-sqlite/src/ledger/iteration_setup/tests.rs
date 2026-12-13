use super::*;
use crate::ledger::tests_fixture::Lab;
use orkestr_v2_contracts::{InputAuthor, MessageRequest, OwnerInputSource};

fn plan() -> IterationPlan {
    IterationPlan {
        goal: "Compare synthetic sources".into(),
        objective: "Record the first eligible sample or a justified stop.".into(),
        task: "Assess one candidate per result".into(),
        done_when: "Keep one evidence record per candidate.".into(),
    }
}

async fn setup() -> (Lab, String, String) {
    let lab = Lab::new().await;
    let token = "1".repeat(64);
    lab.store()
        .set_ledger_system_limits(
            lab.case.browser(),
            lab.case.owner(),
            &lab.c,
            Some(&LedgerSystemLimits {
                per_hour: 0,
                per_day: 0,
                max_hops: 0,
            }),
        )
        .await
        .unwrap();
    let id = lab
        .store()
        .create_iteration_service_credential(
            lab.case.browser(),
            "synthetic-hash",
            "test coordinator",
            &token,
            &lab.c,
            &plan(),
        )
        .await
        .unwrap()
        .unwrap();
    (lab, token, id)
}

fn dry() -> IterationSetup {
    IterationSetup::DryRun { plan: plan() }
}
fn commit(owner_message_id: Uuid) -> IterationSetup {
    IterationSetup::Apply {
        plan: plan(),
        owner_message_id,
    }
}
async fn call(lab: &Lab, token: &str, request: IterationSetup) -> Result<IterationSetupView> {
    lab.store()
        .coordinator_iteration_setup(token, &lab.c, request)
        .await
}
async fn instruction(lab: &Lab, token: &str) -> String {
    let view = call(lab, token, dry()).await.unwrap();
    assert!(!view.goals_enabled && view.limits.disabled() && view.receipt.is_none());
    view.required_instruction.unwrap()
}

async fn post(lab: &Lab, text: String) -> Uuid {
    submit(
        lab,
        lab.case.browser(),
        text,
        Some(OwnerInputSource::WebComposer),
    )
    .await
}

async fn submit(
    lab: &Lab,
    credential: &str,
    text: String,
    source: Option<OwnerInputSource>,
) -> Uuid {
    lab.store()
        .admit_message_request(
            credential,
            lab.case.owner(),
            &lab.c,
            MessageRequest {
                client_message_id: Uuid::new_v4().to_string(),
                text,
                reply_to: None,
                expected_provider_generation: None,
                continuation_source_run_id: None,
                author: Some(InputAuthor::Owner),
                retry_of: None,
                whatsapp_ledger_reply: None,
                owner_input_source: source,
            },
            None,
        )
        .await
        .unwrap()
        .receipt
        .message_id
        .0
}

#[tokio::test]
async fn exact_setup_is_atomic_idempotent_and_never_dispatches() {
    let (lab, token, _) = setup().await;
    let text = instruction(&lab, &token).await;
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_goal_settings").await,
        0
    );
    let id = post(&lab, text).await;
    let (one, two) = tokio::join!(
        call(&lab, &token, commit(id)),
        call(&lab, &token, commit(id))
    );
    let first = one.unwrap().receipt.unwrap();
    let second = two.unwrap().receipt.unwrap();
    assert_ne!(first.duplicate, second.duplicate);
    assert_eq!(first.goal, second.goal);
    assert_eq!(first.task, second.task);
    let read = call(
        &lab,
        &token,
        IterationSetup::Read {
            owner_message_id: id,
        },
    )
    .await
    .unwrap();
    assert!(read.goals_enabled && read.standing_task_eligible);
    assert_eq!(read.limits, CAP);
    assert_eq!(read.max_wakes, Some(3));
    assert_eq!(read.wakes_used, Some(0));
    assert_eq!(lab.count("SELECT count(*) FROM ledger_tasks").await, 1);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_task_goal_links WHERE set_by='owner'")
            .await,
        1
    );
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_task_message_links WHERE origin='intake'")
            .await,
        1
    );
    assert_eq!(lab.count("SELECT count(*) FROM ledger_events WHERE coordinator_actor=1 AND event='task.iteration_setup'").await,1);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_system_continuations")
            .await,
        0
    );
    let mut different = plan();
    different.task.push('!');
    assert!(matches!(
        call(
            &lab,
            &token,
            IterationSetup::Apply {
                plan: different,
                owner_message_id: id
            }
        )
        .await,
        Err(ResourceError::Conflict("ledger_command_conflict"))
    ));
    lab.store()
        .set_task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c, false)
        .await
        .unwrap();
    let replay = call(&lab, &token, commit(id)).await.unwrap();
    assert!(!replay.goals_enabled && replay.receipt.unwrap().duplicate);
    lab.finish().await;
}

#[tokio::test]
async fn rejects_another_scope_relay_generic_yes_revocation_and_withdrawal() {
    let (lab, token, service) = setup().await;
    let text = instruction(&lab, &token).await;
    let other = lab.case.conversation("Elsewhere").await;
    assert!(matches!(
        lab.store()
            .coordinator_iteration_setup(&token, &other, dry())
            .await,
        Err(ResourceError::Unauthorized)
    ));
    assert!(matches!(
        call(&lab, &lab.grant, dry()).await,
        Err(ResourceError::Unauthorized)
    ));
    let relay = lab
        .message("relay", &text, Some(InputAuthor::V1Agent))
        .await;
    assert!(call(&lab, &token, commit(relay)).await.is_err());
    let yes = post(&lab, "yes".into()).await;
    assert!(call(&lab, &token, commit(yes)).await.is_err());
    let source = post(&lab, text).await;
    post(&lab, "Stop".into()).await;
    assert!(call(&lab, &token, commit(source)).await.is_err());
    assert!(lab
        .store()
        .revoke_service_credential(lab.case.browser(), &service)
        .await
        .unwrap());
    assert!(matches!(
        call(&lab, &token, dry()).await,
        Err(ResourceError::Unauthorized)
    ));
    assert_eq!(lab.count("SELECT count(*) FROM ledger_goals").await, 0);
    lab.finish().await;
}

#[tokio::test]
async fn refuses_a_stop_after_preview_and_rolls_back_late_failure() {
    let (lab, token, _) = setup().await;
    let source = post(&lab, instruction(&lab, &token).await).await;
    lab.case.owner_stop(&lab.c).await;
    assert!(call(&lab, &token, commit(source)).await.is_err());
    lab.finish().await;

    let (lab, token, _) = setup().await;
    let source = post(&lab, instruction(&lab, &token).await).await;
    sqlx::query("CREATE TRIGGER reject_policy BEFORE INSERT ON ledger_continuous_goals BEGIN SELECT RAISE(ABORT,'test failure'); END")
        .execute(&lab.store().pool).await.unwrap();
    assert!(matches!(
        call(&lab, &token, commit(source)).await,
        Err(ResourceError::Unavailable)
    ));
    assert_eq!(lab.count("SELECT count(*) FROM ledger_tasks").await, 0);
    assert_eq!(lab.count("SELECT count(*) FROM ledger_goals").await, 0);
    instruction(&lab, &token).await;
    lab.finish().await;
}

#[tokio::test]
async fn adapter_accepts_only_the_entire_exact_instruction_and_current_plan() {
    let (lab, token, _) = setup().await;
    let text = instruction(&lab, &token).await;
    let qualified = submit(
        &lab,
        lab.case.adapter(),
        format!("[WhatsApp: Sample]\n\n[Do not apply]\n\n{text}"),
        None,
    )
    .await;
    assert!(matches!(
        call(&lab, &token, commit(qualified)).await,
        Err(ResourceError::Conflict(
            "ledger_iteration_setup_owner_instruction_required"
        ))
    ));
    let id = submit(
        &lab,
        lab.case.adapter(),
        format!("[WhatsApp: Sample]\n\n{text}"),
        None,
    )
    .await;
    let mut changed = plan();
    changed.goal.push('!');
    assert!(matches!(
        call(
            &lab,
            &token,
            IterationSetup::Apply {
                plan: changed,
                owner_message_id: id
            }
        )
        .await,
        Err(ResourceError::Conflict(
            "ledger_iteration_setup_owner_instruction_required"
        ))
    ));
    let view = call(&lab, &token, commit(id)).await.unwrap();
    assert!(view.standing_task_eligible);
    assert!(matches!(
        call(&lab, &token, dry()).await,
        Err(ResourceError::Conflict("ledger_iteration_setup_changed"))
    ));
    lab.finish().await;
}

#[tokio::test]
async fn ordinary_coordinator_and_unverified_issuance_cannot_obtain_a_setup_grant() {
    let (lab, token, _) = setup().await;
    let ordinary = "2".repeat(64);
    lab.store()
        .create_scoped_service_credential(
            lab.case.browser(),
            "synthetic-hash",
            "cards",
            &ordinary,
            Some(&lab.c),
        )
        .await
        .unwrap()
        .unwrap();
    let source = post(&lab, instruction(&lab, &token).await).await;
    for command in [
        dry(),
        commit(source),
        IterationSetup::Read {
            owner_message_id: source,
        },
    ] {
        assert!(matches!(
            call(&lab, &ordinary, command).await,
            Err(ResourceError::Unauthorized)
        ));
    }
    assert!(lab
        .store()
        .create_iteration_service_credential(
            lab.case.browser(),
            "wrong",
            "setup",
            &"3".repeat(64),
            &lab.c,
            &plan()
        )
        .await
        .unwrap()
        .is_none());
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_command_receipts WHERE scope='iteration-grant'")
            .await,
        1
    );
    lab.finish().await;
}
