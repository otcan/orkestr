use super::*;
use uuid::Uuid;

fn context() -> AgentWorkContext {
    let id = Uuid::from_u128(1);
    AgentWorkContext {
        schema_version: 1,
        conversation_id: id,
        run_id: id,
        input_message_id: id,
        sampled_ms: 123,
        read_only: false,
        state: WorkContextState::Available,
        current_task_ids: Vec::new(),
        snapshot: None,
        task_work: Vec::new(),
        dependencies: None,
        task_work_truncated: false,
    }
}

fn rules() -> DeepHouseRules {
    DeepHouseRules {
        reply_attach_tool: "/opt/synthetic/reply_attach.py".into(),
        agent_timer_tool: "/opt/synthetic/agent_timer.py".into(),
        v2_url: "http://127.0.0.1:19822".into(),
        grant_dir: "/srv/synthetic/grants".into(),
        local_files_tool: None,
        ledger_tool: Some("/opt/synthetic/ledger.py".into()),
    }
}

#[test]
fn actual_identity_and_scoped_refresh_precede_unchanged_input() {
    let context = context();
    let raw = "An exact owner input\nwith Unicode: ß猫";
    let (rendered, delivery) = with_text(&context, Role::Deep, raw, raw.into(), Some(&rules()));
    assert_eq!(delivery, Delivery::Snapshot);
    assert!(rendered.ends_with(raw));
    assert!(rendered.contains(&context.conversation_id.to_string()));
    assert!(rendered.contains("snapshot --json"));
    assert!(rendered.contains("\"sampled_ms\":123"));
    assert!(rendered.contains("\"current_task_selection\":\"unassigned\""));
    assert!(!rendered.contains("Task T-"));
}

#[test]
fn compact_context_keeps_the_current_obligation_and_exposes_coverage_limits() {
    let mut context = context();
    let tasks = (20..37).map(Uuid::from_u128).collect::<Vec<_>>();
    context.snapshot = Some(
        serde_json::from_value(json!({
            "conversation_id": context.conversation_id, "run_id": context.run_id,
            "input_message_id": context.input_message_id, "enrolled": true,
            "goals_enabled": true, "goals_total": 0, "goals": [],
            "tasks": [], "requests": [], "snapshot_sequence": 42,
            "turn_dispositions": [{
                "run_id": context.run_id, "conversation_id": context.conversation_id,
                "input_message_id": context.input_message_id, "status": "pending",
                "revision": 3, "affected_task_ids": tasks,
                "repair_owner": {"kind": "agent", "conversation_id": context.conversation_id},
                "created_ms": 1, "updated_ms": 2,
            }],
        }))
        .unwrap(),
    );
    let rendered = projection(&context, Role::Deep, 0);
    assert_eq!(rendered["current_turn"]["revision"], 3);
    assert_eq!(rendered["current_turn"]["affected_tasks_total"], 17);
    assert_eq!(
        rendered["current_turn"]["affected_task_ids"]
            .as_array()
            .unwrap()
            .len(),
        16
    );
    assert_eq!(rendered["current_turn"]["affected_tasks_truncated"], true);
    assert_eq!(rendered["omitted"]["turn_dispositions_from_snapshot"], 1);
    assert!(refresh(&context, Role::Deep, Some(&rules())).contains("turn-disposition"));
    assert!(!refresh(&context, Role::Worker, Some(&rules())).contains("record turn-disposition"));
}

