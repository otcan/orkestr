use super::*;
use crate::production_runtime::ledger_fixture::LedgerCase;

const TOKEN: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn event(id: &str, severity: Severity) -> AlertEvent {
    AlertEvent {
        source: "synthetic:dev".into(),
        name: "capacity".into(),
        event_id: id.into(),
        severity,
        action_item: true,
        title: "<b>Capacity</b>".into(),
        case_id: Some("#C-123".into()),
        what: None,
        impact: None,
        action: None,
        link: Some("https://example.invalid/alerts".into()),
        occurred_at: None,
        first_seen: None,
    }
}

async fn issue(case: &LedgerCase) -> String {
    case.store()
        .create_alerts_service_credential(case.browser(), "synthetic-hash", "alerts", TOKEN)
        .await
        .unwrap()
        .unwrap()
}

async fn write(case: &LedgerCase, events: &[AlertEvent]) -> usize {
    case.store()
        .write_operator_alerts(TOKEN, events)
        .await
        .unwrap()
}

async fn read(case: &LedgerCase) -> AlertSnapshot {
    case.store().operator_alerts(case.browser()).await.unwrap()
}

#[tokio::test]
async fn operator_alerts_upsert_deduplicates_and_follows_incident_state() {
    let case = LedgerCase::new().await;
    issue(&case).await;
    let now = crate::conversation_resources::now_ms();
    let first = AlertEvent {
        occurred_at: Some(now - 1000),
        ..event("1", Severity::Warn)
    };
    assert_eq!(write(&case, std::slice::from_ref(&first)).await, 1);
    let id = read(&case).await.alerts[0].id.clone();
    assert_eq!(write(&case, &[first]).await, 0);
    write(
        &case,
        &[event("2", Severity::Crit), event("3", Severity::Warn)],
    )
    .await;
    let alert = &read(&case).await.alerts[0];
    assert_eq!((alert.count, alert.severity), (3, Severity::Crit));
    assert_eq!(alert.title, "<b>Capacity</b>");
    assert_eq!(alert.first_seen, now - 1000);
    assert!(alert.last_seen >= now);
    write(&case, &[event("4", Severity::Ok)]).await;
    let snapshot = read(&case).await;
    assert_eq!(snapshot.totals.firing_action, 0);
    assert!(snapshot.alerts[0].resolved_at.is_some());
    assert!(
        !snapshot.alerts[0].action_item,
        "Core clears the action flag on ok"
    );
    let old = AlertEvent {
        occurred_at: Some(now - 2000),
        ..event("5", Severity::Crit)
    };
    write(&case, &[old]).await;
    assert_eq!(read(&case).await.alerts[0].state, AlertState::Resolved);
    write(&case, &[event("6", Severity::Warn)]).await;
    let snapshot = read(&case).await;
    let alert = &snapshot.alerts[0];
    assert_eq!(alert.id, id);
    assert_eq!(alert.first_seen, now - 2000);
    assert_eq!(
        (alert.count, alert.severity, alert.state, alert.resolved_at),
        (6, Severity::Warn, AlertState::Firing, None)
    );
    assert_eq!(snapshot.totals.firing_action, 1);
    case.finish().await;
}

#[tokio::test]
async fn operator_alerts_prunes_and_keeps_exact_totals_and_old_receipts() {
    let case = LedgerCase::new().await;
    issue(&case).await;
    let old = AlertEvent {
        occurred_at: Some(crate::conversation_resources::now_ms() - RETENTION_MS - 1000),
        ..event("expired", Severity::Ok)
    };
    write(&case, std::slice::from_ref(&old)).await;
    assert!(read(&case).await.alerts.is_empty());
    assert_eq!(write(&case, &[old]).await, 0);
    let info = AlertEvent {
        name: "notice".into(),
        ..event("notice", Severity::Info)
    };
    write(&case, &[info]).await;
    let owner = case.owner().to_string();
    sqlx::query(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<2000)
         INSERT INTO operator_alerts (id,owner_id,source,name,severity,state,action_item,title,
                                      first_seen,last_seen,count,resolved_at,updated_ms)
         SELECT 'id' || i, ?, 'synthetic', cast(i as text), 'ok', 'resolved',1,'test',
                1,i,1,?,1 FROM n",
    )
    .bind(owner)
    .bind(crate::conversation_resources::now_ms())
    .execute(&case.store().pool)
    .await
    .unwrap();
    write(&case, &[event("new", Severity::Warn)]).await;
    let snapshot = read(&case).await;
    assert_eq!(snapshot.alerts.len(), LIST_MAX);
    assert!(snapshot.truncated);
    assert_eq!(snapshot.totals.firing_action, 1);
    assert_eq!(snapshot.totals.firing, 2);
    assert_eq!(snapshot.totals.resolved, 1998);
    assert_eq!(snapshot.alerts[0].name, "capacity");
    assert_eq!(snapshot.alerts[2].name, "2000");
    case.finish().await;
}

