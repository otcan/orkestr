use super::{
    outcomes::{follow_up, status, submit},
    *,
};

#[tokio::test]
async fn execution_result_records_its_source_and_verified_effectiveness() {
    for verified in [false, true] {
        let lab = Lab::new().await;
        let (goal, task) = setup(&lab, 5).await;
        let initial = evidence(&lab, goal, task, "baseline").await;
        let initial = submit(&lab, "baseline-result", initial).await;
        let latest = status(&lab).await.latest.unwrap();
        assert_eq!(latest.verified_outcome_change, Some(false));
        assert_eq!(latest.source_continuation_id, None);

        let continuation = lab
            .agent("continue", next(&initial))
            .await
            .unwrap()
            .system_continuation
            .unwrap();
        follow_up(&lab, "execution").await;
        let mut result = evidence(&lab, goal, task, "execution").await;
        if verified {
            let request = lab
                .open(
                    "missing-input",
                    RequestOpen {
                        blocking: false,
                        ..ask("missing-input", Some(task))
                    },
                )
                .await;
            lab.owner(
                "resolve-input",
                respond(request.id, request.revision, text("Ready")),
            )
            .await
            .unwrap();
            let sequence = sqlx::query_scalar(
                "SELECT sequence FROM ledger_events WHERE owner_id=? AND command_id='resolve-input'
                 AND event='request.satisfied'",
            )
            .bind(lab.case.owner().to_string())
            .fetch_one(&lab.store().pool)
            .await
            .unwrap();
            let mark = lab
                .owner(
                    "verify-outcome",
                    LedgerCommand::WorkProgressRecord(WorkProgressRecord {
                        subject: WorkSubject::Task { id: task },
                        expected_revision: lab.detail(task).await.task.revision,
                        progress_kind: ProgressKind::BlockerResolution,
                        summary: "The required sample value is available.".into(),
                        evidence: EvidenceInput {
                            kind: WorkEvidenceKind::Request,
                            source_id: request.id.to_string(),
                            source_ms: now_ms(),
                            verification: Verification::Verified {
                                receipt: EvidenceReceipt::LedgerEvent { sequence },
                            },
                            reason: "The accepted answer supplies the sample value.".into(),
                        },
                    }),
                )
                .await
                .unwrap()
                .work
                .unwrap();
            result.evidence_id = mark.evidence_id.unwrap();
            result.expected_task_revision = mark.revision;
        }
        let result = submit(&lab, "execution-result", result).await;
        let current = status(&lab).await;
        let latest = current.latest.unwrap();
        assert_eq!(latest.source_continuation_id, Some(continuation.id));
        assert_eq!(latest.evidence_id, result.evidence_id);
        assert_eq!(latest.verified_outcome_change, Some(verified));
        assert_eq!(
            current.status_line.as_deref(),
            Some(if verified {
                "Outcome changed"
            } else {
                "Outcome reported"
            })
        );
        lab.finish().await;
    }
}
