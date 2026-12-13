use super::*;

const CONTROL: &str = "/api/v2/desktops/demo/control";

async fn watch(c: &Case, action: Option<(&str, &Value)>) -> (u16, Value) {
    let h = browser(c);
    let auth: Vec<_> = h.iter().map(String::as_str).collect();
    let (method, body) = action.map_or(("GET", String::new()), |(op, state)| {
        (
            "POST",
            json!({"action":op,"version":state["version"]}).to_string(),
        )
    });
    send(&c.state, method, CONTROL, &auth, &body).await
}

async fn link(c: &Case) -> Value {
    let h = browser(c);
    let auth: Vec<_> = h.iter().map(String::as_str).collect();
    let (status, value) = send(&c.state, "POST", "/api/v2/desktops/demo/link", &auth, "{}").await;
    assert_eq!(status, 200, "{value}");
    value
}

#[tokio::test]
async fn watching_follows_either_chat_and_refresh_never_takes_anothers_desk() {
    let (c, v1, a, b) = setup(FakeV1 {
        desks: vec!["demo"],
        ..Default::default()
    })
    .await;
    for (chat, other) in [(&a, &b), (&b, &a)] {
        assert_eq!(step(&c, chat, "demo").await.0, 201);
        let opened = link(&c).await;
        let (_, status) = look(&c, chat, "/desktops/demo/reservation").await;
        assert_eq!(status["reservation"]["mine"], true);
        assert_eq!(
            status["reservation"]["reserved_until_ms"],
            opened["viewer_until_ms"]
        );
        let body = json!({"since_ms":status["reservation"]["since_ms"]}).to_string();
        let refresh = chat.path("/desktops/demo/watch-refresh");
        let before = v1_acquires(&v1, "demo");
        for _ in 0..2 {
            let (code, refreshed) =
                send(&c.state, "POST", &refresh, &[&chat.header()], &body).await;
            assert_eq!(code, 200, "{refreshed}");
            assert_eq!(refreshed["reservation"], status["reservation"]);
        }
        assert_eq!(
            send(&c.state, "POST", &refresh, &[&other.header()], &body)
                .await
                .0,
            401
        );
        assert_eq!(
            send(
                &c.state,
                "POST",
                &other.path("/desktops/demo/watch-refresh"),
                &[&other.header()],
                &body
            )
            .await
            .0,
            409
        );
        assert_eq!(step(&c, other, "demo").await.0, 409);
        assert_eq!(v1_acquires(&v1, "demo"), before);
        assert_eq!(step(&c, chat, "demo").await.0, 201);
        assert_eq!(
            reservation(&c, chat, "demo", json!({"op":"unreserve"}))
                .await
                .0,
            200
        );
        assert_eq!(
            send(&c.state, "POST", &refresh, &[&chat.header()], &body)
                .await
                .0,
            409
        );
        assert_eq!(
            send(
                &c.state,
                "DELETE",
                "/api/v2/desktops/demo/viewing",
                &[&c.auth()],
                ""
            )
            .await
            .0,
            200
        );
    }
    c.finish().await;
}

