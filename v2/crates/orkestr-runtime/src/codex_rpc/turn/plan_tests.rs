use super::*;
use serde_json::json;

fn snapshot(turn: &str, thread: &str) -> String {
    json!({"method":"turn/plan/updated","params":{"threadId":thread,"turnId":turn,
        "items":[{"text":"Read sample","status":"pending"}]}})
    .to_string()
}

#[test]
fn plan_cannot_establish_activity_and_old_or_foreign_turns_are_discarded() {
    let mut stream = TurnStream::new("thread-owned", 1).unwrap();
    stream.receive(&snapshot("turn-1", "thread-owned")).unwrap();
    assert!(stream.take_plan().is_none());
    stream
        .receive(r#"{"id":1,"result":{"turn":{"id":"turn-1","status":"inProgress"}}}"#)
        .unwrap();
    stream
        .receive(&snapshot("turn-1", "thread-foreign"))
        .unwrap();
    assert!(stream.take_plan().is_none());
    stream.receive(&snapshot("turn-1", "thread-owned")).unwrap();
    assert_eq!(stream.take_plan().unwrap()[0].text, "Read sample");
    assert!(stream.next_event().is_none());
    assert!(!stream.activity);
    assert!(stream.take_model_observation().is_none());
    stream.receive(r#"{"method":"turn/completed","params":{"threadId":"thread-owned","turn":{"id":"turn-1","status":"failed","error":{"class":"capacity"},"sideEffects":false}}}"#).unwrap();
    let mut fallback = stream.fallback_retry(2, false).unwrap();
    fallback
        .receive(r#"{"id":2,"result":{"turn":{"id":"turn-2","status":"inProgress"}}}"#)
        .unwrap();
    fallback
        .receive(&snapshot("turn-1", "thread-owned"))
        .unwrap();
    assert!(fallback.take_plan().is_none());
    fallback
        .receive(&snapshot("turn-2", "thread-owned"))
        .unwrap();
    assert!(fallback.take_plan().is_some());
}