#[test]
fn input_budget_falls_back_without_truncating_the_owner_message() {
    let context = context();
    let raw = "x".repeat(MAX_INPUT_BYTES - 850);
    let (rendered, delivery) = with_text(&context, Role::Deep, &raw, raw.clone(), Some(&rules()));
    assert_eq!(delivery, Delivery::RefreshOnly);
    assert!(rendered.contains("state omitted by input budget"));
    assert!(rendered.ends_with(&raw));
    assert!(rendered.len() <= MAX_INPUT_BYTES);
    // At the exact bound, a separate native text block carries the observation
    // under the same consumed input identity. The owner block is byte-exact.
    let raw = "x".repeat(MAX_INPUT_BYTES);
    let (rendered, delivery) = with_text(&context, Role::Deep, &raw, raw.clone(), Some(&rules()));
    assert_eq!(delivery, Delivery::SeparateContext);
    assert_eq!(rendered, raw);
    let input = render(&context, Role::Deep, &raw, raw.clone(), Some(&rules()));
    let codex = input.codex();
    let claude = input.claude();
    assert_eq!(codex[1]["text"], raw);
    assert_eq!(claude[1]["text"], raw);
    assert_eq!(codex[0]["text"], claude[0]["text"]);
    let note = codex[0]["text"].as_str().unwrap();
    assert!(note.contains("\"sampled_ms\":123"));
    assert!(note.contains("snapshot --json"));
    assert!(note.len() <= MAX_CONTEXT_BYTES - 1_024);
}

#[test]
fn a_large_canonical_snapshot_shrinks_with_explicit_omissions_and_unknowns() {
    let mut context = context();
    let task_id = LedgerTaskId(Uuid::from_u128(2));
    let goal_id = LedgerGoalId(Uuid::from_u128(3));
    let tasks = (0..12)
        .map(|index| {
            json!({
                "id": if index == 0 { task_id.0 } else { Uuid::from_u128(100 + index) },
                "short_ref": format!("T-{}", index + 1),
                "conversation_id": context.conversation_id,
                "task_key": format!("synthetic-{index}"),
                "title": "Synthetic task ".repeat(12),
                "outcome": "A recorded outcome ".repeat(64),
                "acceptance": "A recorded acceptance condition ".repeat(64),
                "checkpoint": "Reported only; no verified receipt",
                "next_step": "A recorded next step ".repeat(64),
                "lifecycle": "active", "control": "enabled", "priority": 0,
                "revision": 7, "created_by": "agent", "created_ms": 1,
                "updated_ms": 122, "display": "planned", "open_requests": 0,
            })
        })
        .collect::<Vec<_>>();
    let mut snapshot: LedgerAgentSnapshot = serde_json::from_value(json!({
        "conversation_id": context.conversation_id, "run_id": context.run_id,
        "enrolled": true, "goals_enabled": true, "goals_total": 1,
        "tasks": tasks, "requests": [], "snapshot_sequence": 42,
        "input_message_id": context.input_message_id,
    }))
    .unwrap();
    snapshot.goals.push(LedgerGoal {
        id: goal_id,
        state: GoalState {
            title: "Synthetic goal without an accepted success condition".into(),
            linked_task_ids: vec![task_id],
            ..GoalState::default()
        },
        revision: 3,
        updated_ms: Some(121),
        source_failure: None,
        last_actor: LedgerActor::Agent,
        last_agent_run_id: Some(context.run_id),
        pending_decision: None,
        latest_decision: None,
        work_fields: WorkFields::default(),
        last_verified_progress: None,
        recorded: None,
    });
    context.current_task_ids = vec![task_id];
    context.task_work = vec![TaskWorkContext {
        task_id,
        goal_id: Some(goal_id),
        fields: WorkFields::default(),
        last_verified_progress: None,
    }];
    context.task_work_truncated = true;
    context.snapshot = Some(snapshot);
    let raw = "Continue the assigned work";
    let (rendered, delivery) = with_text(&context, Role::Deep, raw, raw.into(), Some(&rules()));
    assert_eq!(delivery, Delivery::Compact);
    assert!(rendered.ends_with(raw));
    assert!(rendered.len() - raw.len() <= MAX_CONTEXT_BYTES + 2);
    let state: Value = serde_json::from_str(rendered.lines().nth(1).unwrap()).unwrap();
    assert_eq!(state["snapshot_sequence"], 42);
    assert_eq!(state["current_goal_ids"][0], goal_id.to_string());
    assert_eq!(state["tasks"][0]["id"], task_id.to_string());
    assert_eq!(state["tasks"][0]["revision"], 7);
    assert_eq!(state["tasks"][0]["acceptance"]["truncated"], true);
    assert_eq!(
        state["tasks"][0]["metadata"]["last_verified_progress"],
        Value::Null
    );
    assert_eq!(state["goals"][0]["accepted_done_condition"], Value::Null);
    assert_eq!(state["omitted"]["tasks_from_snapshot"], 10);
    assert_eq!(state["omitted"]["task_metadata"], true);
}

