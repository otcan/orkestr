use super::*;
use serde_json::json;

#[test]
fn plan_metadata_is_typed_and_does_not_report_claude_answer_evidence() {
    let native = "11111111-1111-4111-8111-111111111111";
    let mut rpc = ClaudeRpc::new(native, "request").unwrap();
    rpc.receive(
        "request",
        &json!({"type":"system","subtype":"init","session_id":native}).to_string(),
    )
    .unwrap();

    let mut frame = json!({"type":"assistant","session_id":native,
        "message":{"role":"assistant","model":"synthetic-model","content":[]},
        "plan":[{"text":"Read sample","status":"pending"}]});
    assert_eq!(rpc.receive("request", &frame.to_string()), Ok(None));
    assert_eq!(rpc.take_plan().unwrap()[0].text, "Read sample");
    assert!(rpc.take_model_observation().is_none());
    assert!(!rpc.terminal_result_seen());

    frame["message"]["content"] = json!([{"type":"text","text":"Synthetic answer"}]);
    frame["plan"] = json!(vec![json!({"text":"x","status":"pending"}); 200]);
    assert_eq!(
        rpc.receive("request", &frame.to_string()),
        Ok(Some(ClaudeObservation::Progress))
    );
    assert!(rpc.take_plan().is_none());
    assert_eq!(
        rpc.take_model_observation().unwrap().model,
        "synthetic-model"
    );
}
