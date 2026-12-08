use super::*;

fn respond_json() -> &'static str {
    r#"{"command_id":"web-1","command":{"kind":"request.respond","request_id":"6f1c2d3e-4b5a-4c6d-8e7f-0a1b2c3d4e5f","expected_request_revision":3,"response":{"kind":"choice","option":"b"}}}"#
}

#[test]
fn respond_envelope_round_trips_and_validates() {
    let envelope: LedgerCommandEnvelope = serde_json::from_str(respond_json()).unwrap();
    assert!(envelope.is_valid());
    assert_eq!(envelope.command.kind(), "request.respond");
    let again: LedgerCommandEnvelope =
        serde_json::from_str(&serde_json::to_string(&envelope).unwrap()).unwrap();
    assert_eq!(again, envelope);
}

#[test]
fn unknown_fields_and_actor_claims_are_refused() {
    let claimed = respond_json().replace(
        r#""expected_request_revision""#,
        r#""actor":"owner","expected_request_revision""#,
    );
    assert!(serde_json::from_str::<LedgerCommandEnvelope>(&claimed).is_err());
}

fn open(kind: RequestKind) -> RequestOpen {
    RequestOpen {
        request_key: "cover-address".into(),
        task_id: None,
        request_kind: kind,
        question: "Which legal address goes on the cover page?".into(),
        context: None,
        options: vec![],
        recommended: None,
        after_answer: "Finish the cover page.".into(),
        blocking: true,
        action: None,
        expires_ms: None,
    }
}

