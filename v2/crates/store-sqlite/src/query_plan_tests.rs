use sqlx::Row;

pub(crate) async fn assert_indexed(sql: &str, binds: usize, searches: &[&str]) {
    let case = crate::conversation_resources::tests_settings::Case::new().await;
    let text = format!("EXPLAIN QUERY PLAN {sql}");
    let mut query = sqlx::query(&text);
    for _ in 0..binds {
        query = query.bind("synthetic");
    }
    let plan: Vec<String> = query
        .fetch_all(&case.store.pool)
        .await
        .unwrap()
        .iter()
        .map(|row| row.get("detail"))
        .collect();
    assert!(
        plan.iter()
            .all(|step| !step.starts_with("SCAN ") || step == "SCAN CONSTANT ROW"),
        "unexpected scan: {plan:?}"
    );
    for search in searches {
        assert!(
            plan.iter().any(|step| step.contains(search)),
            "expected {search}: {plan:?}"
        );
    }
    case.finish().await;
}

pub(crate) const HOLD_LOOKUPS: &[&str] = &[
    "sqlite_autoindex_production_held_inputs_1 (event_id=?)",
    "sqlite_autoindex_owner_input_retirements_3 (event_id=?)",
    "sqlite_autoindex_dormant_timer_inputs_3 (event_id=?)",
    "sqlite_autoindex_dormant_timer_claims_1 (claim_id=?)",
];
