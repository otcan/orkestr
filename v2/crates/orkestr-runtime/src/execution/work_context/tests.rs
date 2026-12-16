use super::*;
use uuid::Uuid;

mod policy;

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

fn assert_policy_once(text: &str) {
    assert_eq!(text.matches("[Orkestr thread work v1.").count(), 1);
    assert!(text.contains(thread_work::POLICY) || text.contains(thread_work::COMPACT));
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
    assert_policy_once(&rendered);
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
    // Operating policy is separate from the recorded facts, including compact views.
    assert!(rendered.get("goal_review").is_none());
    assert!(projection(&context, Role::Deep, 2)
        .get("goal_review")
        .is_none());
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
    let rules = rules();
    let refresh = refresh(&context, Role::Deep, Some(&rules));
    let notice = format!("[Orkestr current work v1: state omitted by input budget; unavailable here, not empty. {refresh}]\n{}", thread_work::COMPACT);
    let raw = "x".repeat(MAX_INPUT_BYTES - notice.len() - 2);
    let (rendered, delivery) = with_text(&context, Role::Deep, &raw, raw.clone(), Some(&rules));
    assert_eq!(delivery, Delivery::RefreshOnly);
    assert_eq!(rendered, format!("{notice}\n\n{raw}"));
    assert_eq!(rendered.len(), MAX_INPUT_BYTES);
    assert_policy_once(&rendered);
    // One byte less room for the notice, and an input using the entire bound,
    // both need a separate native block. The owner block remains byte-exact.
    for raw in [format!("{raw}x"), "x".repeat(MAX_INPUT_BYTES)] {
        let (rendered, delivery) = with_text(&context, Role::Deep, &raw, raw.clone(), Some(&rules));
        assert_eq!(delivery, Delivery::SeparateContext);
        assert_eq!(rendered, raw);
        let input = render(&context, Role::Deep, &raw, raw.clone(), Some(&rules));
        let codex = input.codex();
        let claude = input.claude();
        assert_eq!(codex[1]["text"], raw);
        assert_eq!(claude[1]["text"], raw);
        assert_eq!(codex[0]["text"], claude[0]["text"]);
        let note = codex[0]["text"].as_str().unwrap();
        assert_policy_once(note);
        assert!(note.contains("\"sampled_ms\":123"));
        assert!(note.contains("snapshot --json"));
        assert!(note.len() <= MAX_CONTEXT_BYTES - 1_024);
    }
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
        kind: Default::default(),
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
        continuous: None,
        continuous_task_options: Vec::new(),
        completion_check: Some(GoalCompletionCheck {
            finding: GoalCompletionFinding::NoMatchingSuccessor,
            task_id: LedgerTaskId(Uuid::from_u128(500)),
            task_short_ref: "T-20".into(),
            task_revision: 2,
            completion_event_sequence: 37,
            checked_ms: 120,
        }),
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
    assert_eq!(
        state["goals"][0]["completion_check"]["finding"],
        "no_matching_successor"
    );
    assert_eq!(
        state["goals"][0]["completion_check"]["completion_event_sequence"],
        37
    );
    assert_eq!(state["omitted"]["tasks_from_snapshot"], 10);
    assert_eq!(state["omitted"]["task_metadata"], true);

    // The authoritative typed view replaces the fallback goal rows. Its
    // bounded native representation must retain the recorded completion finding.
    let typed: CurrentWork = serde_json::from_value(json!({
        "version":1,"state":"available","conversation_id":context.conversation_id,
        "run_id":context.run_id,"input_message_id":context.input_message_id,
        "observed_ms":123,"snapshot_sequence":42,"current_task_id":null,
        "current_task_ambiguous":false,"selected_goal_id":null,"goals_enabled":true,
        "tasks":[],"requests":[],"unpublished_questions":[],"more_rows":false,
        "goals":[{"id":goal_id,"title":"Synthetic goal","revision":3,
            "status":"unknown","done_when":null,"next_step":null,
            "work":WorkFields::default(),"verified_result":null}]
    }))
    .unwrap();
    context.snapshot.as_mut().unwrap().current_work = Some(typed);
    let (rendered, _) = with_text(&context, Role::Deep, raw, raw.into(), Some(&rules()));
    let state: Value = serde_json::from_str(rendered.lines().nth(1).unwrap()).unwrap();
    assert_eq!(
        state["goals"][0]["completion_check"],
        json!(context.snapshot.as_ref().unwrap().goals[0].completion_check)
    );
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
fn fast_worker_and_parallel_inputs_keep_their_existing_role_and_native_shape() {
    let mut context = context();
    let raw = "Read this exact status\nwith Unicode: ß猫";
    let fast = super::super::turn_text(Role::Fast, "synthetic", raw, false, false, false);
    for (role, read_only, state, decorated) in [
        (Role::Fast, true, WorkContextState::Unavailable, fast),
        (
            Role::Worker,
            false,
            WorkContextState::DelegatedScope,
            format!("[Verified Worker assignment]\n\n{raw}"),
        ),
        (
            Role::Deep,
            true,
            WorkContextState::Unavailable,
            format!("[Parallel Deep read-only assignment]\n\n{raw}"),
        ),
    ] {
        context.read_only = read_only;
        context.state = state;
        let (rendered, delivery) =
            with_text(&context, role, raw, decorated.clone(), Some(&rules()));
        assert_eq!(delivery, Delivery::OutOfScope);
        assert_eq!(rendered, decorated);
        let input = render(&context, role, raw, decorated.clone(), Some(&rules()));
        assert_eq!(
            input.codex(),
            json!([{
                "type":"text", "text":decorated, "text_elements":[],
            }])
        );
        assert_eq!(input.claude(), json!(decorated));
        assert!(input.supplement.is_none());
        assert!(!rendered.contains("[Orkestr current work"));
        assert!(!rendered.contains("[Orkestr thread work"));
        assert!(rendered.ends_with(raw));
        if role == Role::Fast {
            assert!(rendered.starts_with(FAST_TURN_NOTE));
            assert_eq!(rendered.matches(FAST_TURN_NOTE).count(), 1);
        }
    }
}

#[test]
fn maximum_admitted_fast_input_preserves_owner_content_and_leading_role_note() {
    let mut context = context();
    context.read_only = true;
    context.state = WorkContextState::Unavailable;
    let suffix = "ß猫";
    let raw = format!(
        "{}{suffix}",
        "x".repeat(orkestr_v2_store_sqlite::FAST_INPUT_BUDGET - suffix.len()),
    );
    assert_eq!(raw.len(), orkestr_v2_store_sqlite::FAST_INPUT_BUDGET);
    let decorated = super::super::turn_text(Role::Fast, "synthetic", &raw, false, false, false);
    assert!(decorated.len() <= MAX_INPUT_BYTES);
    let input = render(
        &context,
        Role::Fast,
        &raw,
        decorated.clone(),
        Some(&rules()),
    );
    assert_eq!(input.text, decorated);
    assert!(input.supplement.is_none());
    let codex = input.codex();
    assert_eq!(codex.as_array().unwrap().len(), 1);
    assert_eq!(codex[0]["text"], decorated);
    assert_eq!(input.claude(), json!(decorated));
    let (note, body) = input.text.split_once("\n\n").unwrap();
    assert_eq!(note, FAST_TURN_NOTE);
    assert_eq!(body, raw);
}

#[test]
fn primary_deep_unavailable_context_is_explicit_and_unenrolled_is_unchanged() {
    let mut context = context();
    context.state = WorkContextState::Unavailable;
    let (rendered, delivery) = with_text(
        &context,
        Role::Deep,
        "input",
        "input".into(),
        Some(&rules()),
    );
    assert_eq!(delivery, Delivery::Snapshot);
    assert_eq!(rendered.matches("[Orkestr current work").count(), 1);
    assert!(rendered.contains("\"state\":\"unavailable\""));
    assert!(rendered.contains("\"current_task_selection\":\"unknown\""));
    assert!(rendered.contains("Scoped ledger authorization or state could not be established"));
    assert!(!rendered.contains("\"tasks\":[]"));
    assert!(!rendered.contains("python3"));
    assert!(rendered.ends_with("input"));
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
    let unassigned_source = Uuid::from_u128(18);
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
        "unassigned_work":[{"run_id":Uuid::from_u128(19),
            "source_message_id":unassigned_source,"source_sequence":40,
            "declared_ms":120,"next_action":"Link the earlier synthetic owner input"}],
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
        assert_eq!(state["unassigned_work"].as_array().unwrap().len(), 1);
        assert_eq!(
            state["unassigned_work"][0]["source_message_id"],
            json!(unassigned_source)
        );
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
    assert_eq!(state["omitted"]["unassigned_work"], 1);
    assert_eq!(state["unassigned_work_source"], json!(unassigned_source));
}
