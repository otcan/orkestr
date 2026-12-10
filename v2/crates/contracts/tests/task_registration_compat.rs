use orkestr_v2_contracts::{
    ledger::{LedgerReceipt, OwnerTaskStatus},
    task_center::TaskRow,
};

#[test]
fn task_row_reads_pre_registration_json() {
    let row: TaskRow = serde_json::from_str(
        r#"{
          "conversation":{"id":"73a38804-0d1b-409d-ad8f-211ae1e3681e","title":"Sample"},
          "task_id":"6e91db4f-591f-4eaf-89db-e0c788553593",
          "task_number":4,"state":"waiting","request_ids":[],"revision":3,
          "current_task":"Check the sample"
        }"#,
    )
    .unwrap();
    assert_eq!(row.task_number, 4);
    assert_eq!(row.current_task.as_deref(), Some("Check the sample"));
    assert_eq!(row.owner_status, OwnerTaskStatus::Planned);
    assert!(row.t_ref.is_empty() && row.linked_message_ids.is_empty());
    assert!(!row.linked_messages_truncated);
    assert!(row.goal_id.is_none() && row.due_ms.is_none());
}

#[test]
fn ledger_receipt_reads_pre_registration_json() {
    let fixture = r#"{
      "command_id":"create-fixture","kind":"task.create","applied":true,"duplicate":false,
      "event_sequence":9,"task":{"id":"6e91db4f-591f-4eaf-89db-e0c788553593",
      "short_ref":"T-4","revision":1,"lifecycle":"active","control":"enabled"}
    }"#;
    let receipt: LedgerReceipt = serde_json::from_str(fixture).unwrap();
    assert!(receipt.registration_confirmation.is_none());
    assert_eq!(receipt.task.as_ref().unwrap().short_ref, "T-4");
    assert_eq!(
        serde_json::to_value(receipt).unwrap(),
        serde_json::from_str::<serde_json::Value>(fixture).unwrap(),
    );
}