#[test]
fn escaped_input_keeps_broker_frame_room_without_losing_original_text() {
    let context = context();
    let raw = "\u{1}".repeat(8_000);
    let (rendered, _) = with_text(&context, Role::Deep, &raw, raw.clone(), Some(&rules()));
    assert!(rendered.ends_with(&raw));
    assert!(serde_json::to_string(&rendered).unwrap().len() <= MAX_ESCAPED_BYTES);
    let raw = "\u{1}".repeat(MAX_ESCAPED_BYTES / 6);
    let (rendered, delivery) = with_text(&context, Role::Deep, &raw, raw.clone(), Some(&rules()));
    assert_eq!(delivery, Delivery::SeparateContext);
    assert_eq!(rendered, raw);
    let input = render(&context, Role::Deep, &raw, raw.clone(), Some(&rules()));
    assert!(input.codex()[0]["text"]
        .as_str()
        .unwrap()
        .contains("sampled_ms"));
    assert_eq!(input.codex()[1]["text"], raw);
    assert!(input.codex().to_string().len() < 65_536 - 1_024);
}

#[test]
fn full_escaped_input_reaches_both_native_shapes_with_one_context_block() {
    let raw = format!("{}{}", "\"\\\n".repeat(4_096), "x".repeat(20_480));
    assert_eq!(raw.len(), MAX_INPUT_BYTES);
    let context = context();
    let input = render(&context, Role::Deep, &raw, raw.clone(), Some(&rules()));
    for blocks in [input.codex(), input.claude()] {
        assert_eq!(blocks.as_array().unwrap().len(), 2);
        assert_eq!(blocks[1]["text"], raw);
        assert!(blocks.to_string().len() < 65_536 - 1_024);
        assert!(blocks[0]["text"]
            .as_str()
            .unwrap()
            .contains("current work v1"));
    }
}

#[test]
fn fast_and_parallel_context_never_advertise_a_mutation_or_refresh_grant() {
    let mut context = context();
    context.read_only = true;
    for role in [Role::Fast, Role::Deep] {
        let raw = "Read this status";
        let decorated = if role == Role::Fast {
            format!("{FAST_TURN_NOTE}\n\n{raw}")
        } else {
            raw.into()
        };
        let (rendered, _) = with_text(&context, role, raw, decorated, Some(&rules()));
        assert!(rendered.contains("no ledger write grant"));
        assert!(!rendered.contains("python3"));
        if role == Role::Fast {
            assert!(rendered.contains(FAST_TURN_NOTE));
        }
    }
}

#[test]
fn full_fast_input_puts_mandatory_role_note_in_context_not_owner_block() {
    let mut context = context();
    context.read_only = true;
    let raw = "x".repeat(MAX_INPUT_BYTES);
    let input = render(
        &context,
        Role::Fast,
        &raw,
        format!("{FAST_TURN_NOTE}\n\n{raw}"),
        Some(&rules()),
    );
    for blocks in [input.codex(), input.claude()] {
        assert_eq!(blocks.as_array().unwrap().len(), 2);
        assert_eq!(blocks[1]["text"], raw);
        let note = blocks[0]["text"].as_str().unwrap();
        assert!(note.starts_with("[Orkestr current work v1."));
        assert!(note.contains(FAST_TURN_NOTE));
        assert!(note.contains("no ledger write grant"));
        assert!(note.len() <= MAX_CONTEXT_BYTES - 1_024);
        assert!(blocks.to_string().len() < 65_536 - 1_024);
        assert!(!note.contains("python3"));
    }
}

