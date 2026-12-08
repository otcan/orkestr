//! Task detail wording of waits, dependencies and automatic continuations
//! (ORK-896): who unblocked what, why and when.
use orkestr_v2_contracts::ledger::{LedgerDependency, LedgerSystemContinuation};
use orkestr_v2_ui::ledger_waits::*;
use serde_json::json;

const T1: &str = "11111111-1111-4111-8111-111111111111";
const D1: &str = "dddddddd-dddd-4ddd-8ddd-dddddddddddd";
const K1: &str = "eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee";
const RUN: &str = "abcdef01-2345-4678-8abc-def012345678";
/// 2026-12-10 08:00 UTC.
const AT: i64 = 1_796_889_600_000;

fn dependency(extra: serde_json::Value) -> LedgerDependency {
    let mut v = json!({
        "id": D1, "task_id": T1, "dependency_key": "price", "kind": "fact",
        "description": "The buyer's price is known", "state": "waiting",
        "created_ms": 1, "updated_ms": 2
    });
    for (k, val) in extra.as_object().expect("object") {
        v[k] = val.clone();
    }
    serde_json::from_value(v).expect("dependency")
}

fn continuation(extra: serde_json::Value) -> LedgerSystemContinuation {
    let mut v = json!({
        "id": K1, "task_id": T1, "cause": "dependency_satisfied", "dependency_id": D1,
        "hop": 1, "due_ms": AT, "state": "scheduled", "created_by": "agent",
        "created_ms": 1, "updated_ms": 2
    });
    for (k, val) in extra.as_object().expect("object") {
        v[k] = val.clone();
    }
    serde_json::from_value(v).expect("continuation")
}

#[test]
fn utc_labels_are_exact() {
    assert_eq!(utc_label(AT), "2026-12-10 08:00 UTC");
    assert_eq!(utc_label(0), "1970-01-01 00:00 UTC");
    assert_eq!(utc_label(951_782_400_000), "2000-02-29 00:00 UTC");
}

#[test]
fn dependencies_say_what_is_awaited_and_who_met_it_why() {
    assert_eq!(
        dependency_line(&dependency(json!({}))),
        "Waits for price: The buyer's price is known"
    );
    let wait = dependency(
        json!({"kind": "scheduled_time", "until_ms": AT, "timezone": "Europe/Berlin",
        "description": "The buyer answers on Fridays"}),
    );
    assert_eq!(
        dependency_line(&wait),
        "Waits until 2026-12-10 08:00 UTC (Europe/Berlin): The buyer answers on Fridays"
    );
    let met = dependency(
        json!({"state": "satisfied", "satisfied_by": "agent", "satisfied_run_id": RUN,
        "satisfied_system_id": K1, "satisfied_reason": "Published today", "satisfied_ms": AT,
        "evidence": [{"kind": "link", "reference": "https://example.org/p", "validation": "read"}]}),
    );
    assert_eq!(
        dependency_line(&met),
        "price met by this conversation's agent (run abcdef01), in an automatic continuation: Published today (1 evidence)"
    );
}

#[test]
fn automatic_continuations_name_cause_hop_and_outcome() {
    assert_eq!(
        system_line(&continuation(json!({}))),
        "Automatic continuation (dependency met, hop 1 of 3): due 2026-12-10 08:00 UTC"
    );
    let held = continuation(
        json!({"cause": "wait_elapsed", "hop": 0, "deferral": "hourly_limit",
        "retry_ms": AT + 3_600_000}),
    );
    assert_eq!(
        system_line(&held),
        "Automatic continuation (wait reached, hop 0 of 3): held (hourly limit reached), retried 2026-12-10 09:00 UTC"
    );
    let stopped = continuation(json!({"state": "cancelled", "closed": "owner_stop"}));
    assert!(system_line(&stopped).ends_with("cancelled by your Stop"));
    let started = continuation(json!({"state": "admitted", "message_id": RUN, "admitted_ms": AT}));
    assert!(system_line(&started).ends_with("started as a system turn 2026-12-10 08:00 UTC"));
}
