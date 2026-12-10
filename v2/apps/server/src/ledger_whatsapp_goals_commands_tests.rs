use super::*;

#[tokio::test]
async fn whatsapp_goals_commands_resolve_current_positions_and_freeze_receipts() {
    let case = fixture::running(false).await;
    enroll(&case).await;
    let (_, _, session) = adapter(&case, &case.cookie).await;
    let (add_body, a) = write(
        &case,
        &session,
        "add-a",
        json!({
            "kind":"add","title":"Alpha","done_when":"First result public"
        }),
    )
    .await;
    let (_, b) = write(
        &case,
        &session,
        "add-b",
        json!({
            "kind":"add","title":"Beta","done_when":"Second result public"
        }),
    )
    .await;
    let (_, c) = write(
        &case,
        &session,
        "add-c",
        json!({
            "kind":"add","title":"Gamma","done_when":"Third result public"
        }),
    )
    .await;
    let (aid, bid, cid) = (&a["goal"]["id"], &b["goal"]["id"], &c["goal"]["id"]);

    let source = input(
        &case,
        &case.path("/messages"),
        &session,
        "owner",
        "/goal edit 1",
    )
    .await;
    let (_, main) = write(
        &case,
        &session,
        "main",
        json!({"kind":"make_main","goal_n":3}),
    )
    .await;
    assert_eq!(main["goal"]["id"], *cid);
    assert_eq!(main["goal"]["n"], 1);
    let changes = json!({"kind":"edit","goal_n":1,"title":"Updated Gamma","done_when":"Third result verified"});
    let edit = command("edit", &source, changes.clone());
    let (status, original) = post(&case, &session, &edit).await;
    assert_eq!(status, 201, "{original}");
    assert_eq!(original["goal"]["id"], *cid);
    assert_eq!(original["goal"]["title"], "Updated Gamma");
    let (_, paused) = write(
        &case,
        &session,
        "pause",
        json!({"kind":"pause","goal_id":bid}),
    )
    .await;
    assert_eq!(paused["goal"]["id"], *bid);
    let (_, done) = write(&case, &session, "done", json!({"kind":"done","goal_n":2})).await;
    assert_eq!(done["goal"]["id"], *aid);

    let (_, reordered) = write(
        &case,
        &session,
        "reorder",
        json!({"kind":"reorder","order":[3, aid, 1]}),
    )
    .await;
    let order = reordered["order"].as_array().unwrap();
    assert_eq!(reordered["kind"], "goal.reordered");
    assert_eq!(
        order.iter().map(|g| &g["id"]).collect::<Vec<_>>(),
        vec![bid, aid, cid]
    );
    assert_eq!(
        order
            .iter()
            .map(|g| g["n"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        vec![1, 2, 3]
    );

    let readback = read(&case, &session).await;
    assert_eq!(readback["goals_enabled"], false);
    assert_eq!(readback["goals"][0]["status"], "paused");
    assert_eq!(readback["goals"][1]["status"], "done");
    assert_eq!(readback["goals"][2]["status"], "active");
    assert_eq!(readback["goals"][2]["done_when"], "Third result verified");
    assert_eq!(readback["goals"][2]["owner_set"], true);
    assert!(readback["goals"][2]["updated_ms"].as_i64().unwrap() > 0);
    assert_eq!(
        readback["footer"]["main_goal"],
        json!({"n":1,"title":"Beta","progress_text":null})
    );
    assert_eq!(readback["footer"]["extra_goals"], 2);

    for payload in [&edit, &command("edit-redelivered", &source, changes)] {
        let (status, replay) = post(&case, &session, payload).await;
        assert_eq!(status, 200, "{replay}");
        assert_eq!(replay["duplicate"], true);
        assert_eq!(replay["command_id"], "edit");
        assert_eq!(replay["goal"], original["goal"]);
    }
    assert_eq!(post(&case, &session, &add_body).await.1["goal"], a["goal"]);
    assert_error(
        post(
            &case,
            &session,
            &command("edit", &source, json!({"kind":"pause","goal_n":1})),
        )
        .await,
        409,
        "ledger_command_conflict",
    );
    assert_error(
        post(
            &case,
            &session,
            &command("another", &source, json!({"kind":"pause","goal_n":1})),
        )
        .await,
        409,
        "ledger_source_conflict",
    );

    let new_source = input(
        &case,
        &case.path("/messages"),
        &session,
        "owner",
        "/goal unsupported",
    )
    .await;
    for (number, code) in [
        (0, "ledger_goal_number_unknown"),
        (4, "ledger_goal_number_unknown"),
    ] {
        assert_error(
            post(
                &case,
                &session,
                &command(
                    "refused",
                    &new_source,
                    json!({"kind":"pause","goal_n":number}),
                ),
            )
            .await,
            409,
            code,
        );
    }
    for order in [json!([1, 2]), json!([1, 1, 2])] {
        assert_error(
            post(
                &case,
                &session,
                &command(
                    "refused",
                    &new_source,
                    json!({"kind":"reorder","order":order}),
                ),
            )
            .await,
            409,
            "ledger_goal_order_invalid",
        );
    }
    assert_error(
        post(
            &case,
            &session,
            &command(
                "refused",
                &new_source,
                json!({"kind":"make_main","goal_id":Uuid::new_v4()}),
            ),
        )
        .await,
        404,
        "ledger_not_found",
    );
    assert_error(
        post(
            &case,
            &session,
            &command(
                "refused",
                &new_source,
                json!({"kind":"edit","goal_n":1,"title":"é".repeat(101)}),
            ),
        )
        .await,
        400,
        "ledger_invalid",
    );
    assert_eq!(read(&case, &session).await, readback);

    let (status, unchanged) = post(
        &case,
        &session,
        &command(
            "refused",
            &new_source,
            json!({"kind":"reorder","order":[1,2,3]}),
        ),
    )
    .await;
    assert_eq!((status, &unchanged["applied"]), (201, &json!(false)));
    assert_eq!(read(&case, &session).await, readback);

    let [cookie, ..] = browser(&case);
    let history = format!(
        "/api/v2/task-center/goals/{}/history",
        cid.as_str().unwrap()
    );
    let (status, events) = send(&case.state, "GET", &history, &[&cookie], "").await;
    assert_eq!(status, 200, "{events}");
    assert_eq!(events["events"][0]["event"], "goal.reordered");
    assert_eq!(events["events"][1]["event"], "goal.set");
    for event in events["events"].as_array().unwrap() {
        assert_eq!(event["channel"], "whatsapp");
        assert_eq!(event["actor"], "owner");
    }
    case.finish().await;
}