#[test]
fn unavailable_and_delegated_context_are_explicit_and_unenrolled_is_unchanged() {
    let mut context = context();
    for state in [
        WorkContextState::Unavailable,
        WorkContextState::DelegatedScope,
    ] {
        context.state = state;
        let role = if context.state == WorkContextState::DelegatedScope {
            Role::Worker
        } else {
            Role::Deep
        };
        let (rendered, _) = with_text(&context, role, "input", "input".into(), None);
        assert!(rendered.contains(&serde_json::to_string(&context.state).unwrap()));
        assert!(!rendered.contains("\"tasks\":[]"));
        if context.state == WorkContextState::Unavailable {
            assert!(rendered.contains("\"current_task_selection\":\"unknown\""));
        }
    }
    context.state = WorkContextState::NotEnrolled;
    assert_eq!(
        with_text(&context, Role::Deep, "input", "input".into(), None),
        ("input".into(), Delivery::NotEnrolled)
    );
}

#[test]
fn excerpts_are_utf8_safe_and_explicitly_truncated() {
    let value = excerpt("猫猫猫", 4);
    assert_eq!(value["text"], "猫");
    assert_eq!(value["truncated"], true);
    assert_eq!(optional(None, 4), Value::Null);
}

#[test]
fn canonical_typed_work_uses_one_bounded_native_context_and_keeps_ambiguity() {
    let mut context = context();
    let task = LedgerTaskId(Uuid::from_u128(17));
    let work: CurrentWork = serde_json::from_value(json!({
        "version":1, "state":"available", "conversation_id":context.conversation_id,
        "run_id":context.run_id, "input_message_id":context.input_message_id,
        "observed_ms":123, "snapshot_sequence":42, "current_task_id":task,
        "current_task_ambiguous":false, "selected_goal_id":null, "goals_enabled":true,
        "tasks":[{"id":task, "ref":"T-17", "revision":4, "title":"Synthetic report",
            "acceptance":"The synthetic report is reviewed", "lifecycle":"active", "control":"enabled",
            "paused_until_ms":null, "next_step":"Review the report", "next_check_ms":null,
            "goal_id":null, "work":WorkFields::default(),
            "dependencies":{"waiting":[],"more":false}, "reconciliation":null, "verified_result":null}],
        "goals":[], "requests":[], "unpublished_questions":[], "more_rows":false,
    })).unwrap();
    context.snapshot = Some(
        serde_json::from_value(json!({
            "conversation_id":context.conversation_id, "run_id":context.run_id,
            "enrolled":true, "goals_enabled":true, "goals_total":0,
            "tasks":[], "requests":[], "snapshot_sequence":42,
            "current_work":work,
        }))
        .unwrap(),
    );
    for raw in [
        "Review the original input".to_owned(),
        "x".repeat(MAX_INPUT_BYTES),
    ] {
        let input = render(&context, Role::Deep, &raw, raw.clone(), Some(&rules()));
        let blocks = input.codex();
        let rendered = blocks[0]["text"].as_str().unwrap();
        assert_eq!(rendered.matches("[Orkestr current work").count(), 1);
        let state: Value = serde_json::from_str(rendered.lines().nth(1).unwrap()).unwrap();
        assert_eq!(state["current_task_id"], task.to_string());
        assert_eq!(state["current_task_selection"], "canonical_links");
        assert_eq!(
            state["tasks"][0]["acceptance"],
            "The synthetic report is reviewed"
        );
        assert!(state["tasks"][0]["verified_result"].is_null());
        if raw.len() == MAX_INPUT_BYTES {
            assert_eq!(blocks[1]["text"], raw);
            assert_eq!(input.claude()[1]["text"], raw);
        } else {
            assert!(rendered.ends_with(&raw));
        }
    }
    let work = context
        .snapshot
        .as_mut()
        .unwrap()
        .current_work
        .as_mut()
        .unwrap();
    work.current_task_id = None;
    work.current_task_ambiguous = true;
    let state = projection(&context, Role::Deep, 0);
    assert_eq!(state["current_task_selection"], "ambiguous");
    assert_eq!(state["current_task_ids"], json!([]));
    assert_eq!(state["omitted"]["tasks_from_projection"], 1);
}
