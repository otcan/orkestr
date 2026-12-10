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
    let mut items = serde_json::from_value::<Vec<LedgerAgentPlanItem>>(value).ok()?;
    items
        .iter_mut()
        .all(LedgerAgentPlanItem::clean_label)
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
            json!([limit, item(" \u{85}\u{202e}".into())]),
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

    #[test]
    fn plan_decoder_strips_control_characters_and_refuses_unredacted_credentials() {
        let item = |text| json!({"text": text, "status": "pending"});
        let label = "a\u{85}\u{2028}\u{2029}\u{202a}\u{202b}\u{202c}\u{202d}\u{202e}\u{2066}\u{2067}\u{2068}\u{2069}b";
        assert_eq!(
            decode(json!([item(label.to_owned())])).unwrap()[0].text,
            "ab"
        );
        for credential in [
            format!("Bearer\t{}", "example".repeat(4)),
            format!("sk-{}\u{202e}{}", "a".repeat(10), "a".repeat(10)),
            format!("ghp_{}", "a".repeat(36)),
            format!("github_pat_{}", "a".repeat(60)),
            format!("AKIA{}", "0".repeat(16)),
            format!("GOCSPX-{}", "a".repeat(10)),
            format!("AIza{}", "a".repeat(30)),
            format!("xoxb-{}", "a".repeat(12)),
            format!("ya29.{}", "a".repeat(20)),
            "secret://synthetic".into(),
            ["-----BEGIN RSA", "PRIVATE KEY-----"].join(" "),
        ] {
            assert!(decode(json!([item(format!("Check {credential}"))])).is_none());
        }
        assert!(decode(json!([item("Check [redacted]".into())])).is_some());
    }
}
