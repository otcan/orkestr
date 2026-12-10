//! Decode only the closed snapshot projected by the owned provider broker.
use orkestr_v2_contracts::ledger::{
    LedgerAgentPlanItem, AGENT_PLAN_MAX_BYTES, AGENT_PLAN_MAX_ITEMS,
};
use serde_json::Value;

pub(crate) fn decode(value: Value) -> Option<Vec<LedgerAgentPlanItem>> {
    let array = value.as_array()?;
    if array.len() > AGENT_PLAN_MAX_ITEMS
        || serde_json::to_vec(&value).ok()?.len() > AGENT_PLAN_MAX_BYTES
    {
        return None;
    }
    let items = serde_json::from_value::<Vec<LedgerAgentPlanItem>>(value).ok()?;
    items
        .iter()
        .all(LedgerAgentPlanItem::is_bounded)
        .then_some(items)
}

#[cfg(test)]
mod tests {
    use super::*;
    use orkestr_v2_contracts::ledger::LedgerAgentPlanStatus;
    use serde_json::json;

    #[test]
    fn snapshot_bounds_apply_to_the_entire_list_and_count_utf8_and_json_bytes() {
        let item = |text| json!({"text": text, "status": "in_progress"});
        let limit = item("é".repeat(128));
        let valid = decode(json!([limit.clone()])).unwrap();
        assert_eq!(
            valid[0].text.len(),
            AGENT_PLAN_MAX_BYTES / AGENT_PLAN_MAX_ITEMS
        );
        assert_eq!(valid[0].status, LedgerAgentPlanStatus::InProgress);
        assert!(decode(json!(vec![item("x".into()); 32])).is_some());
        for invalid in [
            json!(vec![item("x".into()); 33]),
            json!([item("é".repeat(129))]),
            json!([limit, item("a\u{85}b".into())]),
            json!(vec![item("\"".repeat(256)); 16]),
            json!([{"text": "x", "status": "inProgress"}]),
            json!([{"text": "x", "status": "pending", "extra": true}]),
            json!([null]),
            json!({}),
        ] {
            assert!(decode(invalid).is_none());
        }
        assert!(decode(json!([])).unwrap().is_empty());
    }
}