#[test]
fn request_open_round_trips_inside_the_command_tag() {
    let envelope = LedgerCommandEnvelope {
        command_id: "agent-1".into(),
        command: LedgerCommand::RequestOpen(open(RequestKind::Information)),
    };
    let text = serde_json::to_string(&envelope).unwrap();
    assert!(
        text.contains(r#""kind":"request.open""#)
            && text.contains(r#""request_kind":"information""#)
    );
    assert_eq!(
        serde_json::from_str::<LedgerCommandEnvelope>(&text).unwrap(),
        envelope
    );
    for command in [
        LedgerCommand::TaskComplete(TaskComplete {
            task_id: LedgerTaskId(uuid::Uuid::nil()),
            expected_revision: Some(2),
            summary: "Done".into(),
            evidence: vec![Evidence {
                kind: EvidenceKind::Test,
                reference: "cargo test -p demo".into(),
                sha256: None,
                validation: "passed".into(),
            }],
        }),
        LedgerCommand::RequestRespond(RequestRespond {
            request_id: LedgerRequestId(uuid::Uuid::nil()),
            expected_request_revision: 1,
            response: ResponseValue::Choice {
                option: "a".into(),
                note: None,
            },
        }),
    ] {
        let text = serde_json::to_string(&command).unwrap();
        assert_eq!(
            serde_json::from_str::<LedgerCommand>(&text).unwrap(),
            command,
            "{text}"
        );
    }
}

#[test]
fn request_shapes_follow_their_kind() {
    assert!(open(RequestKind::Information).is_valid());
    // A choice needs 2..=8 distinct options.
    let mut choice = open(RequestKind::Choice);
    assert!(!choice.is_valid());
    choice.options = vec![
        RequestOption {
            key: "a".into(),
            label: "Benchmark".into(),
        },
        RequestOption {
            key: "a".into(),
            label: "Robustness".into(),
        },
    ];
    assert!(!choice.is_valid());
    choice.options[1].key = "b".into();
    assert!(choice.is_valid());
    // An approval needs the exact action digest; nothing else may carry one.
    let mut approval = open(RequestKind::Approval);
    assert!(!approval.is_valid());
    approval.action = Some(ApprovalAction {
        digest: "a".repeat(64),
        summary: "Submit v3 to the buyer".into(),
    });
    assert!(approval.is_valid());
    let mut info = open(RequestKind::Information);
    info.action = approval.action.clone();
    assert!(!info.is_valid());
}

#[test]
fn response_values_fit_only_their_kind() {
    let text = ResponseValue::Text {
        text: "Main street 1".into(),
    };
    assert!(text.fits(RequestKind::Information) && !text.fits(RequestKind::Approval));
    let approve = ResponseValue::Approval {
        decision: ApprovalDecision::Approve,
        action_digest: "b".repeat(64),
        note: None,
    };
    assert!(
        approve.is_valid()
            && approve.fits(RequestKind::Approval)
            && !approve.fits(RequestKind::Choice)
    );
    assert!(!ResponseValue::Text { text: "  ".into() }.is_valid());
}

#[test]
fn completion_needs_evidence() {
    let mut complete = TaskComplete {
        task_id: LedgerTaskId(uuid::Uuid::nil()),
        expected_revision: None,
        summary: "Report published".into(),
        evidence: vec![],
    };
    assert!(!complete.is_valid());
    complete.evidence.push(Evidence {
        kind: EvidenceKind::Artifact,
        reference: "reports/benchmark.pdf".into(),
        sha256: Some("c".repeat(64)),
        validation: "opened and checked page count".into(),
    });
    assert!(complete.is_valid());
}

#[test]
fn request_refs_parse_strictly() {
    assert_eq!(parse_request_ref("R-42"), Some(42));
    assert_eq!(parse_request_ref("r-7"), Some(7));
    assert_eq!(parse_request_ref("R-0"), None);
    assert_eq!(parse_request_ref("R-"), None);
    assert_eq!(parse_request_ref("R-4a"), None);
    assert_eq!(request_ref(42), "R-42");
    assert_eq!(task_ref(3), "T-3");
}

#[test]
fn state_strings_round_trip() {
    for state in RequestState::ALL {
        assert_eq!(RequestState::parse(state.as_str()), Some(*state));
    }
    for state in ContinuationState::ALL {
        assert_eq!(ContinuationState::parse(state.as_str()), Some(*state));
    }
    assert!(TaskLifecycle::Cancelled.is_closed() && !TaskLifecycle::Planned.is_closed());
}

#[test]
fn wait_and_dependency_commands_round_trip_and_validate() {
    let task = LedgerTaskId(uuid::Uuid::from_u128(1));
    let wait = TaskWait {
        task_id: task,
        until_ms: 1_800_000_000_000,
        timezone: "Europe/Berlin".into(),
        reason: "The buyer answers clarifications on Fridays".into(),
    };
    let record = DependencyRecord {
        task_id: task,
        dependency_key: "draft-done".into(),
        dependency_kind: DependencyKind::TaskOutcome,
        upstream_task_id: Some(LedgerTaskId(uuid::Uuid::from_u128(2))),
        description: "The draft task is completed".into(),
    };
    let satisfy = DependencySatisfy {
        task_id: task,
        dependency_key: "draft-done".into(),
        evidence: vec![Evidence {
            kind: EvidenceKind::Link,
            reference: "T-2".into(),
            sha256: None,
            validation: "T-2 completed with its report".into(),
        }],
        reason: "The draft exists now".into(),
    };
    for (command, kind) in [
        (LedgerCommand::TaskWait(wait.clone()), "task.wait"),
        (
            LedgerCommand::DependencyRecord(record.clone()),
            "dependency.record",
        ),
        (
            LedgerCommand::DependencySatisfy(satisfy.clone()),
            "dependency.satisfy",
        ),
    ] {
        assert!(command.is_valid(), "{kind}");
        assert_eq!(command.kind(), kind);
        let text = serde_json::to_string(&command).unwrap();
        assert!(text.contains(&format!(r#""kind":"{kind}""#)), "{text}");
        assert_eq!(
            serde_json::from_str::<LedgerCommand>(&text).unwrap(),
            command
        );
    }
    assert!(!TaskWait {
        timezone: "Europe Berlin".into(),
        ..wait.clone()
    }
    .is_valid());
    assert!(!TaskWait {
        reason: " ".into(),
        ..wait
    }
    .is_valid());
    // A time is task.wait; a task outcome names exactly one other task.
    let time = DependencyRecord {
        dependency_kind: DependencyKind::ScheduledTime,
        upstream_task_id: None,
        ..record.clone()
    };
    assert!(!time.is_valid());
    assert!(!DependencyRecord {
        upstream_task_id: None,
        ..record.clone()
    }
    .is_valid());
    assert!(!DependencyRecord {
        upstream_task_id: Some(task),
        ..record.clone()
    }
    .is_valid());
    let fact = DependencyRecord {
        dependency_kind: DependencyKind::Fact,
        upstream_task_id: None,
        ..record
    };
    assert!(fact.is_valid());
    assert!(!DependencySatisfy {
        evidence: vec![],
        ..satisfy.clone()
    }
    .is_valid());
    // Evidence beyond 16 KiB in total is an invalid command, never a 503.
    let big = Evidence {
        kind: EvidenceKind::Artifact,
        reference: "r".repeat(LEDGER_LINE_MAX),
        sha256: None,
        validation: "v".repeat(LEDGER_LINE_MAX),
    };
    assert!(!DependencySatisfy {
        evidence: vec![big; LEDGER_EVIDENCE_MAX],
        ..satisfy
    }
    .is_valid());
    assert!(LedgerSystemLimits::DEFAULT.is_valid() && !LedgerSystemLimits::DEFAULT.disabled());
    let off = LedgerSystemLimits {
        max_hops: 0,
        ..LedgerSystemLimits::DEFAULT
    };
    assert!(off.is_valid() && off.disabled());
    assert!(!LedgerSystemLimits {
        per_day: 49,
        ..LedgerSystemLimits::DEFAULT
    }
    .is_valid());
    for state in SystemDeferral::ALL {
        assert_eq!(SystemDeferral::parse(state.as_str()), Some(*state));
    }
}