#[tokio::test]
async fn take_drains_one_step_and_return_only_restores_original_chat() {
    let (c, v1, a, b) = setup(FakeV1 {
        desks: vec!["demo"],
        ..Default::default()
    })
    .await;
    let (status, acquired) = send(
        &c.state,
        "POST",
        &a.path("/desktops/demo/acquire"),
        &[&a.header()],
        ACQUIRE,
    )
    .await;
    assert_eq!(status, 201);
    let lease = v1.lock().unwrap().leases["demo"].clone();
    assert_eq!(
        send(
            &c.state,
            "POST",
            &b.path("/desktops/demo/open"),
            &[&c.auth()],
            "{}"
        )
        .await
        .0,
        409
    );
    let (status, opened) = send(
        &c.state,
        "POST",
        &a.path("/desktops/demo/open"),
        &[&c.auth()],
        "{}",
    )
    .await;
    assert_eq!(status, 200, "{opened}");
    assert_eq!(opened["viewer_recorded"], true);
    assert!(opened.get("fencing_token").is_none());
    assert_eq!(v1.lock().unwrap().leases["demo"], lease);
    let (_, current) = watch(&c, None).await;
    assert_eq!(current["step_active"], true);
    let body = json!({"action":"take","version":current["version"]}).to_string();
    for headers in [vec![a.header()], vec![c.auth()], browser(&c)[..2].to_vec()] {
        let h: Vec<_> = headers.iter().map(String::as_str).collect();
        assert!(matches!(
            send(&c.state, "POST", CONTROL, &h, &body).await.0,
            401 | 403
        ));
    }
    let (status, pending) = watch(&c, Some(("take", &current))).await;
    assert_eq!(status, 200, "{pending}");
    assert_eq!(pending["safe_to_control"], false);
    assert_eq!(watch(&c, Some(("return", &pending))).await.0, 409);
    let renew =
        json!({"fencing_token":acquired["fencing_token"],"extend_ttl_ms":300000}).to_string();
    let (code, refused) = send(
        &c.state,
        "POST",
        &a.path("/desktops/demo/heartbeat"),
        &[&a.header()],
        &renew,
    )
    .await;
    assert_eq!(code, 409);
    assert_eq!(refused["code"], "desktop_owner_control");
    let release =
        json!({"fencing_token":acquired["fencing_token"],"reason":"complete"}).to_string();
    assert_eq!(
        send(
            &c.state,
            "POST",
            &a.path("/desktops/demo/release"),
            &[&a.header()],
            &release
        )
        .await
        .0,
        200
    );
    let (_, paused) = watch(&c, None).await;
    assert_eq!(paused["safe_to_control"], true, "{paused}");
    assert_eq!(paused["mode"], "owner");
    assert_eq!(watch(&c, Some(("take", &current))).await.0, 409);
    for op in ["reserve", "unreserve", "handback", "handoff"] {
        assert_eq!(reservation(&c, &a, "demo", json!({"op":op})).await.0, 409);
    }
    for chat in [&a, &b] {
        assert_eq!(step(&c, chat, "demo").await.0, 409);
    }
    assert_eq!(
        send(
            &c.state,
            "DELETE",
            "/api/v2/desktops/demo/reservation",
            &[&c.auth()],
            ""
        )
        .await
        .0,
        409
    );
    assert_eq!(v1_acquires(&v1, "demo"), 1);
    let (_, view) = look(&c, &a, "/desktops/demo/reservation").await;
    let paused_since = view["reservation"]["since_ms"].as_i64().unwrap();
    let (status, back) = watch(&c, Some(("return", &paused))).await;
    assert_eq!(status, 200, "{back}");
    assert_eq!(back["mode"], "task");
    assert_eq!(v1_acquires(&v1, "demo"), 1);
    assert_eq!(step(&c, &b, "demo").await.0, 409);
    for (since, status) in [(paused_since - 1, 409), (paused_since, 201)] {
        let body = json!({"ttl_ms":300000,"resume_since_ms":since}).to_string();
        let (code, _) = send(
            &c.state,
            "POST",
            &a.path("/desktops/demo/acquire"),
            &[&a.header()],
            &body,
        )
        .await;
        assert_eq!(code, status);
    }
    assert_eq!(v1_acquires(&v1, "demo"), 2);
    c.finish().await;
}

#[tokio::test]
async fn stop_survives_disconnect_revocation_and_stale_return() {
    let (c, _, a, b) = setup(FakeV1 {
        desks: vec!["demo"],
        ..Default::default()
    })
    .await;
    assert_eq!(step(&c, &a, "demo").await.0, 201);
    link(&c).await;
    let (_, active) = watch(&c, None).await;
    let (_, held) = watch(&c, Some(("take", &active))).await;
    assert_eq!(
        send(
            &c.state,
            "DELETE",
            "/api/v2/desktops/demo/viewing",
            &[&c.auth()],
            ""
        )
        .await
        .0,
        200
    );
    assert_eq!(step(&c, &a, "demo").await.0, 409);
    let path = a.path("/desktop-binding/grant");
    assert_eq!(
        send(&c.state, "DELETE", &path, &[&c.auth()], "").await.0,
        200
    );
    assert_eq!(watch(&c, Some(("return", &held))).await.0, 409);
    let (_, stale) = watch(&c, None).await;
    assert_eq!(stale["can_return"], false);
    let (_, stopped) = watch(&c, Some(("stop", &stale))).await;
    assert_eq!(stopped["mode"], "stopped");
    assert_eq!(watch(&c, Some(("return", &stopped))).await.0, 409);
    assert_eq!(step(&c, &b, "demo").await.0, 409);
    assert_eq!(watch(&c, Some(("release", &stopped))).await.0, 200);
    assert_eq!(step(&c, &b, "demo").await.0, 201);
    c.finish().await;
}
