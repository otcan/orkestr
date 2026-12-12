use super::*;
use orkestr_v2_contracts::ledger::*;

#[tokio::test]
async fn orientation_reads_current_goal_at_consumption_and_preserves_input() {
    let (f, authority) = running().await;
    let request = request(&f, &authority, "orientation-steer").await;
    let (receipt, reservation) = f
        .handle
        .steer_execution_authenticated(&f.token, &f.conversation, &request, Some(&authority))
        .await
        .unwrap();
    // Both enrollment and the accepted goal arrive after steering admission.
    // The consumed delivery must observe them rather than an older run snapshot.
    f.store
        .ledger_enroll(&f.token, &f.owner, &f.conversation, true)
        .await
        .unwrap();
    let goal = f
        .store
        .ledger_owner_command(
            &f.token,
            &f.owner,
            &LedgerCommandEnvelope {
                command_id: "synthetic-goal-after-steering".into(),
                command: LedgerCommand::GoalSet(GoalSet {
                    target: GoalSetTarget::Create {
                        conversation_id: f.conversation.clone(),
                    },
                    fields: GoalFields {
                        title: "A synthetic accepted outcome".into(),
                        objective: "The synthetic report passes the owner's review".into(),
                        status: GoalStatus::Active,
                        progress: None,
                        next_step: None,
                    },
                    position: None,
                    tell_thread: false,
                }),
            },
        )
        .await
        .unwrap()
        .goal
        .unwrap();
    let SteeringConsumption::Deliver(delivery) = f
        .handle
        .consume_codex_steering(reservation.unwrap())
        .await
        .unwrap()
    else {
        panic!("expected one consumed steering delivery")
    };
    assert_eq!(delivery.text(), request.text);
    let context = delivery.work_context();
    assert_eq!(context.state, WorkContextState::Available);
    assert_eq!(context.input_message_id, receipt.message_id.0);
    assert_eq!(context.run_id, receipt.run_id.0);
    assert!(!context.read_only);
    assert_eq!(context.snapshot.as_ref().unwrap().goals[0].id, goal.id);
    assert_eq!(
        context.snapshot.as_ref().unwrap().goals[0].revision,
        goal.revision
    );
}