#[tokio::test]
async fn operator_alerts_caps_validation_and_rate_are_atomic() {
    let case = LedgerCase::new().await;
    issue(&case).await;
    let valid = event("valid", Severity::Warn);
    for invalid in [
        AlertEvent {
            title: "é".repeat(129),
            ..valid.clone()
        },
        AlertEvent {
            impact: Some("two\nlines".into()),
            ..valid.clone()
        },
        AlertEvent {
            source: "s".repeat(129),
            ..valid.clone()
        },
        AlertEvent {
            link: Some("javascript:alert(1)".into()),
            ..valid.clone()
        },
        AlertEvent {
            link: Some("https://".into()),
            ..valid.clone()
        },
        AlertEvent {
            link: Some(format!("https://example.invalid/{}", "a".repeat(1024))),
            ..valid.clone()
        },
        AlertEvent {
            case_id: Some("anything".into()),
            ..valid.clone()
        },
    ] {
        assert!(matches!(
            case.store()
                .write_operator_alerts(TOKEN, &[valid.clone(), invalid])
                .await,
            Err(WriteError::Store(StoreError::Invalid))
        ));
    }
    assert!(read(&case).await.alerts.is_empty());
    for block in 0..WRITE_LIMIT as usize / BATCH_MAX {
        let rows: Vec<_> = (0..BATCH_MAX)
            .map(|i| event(&format!("{block}-{i}"), Severity::Warn))
            .collect();
        assert_eq!(write(&case, &rows).await, BATCH_MAX);
    }
    assert!(matches!(
        case.store().write_operator_alerts(TOKEN, &[valid]).await,
        Err(WriteError::RateLimited)
    ));
    assert_eq!(write(&case, &[event("0-0", Severity::Warn)]).await, 0);
    assert_eq!(read(&case).await.alerts[0].count, WRITE_LIMIT as u64);
    case.finish().await;
}

#[tokio::test]
async fn operator_alerts_down_steps_preserve_coordinator_and_refuse_alert_use() {
    let case = LedgerCase::new().await;
    case.store()
        .create_scoped_service_credential(
            case.browser(),
            "synthetic-hash",
            "coordinator",
            "coordinator-test-secret",
            Some(case.home()),
        )
        .await
        .unwrap()
        .unwrap();
    let mut tx = case
        .store()
        .pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .unwrap();
    crate::test_template::downgrade_whatsapp_goals(&mut tx).await;
    crate::test_template::downgrade_read_indexes(&mut tx).await;
    rollback::downgrade(&mut tx).await;
    let (purpose, scope): (String, String) = sqlx::query_as(
        "SELECT purpose,conversation_scope FROM service_credentials WHERE label='coordinator'",
    )
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(purpose, "coordinator");
    assert_eq!(scope, case.home().to_string());
    tx.commit().await.unwrap();
    case.store().close().await;
    let reopened = Store::open(&case.database()).await.unwrap();
    let pins: Vec<(i64, String)> = sqlx::query_as(
        "SELECT version, lower(hex(checksum)) FROM _sqlx_migrations
         WHERE version BETWEEN 116 AND 117 ORDER BY version",
    )
    .fetch_all(&reopened.pool)
    .await
    .unwrap();
    assert_eq!(
        pins,
        [
            (
                116,
                concat!(
                    "14f64c657893d48cfe1059bedf88f52af5e6915a4cb39382c8",
                    "b78c662805c70142f1a8ec61d0a4e5ffe264cfbbccfd0d",
                )
                .into()
            ),
            (
                117,
                concat!(
                    "756f057651450677047adfb50e72c67f581fdc57eda8e6dec",
                    "19af94330b9e0e4a6792469fd47c7df4314db352018ae2f",
                )
                .into()
            ),
        ]
    );
    let id = reopened
        .create_alerts_service_credential(case.browser(), "synthetic-hash", "alerts", TOKEN)
        .await
        .unwrap()
        .unwrap();
    reopened
        .write_operator_alerts(TOKEN, &[event("1", Severity::Warn)])
        .await
        .unwrap();
    reopened
        .revoke_service_credential(case.browser(), &id)
        .await
        .unwrap();
    for check in [rollback::ROLLBACK_0117_CHECK, rollback::ROLLBACK_0116_CHECK] {
        let found: i64 = sqlx::query_scalar(check)
            .fetch_one(&reopened.pool)
            .await
            .unwrap();
        assert!(found > 0);
    }
    reopened.close().await;
    case.finish().await;
}

