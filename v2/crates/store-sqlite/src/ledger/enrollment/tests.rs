use super::*;
use crate::ledger::tests_fixture::{ask, env, Lab};
use crate::production_runtime::ledger_fixture::LedgerCase;
use orkestr_v2_contracts::{InputAuthor, SidebarKey};

fn work(wave: u32) -> EnrollmentClassification {
    EnrollmentClassification::Work { wave }
}

fn rollout_rules() -> EnrollmentRules {
    EnrollmentRules {
        reserved: Some((0..4).map(|_| Uuid::new_v4()).collect()),
        ..EnrollmentRules::default()
    }
}

async fn read_plan(
    case: &LedgerCase,
    request: &EnrollmentPlanRequest,
    rules: &EnrollmentRules,
) -> EnrollmentPlanResponse {
    case.store()
        .task_center_enrollment_plan(case.browser(), case.owner(), request, rules)
        .await
        .unwrap()
}

async fn update(
    case: &LedgerCase,
    conversation: &ConversationId,
    enrolled: Option<bool>,
    footer_mode: Option<FooterMode>,
) -> EnrollmentPolicy {
    case.store()
        .update_task_center_enrollment_policy(
            case.browser(),
            case.owner(),
            &EnrollmentPolicyUpdate {
                conversation: conversation.clone(),
                enrolled,
                footer_mode,
            },
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn exclusion_matrix_uses_owner_classifications_and_durable_visibility() {
    let case = LedgerCase::new().await;
    let eligible = case.conversation("Eligible").await;
    let reserved = case.conversation("Reserved").await;
    let personal = case.conversation("Personal").await;
    let hidden = case.conversation("Hidden").await;
    let restricted = case.conversation("Restricted").await;
    let archive = case.conversation("Archived").await;
    let inherited = case.conversation("Inherited").await;
    let opted_out = case.conversation("Opted-out").await;
    let unclassified = case.conversation("Unclassified").await;
    let other_wave = case.conversation("Other-wave").await;
    let pilot = case.conversation("Pilot").await;
    let mut rules = rollout_rules();
    rules.reserved.as_mut().unwrap().insert(reserved.0);
    for id in [
        &eligible,
        &reserved,
        case.home(),
        &hidden,
        &restricted,
        &opted_out,
        &archive,
        &inherited,
    ] {
        rules.classifications.insert(id.0, work(1));
    }
    rules
        .classifications
        .insert(personal.0, EnrollmentClassification::Personal);
    rules.classifications.insert(other_wave.0, work(2));
    case.store()
        .set_sidebar_hidden(
            case.browser(),
            case.owner(),
            &SidebarKey::V2(hidden.clone()),
            true,
            None,
        )
        .await
        .unwrap();
    let archive_request = Uuid::new_v4().to_string();
    case.store()
        .begin_whatsapp_chat(
            case.browser(),
            case.owner(),
            &crate::WhatsAppChatIdentity {
                request_key: archive_request.clone(),
                conversation_id: archive.clone(),
                name: "Synthetic chat".into(),
                v1_thread_id: "synthetic-archived".into(),
                remote_thread_id: archive.to_string(),
                workspace: None,
            },
        )
        .await
        .unwrap();
    case.store()
        .archive_whatsapp_chat(case.browser(), case.owner(), &archive_request)
        .await
        .unwrap();
    sqlx::query("INSERT INTO conversation_lineage
        (owner_id,conversation_id,source_instance,source_thread_id,source_parent_thread_id,recorded_at_ms)
        VALUES(?1,?2,'synthetic-instance','synthetic-child','synthetic-parent',1),
              (?1,?3,'synthetic-instance','synthetic-parent',NULL,1)")
        .bind(case.owner().to_string()).bind(inherited.to_string()).bind(hidden.to_string())
        .execute(&case.store().pool).await.unwrap();
    sqlx::query("INSERT INTO restricted_threads(conversation_id,owner_id,enabled,revision,policy_json,session_id,updated_at_ms)
        VALUES(?,?,1,1,'{}','synthetic-restricted',0)")
        .bind(restricted.to_string()).bind(case.owner().to_string())
        .execute(&case.store().pool).await.unwrap();
    update(&case, &opted_out, Some(false), None).await;
    case.store()
        .ledger_enroll(case.browser(), case.owner(), &pilot, true)
        .await
        .unwrap();

    let preview = read_plan(
        &case,
        &EnrollmentPlanRequest {
            wave: Some(1),
            ..Default::default()
        },
        &rules,
    )
    .await;
    for (id, action, reason) in [
        (
            &eligible,
            EnrollmentPlanAction::Enroll,
            "eligible work chat",
        ),
        (&reserved, EnrollmentPlanAction::Skip, "reserved train pool"),
        (
            case.home(),
            EnrollmentPlanAction::Skip,
            "owner personal chat",
        ),
        (&personal, EnrollmentPlanAction::Skip, "owner personal chat"),
        (&hidden, EnrollmentPlanAction::Skip, "hidden or archived"),
        (&archive, EnrollmentPlanAction::Skip, "hidden or archived"),
        (&inherited, EnrollmentPlanAction::Skip, "hidden or archived"),
        (&restricted, EnrollmentPlanAction::Skip, "restricted"),
        (&opted_out, EnrollmentPlanAction::Skip, "opted out"),
        (&unclassified, EnrollmentPlanAction::Skip, "unclassified"),
        (&other_wave, EnrollmentPlanAction::Skip, "different wave"),
        (&pilot, EnrollmentPlanAction::Skip, "already enrolled"),
    ] {
        let item = preview
            .items
            .iter()
            .find(|item| item.conversation.id == *id)
            .unwrap();
        assert_eq!((item.action, item.reason.as_str()), (action, reason));
    }
    assert_eq!(
        preview.coverage,
        EnrollmentCoverage {
            enrolled: 1,
            pending: 1,
            excluded: 10
        }
    );
    let reserved_item = preview
        .items
        .iter()
        .find(|item| item.conversation.id == reserved)
        .unwrap();
    assert_eq!(reserved_item.conversation.title, None);
    assert!(!case
        .store()
        .ledger_enrollment(case.browser(), case.owner(), &eligible)
        .await
        .unwrap());
    rules.reserved = None;
    let invalid = read_plan(&case, &EnrollmentPlanRequest::default(), &rules).await;
    assert_eq!(invalid.coverage.pending, 0);
    assert!(invalid.plan_token.is_none());
    case.finish().await;
}

#[tokio::test]
async fn apply_is_explicit_atomic_replay_safe_and_restores_settings_on_undo() {
    let case = LedgerCase::new().await;
    let a = case.conversation("Selected").await;
    let b = case.conversation("Outside").await;
    let excluded = case.conversation("Excluded").await;
    let mut rules = rollout_rules();
    rules.classifications.insert(a.0, work(2));
    rules.classifications.insert(b.0, work(2));
    let before = update(&case, &a, None, Some(FooterMode::Off)).await;
    let previous_limits = LedgerSystemLimits {
        per_hour: 1,
        per_day: 2,
        max_hops: 1,
    };
    case.store()
        .set_ledger_system_limits(case.browser(), case.owner(), &a, Some(&previous_limits))
        .await
        .unwrap();
    let plan = EnrollmentPlanRequest {
        conversations: vec![a.clone(), excluded.clone()],
        wave: Some(2),
    };
    let token = read_plan(&case, &plan, &rules).await.plan_token.unwrap();
    let mut request = EnrollmentApplyRequest {
        plan,
        plan_token: token,
        conversations: vec![a.clone()],
    };
    let (store, browser, owner) = (case.store(), case.browser(), case.owner());

    assert!(matches!(
        store
            .apply_task_center_enrollment(browser, owner, &request, &rules, false)
            .await,
        Err(ResourceError::Conflict("enrollment_apply_disabled"))
    ));
    for skip in [b, excluded] {
        request.conversations.push(skip);
        assert!(matches!(
            store
                .apply_task_center_enrollment(browser, owner, &request, &rules, true)
                .await,
            Err(ResourceError::Conflict("enrollment_not_in_plan"))
        ));
        assert!(!store.ledger_enrollment(browser, owner, &a).await.unwrap());
        request.conversations.pop();
    }
    let mut changed_rules = rollout_rules();
    changed_rules
        .classifications
        .insert(a.0, EnrollmentClassification::Personal);
    assert!(matches!(
        store
            .apply_task_center_enrollment(browser, owner, &request, &changed_rules, true)
            .await,
        Err(ResourceError::Conflict("enrollment_plan_invalid"))
    ));

    let applied = store
        .apply_task_center_enrollment(browser, owner, &request, &rules, true)
        .await
        .unwrap();
    assert_eq!(
        store
            .apply_task_center_enrollment(browser, owner, &request, &rules, true)
            .await
            .unwrap(),
        applied
    );
    let active = store
        .task_center_enrollment_policy(browser, owner, &a)
        .await
        .unwrap();
    assert!(active.enrolled && active.system_caps_zero_at_enrollment);
    assert_eq!(active.source.as_deref(), Some("wave:2"));
    assert_eq!(active.footer_mode, FooterMode::Off);
    let caps = store
        .ledger_system_limits(browser, owner, &a)
        .await
        .unwrap();
    assert_eq!(
        caps.limits,
        LedgerSystemLimits {
            per_hour: 0,
            per_day: 0,
            max_hops: 0
        }
    );
    case.running_turn(&a, "batch-fixture").await;
    let grant = case.grant(&a).await;
    store
        .ledger_agent_command(
            &grant,
            &a,
            &env(
                "rollout-task",
                LedgerCommand::TaskCreate(crate::ledger::tests_fixture::create("rollout-fixture")),
            ),
        )
        .await
        .unwrap();
    let undo = store
        .undo_task_center_enrollment(browser, owner, applied.batch_id)
        .await
        .unwrap();
    assert!(undo.undone);
    assert_eq!(
        store
            .undo_task_center_enrollment(browser, owner, applied.batch_id)
            .await
            .unwrap(),
        undo
    );
    assert_eq!(
        store
            .task_center_enrollment_policy(browser, owner, &a)
            .await
            .unwrap(),
        before
    );
    assert_eq!(
        store
            .ledger_system_limits(browser, owner, &a)
            .await
            .unwrap()
            .limits,
        previous_limits
    );
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM ledger_tasks WHERE conversation_id=?")
        .bind(a.to_string())
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert_eq!(rows, 1);
    let guarded: i64 = sqlx::query_scalar(crate::ledger::ROLLBACK_0114_CHECK)
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert_eq!(
        guarded, 2,
        "policy settings and the audit receipt prevent DDL rollback"
    );
    case.finish_turn(&a, "batch-fixture").await;
    case.finish().await;
}

#[tokio::test]
async fn opt_out_suppresses_dispatch_agent_writes_and_footer_without_rewriting_pilot_enrollment() {
    let lab = Lab::new().await;
    let (store, owner, browser) = (lab.store(), lab.case.owner(), lab.case.browser());
    lab.open("open", ask("question", None)).await;
    let footer = || store.ledger_whatsapp_footer(lab.case.adapter(), owner, &lab.c, "Finished.");
    assert!(footer().await.unwrap().is_some());
    update(&lab.case, &lab.c, None, Some(FooterMode::Off)).await;
    assert!(footer().await.unwrap().is_none());
    update(&lab.case, &lab.c, Some(false), Some(FooterMode::Compact)).await;
    assert!(footer().await.unwrap().is_none());
    assert!(store
        .ledger_enrollment(browser, owner, &lab.c)
        .await
        .unwrap());
    assert!(
        !store
            .ledger_agent_snapshot(&lab.grant, &lab.c)
            .await
            .unwrap()
            .enrolled
    );
    let command = env(
        "blocked",
        LedgerCommand::RequestOpen(ask("new-question", None)),
    );
    assert!(matches!(
        store
            .ledger_agent_command(&lab.grant, &lab.c, &command)
            .await,
        Err(ResourceError::Conflict("ledger_not_enrolled"))
    ));
    lab.case.finish_turn(&lab.c, "first").await;
    lab.message("second", "Another turn", Some(InputAuthor::Owner))
        .await;
    assert!(!lab.case.start_turn_enrolled(&lab.c, "second").await);
    update(&lab.case, &lab.c, Some(true), None).await;
    assert!(footer().await.unwrap().is_some());
    lab.finish().await;
}

#[tokio::test]
async fn undo_refuses_to_replace_newer_owner_settings() {
    let case = LedgerCase::new().await;
    let conversation = case.conversation("Selected").await;
    let mut rules = rollout_rules();
    rules.classifications.insert(conversation.0, work(1));
    let plan = EnrollmentPlanRequest::default();
    let plan_token = read_plan(&case, &plan, &rules).await.plan_token.unwrap();
    let request = EnrollmentApplyRequest {
        plan,
        plan_token,
        conversations: vec![conversation.clone()],
    };
    let (store, browser, owner) = (case.store(), case.browser(), case.owner());
    let batch = store
        .apply_task_center_enrollment(browser, owner, &request, &rules, true)
        .await
        .unwrap();
    let changed = update(&case, &conversation, None, Some(FooterMode::Off)).await;
    assert!(matches!(
        store
            .undo_task_center_enrollment(browser, owner, batch.batch_id)
            .await,
        Err(ResourceError::Conflict("enrollment_batch_changed"))
    ));
    assert_eq!(
        store
            .task_center_enrollment_policy(browser, owner, &conversation)
            .await
            .unwrap(),
        changed
    );
    case.finish().await;
}

#[tokio::test]
async fn clearing_opt_out_does_not_bind_messages_received_while_opted_out() {
    use crate::ledger::tests_binding::{link, pass, quoting};

    let lab = Lab::new().await;
    let request = lab.open("question", ask("question", None)).await;
    update(&lab.case, &lab.c, Some(false), None).await;
    let message = quoting(
        &lab,
        "during-opt-out",
        &format!("{} answer", request.short_ref),
        "",
        true,
    )
    .await;
    assert_eq!(pass(lab.store()).await, 0);
    update(&lab.case, &lab.c, Some(true), None).await;
    pass(lab.store()).await;
    assert!(link(lab.store(), message).await.is_none());
    lab.finish().await;
}
