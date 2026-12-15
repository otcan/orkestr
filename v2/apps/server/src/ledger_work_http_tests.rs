use super::*;

#[tokio::test]
async fn work_contract_http_reads_and_commits_through_the_agent_grant() {
    let case = fixture::running(false).await;
    let read = case.path("/ledger/work");
    let write = case.path("/ledger/commands");
    let grant = grant_header(&case).await;
    assert_eq!(send(&case.state, "GET", &read, &[], "").await.0, 401);
    assert_eq!(send(&case.state, "GET", &read, &[&grant], "").await.0, 409);
    enroll(&case).await;
    let (status, work) = send(&case.state, "GET", &read, &[&grant], "").await;
    assert_eq!(status, 200, "{work}");
    assert_eq!(work["state"], "available");
    let body = json!({"command_id": "record-brief", "command": {
        "kind": "work.commit", "source_run_id": work["run_id"],
        "expected_work_revision": work["work_revision"],
        "changes": [{"kind": "brief", "approach": "Check the sample data."}]
    }})
    .to_string();
    assert_eq!(
        owner_post(&case, "/api/v2/ledger/commands", &body).await.0,
        401
    );
    let (status, receipt) = send(&case.state, "POST", &write, &[&grant], &body).await;
    assert_eq!(status, 201, "{receipt}");
    assert_eq!(receipt["kind"], "work.commit");
    assert_eq!(
        send(&case.state, "POST", &write, &[&grant], &body).await.0,
        200
    );
    let (_, readback) = send(&case.state, "GET", &read, &[&grant], "").await;
    assert_eq!(readback["brief"]["approach"], "Check the sample data.");
}