#[tokio::test]
async fn operator_alerts_owner_scope_and_expiry() {
    let case = LedgerCase::new().await;
    let id = issue(&case).await;
    write(&case, &[event("owner", Severity::Warn)]).await;
    let foreign = OwnerId(Uuid::new_v4());
    let mut conn = case.store().pool.acquire().await.unwrap();
    // The setup endpoint is a singleton. Exercise owner isolation independently.
    sqlx::raw_sql("PRAGMA ignore_check_constraints=ON")
        .execute(&mut *conn)
        .await
        .unwrap();
    sqlx::query("INSERT INTO owners(id,username,password_hash,singleton) VALUES(?,'synthetic-other-owner','synthetic-hash',2)")
        .bind(foreign.to_string()).execute(&mut *conn).await.unwrap();
    sqlx::raw_sql("PRAGMA ignore_check_constraints=OFF")
        .execute(&mut *conn)
        .await
        .unwrap();
    sqlx::query("UPDATE service_credentials SET expires_at=unixepoch()-1 WHERE id=?")
        .bind(id)
        .execute(&mut *conn)
        .await
        .unwrap();
    drop(conn);
    case.store()
        .save_session("browser:foreign", &foreign)
        .await
        .unwrap();
    let foreign_token = "b".repeat(64);
    case.store()
        .create_alerts_service_credential(
            "browser:foreign",
            "synthetic-hash",
            "other alerts",
            &foreign_token,
        )
        .await
        .unwrap()
        .unwrap();
    assert!(case
        .store()
        .operator_alerts("browser:foreign")
        .await
        .unwrap()
        .alerts
        .is_empty());
    assert!(matches!(
        case.store()
            .write_operator_alerts(TOKEN, &[event("expired", Severity::Warn)])
            .await,
        Err(WriteError::Unauthorized)
    ));
    let mut foreign_alert = event("owner", Severity::Crit);
    foreign_alert.title = "Foreign synthetic alert".into();
    case.store()
        .write_operator_alerts(&foreign_token, &[foreign_alert])
        .await
        .unwrap();
    assert_eq!(read(&case).await.alerts[0].severity, Severity::Warn);
    assert_eq!(
        case.store()
            .operator_alerts("browser:foreign")
            .await
            .unwrap()
            .alerts[0]
            .severity,
        Severity::Crit
    );
    case.finish().await;
}

#[tokio::test]
async fn operator_alerts_prunes_receipts_after_thirty_days() {
    let case = LedgerCase::new().await;
    issue(&case).await;
    let expired = event("old", Severity::Warn);
    let recent = event("recent", Severity::Warn);
    let other_expired = event("other-old", Severity::Warn);
    let old_keys = [event_key(&expired), event_key(&other_expired)];
    assert_eq!(
        write(&case, &[expired.clone(), recent.clone(), other_expired]).await,
        3
    );

    for key in old_keys {
        sqlx::query(
            "UPDATE operator_alert_receipts SET received_ms=? WHERE owner_id=? AND event_key=?",
        )
        .bind(crate::conversation_resources::now_ms() - RECEIPT_RETENTION_MS - 1000)
        .bind(case.owner().to_string())
        .bind(key)
        .execute(&case.store().pool)
        .await
        .unwrap();
    }
    assert_eq!(write(&case, &[recent]).await, 0);
    let receipts: i64 =
        sqlx::query_scalar("SELECT count(*) FROM operator_alert_receipts WHERE owner_id=?")
            .bind(case.owner().to_string())
            .fetch_one(&case.store().pool)
            .await
            .unwrap();
    assert_eq!(receipts, 1, "an idempotent write prunes expired receipts");
    assert_eq!(write(&case, std::slice::from_ref(&expired)).await, 1);
    assert_eq!(write(&case, &[expired]).await, 0);
    assert_eq!(read(&case).await.alerts[0].count, 4);
    case.finish().await;
}
