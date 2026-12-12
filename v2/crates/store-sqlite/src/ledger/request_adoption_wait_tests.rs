use super::*;
use serde_json::json;

#[tokio::test]
async fn historical_answer_leaves_an_independent_task_or_goal_wait_in_control() {
    for (condition, note) in [
        ("dependency", "waiting_on_dependency"),
        ("scheduled", "waiting_for_scheduled_check"),
        ("task-condition", "waiting_on_recorded_condition"),
        ("goal-condition", "waiting_on_recorded_condition"),
        ("goal-review", "waiting_for_advisory_check"),
        ("goal-pause", "waiting_for_active_goal"),
        ("goal-opt-out", "waiting_for_active_goal"),
    ] {
        let lab = Lab::new().await;
        let command = historical_question(&lab, QUESTION).await;
        timer_turn(&lab).await;
        let adopted = lab
            .agent(
                "adopt-before-wait",
                LedgerCommand::RequestAdoptQuestion(command.clone()),
            )
            .await
            .unwrap()
            .request
            .unwrap();
        let expected_system_continuations = record_wait(&lab, &command, condition).await;
        lab.case.finish_turn(&lab.c, "review-turn").await;
        let answer = lab
            .owner(
                "answer-while-waiting",
                LedgerCommand::RequestRespond(RequestRespond {
                    request_id: adopted.id,
                    expected_request_revision: adopted.revision,
                    response: text("PDF"),
                    source: Some(command.source),
                }),
            )
            .await
            .unwrap();
        assert!(answer.applied, "{condition}");
        assert_eq!(answer.request.unwrap().state, RequestState::Satisfied);
        assert_eq!(
            answer.response.unwrap().validation,
            ResponseValidation::Accepted
        );
        assert_eq!(answer.task.unwrap().control, TaskControl::Enabled);
        assert_eq!(answer.note.as_deref(), Some(note), "{condition}");
        assert!(answer.continuation.is_none(), "{condition}");
        assert_eq!(
            lab.count("SELECT count(*) FROM ledger_continuations").await,
            0
        );
        assert_eq!(
            lab.count("SELECT count(*) FROM ledger_system_continuations")
                .await,
            expected_system_continuations,
            "{condition}"
        );
        lab.finish().await;
    }
}

async fn record_wait(lab: &Lab, source: &RequestAdoptQuestion, condition: &str) -> i64 {
    let command = match condition {
        "dependency" => record(source.task_id, "synthetic-condition", None),
        "scheduled" => wait(source.task_id, lab_now() + 3_600_000),
        "task-condition" | "goal-condition" => {
            let (subject, revision) = if condition == "task-condition" {
                (
                    WorkSubject::Task { id: source.task_id },
                    source.expected_task_revision,
                )
            } else {
                (
                    WorkSubject::Goal { id: source.goal_id },
                    source.expected_goal_revision,
                )
            };
            serde_json::from_value(json!({
                "kind": "work.fields.update",
                "subject": subject,
                "expected_revision": revision,
                "wait": {"kind":"conditions", "conditions":[{
                    "condition": "Independent review arrives",
                    "actor": {"kind": "external", "label": "Synthetic reviewer"},
                    "reason": "The reviewer must verify the sample."
                }]}
            }))
            .unwrap()
        }
        "goal-review" => serde_json::from_value(json!({
            "kind": "work.fields.update",
            "subject": {"kind": "goal", "id": source.goal_id},
            "expected_revision": source.expected_goal_revision,
            "next_check": {"kind":"date", "date":"2028-02-29", "timezone":"UTC"}
        }))
        .unwrap(),
        "goal-pause" => {
            let pause = LedgerCommand::GoalSet(GoalSet {
                target: GoalSetTarget::Edit {
                    goal_id: source.goal_id,
                    expected_revision: source.expected_goal_revision,
                },
                fields: GoalFields {
                    title: "Verify synthetic report".into(),
                    objective: "Verify two synthetic samples.".into(),
                    status: GoalStatus::Paused,
                    progress: None,
                    next_step: None,
                },
                position: None,
                tell_thread: false,
            });
            assert!(lab.owner("pause-goal", pause).await.unwrap().applied);
            return 0;
        }
        "goal-opt-out" => {
            assert!(lab
                .store()
                .set_task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c, false)
                .await
                .unwrap());
            return 0;
        }
        _ => panic!("unexpected fixture {condition}"),
    };
    assert!(
        lab.agent("record-independent-wait", command)
            .await
            .unwrap()
            .applied
    );
    i64::from(condition == "scheduled")
}
