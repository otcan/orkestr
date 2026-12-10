use super::*;

/// Window inputs no Deep run consumed return to ordinary admission; the
/// original receipt is archived under the deciding audit row.
pub(super) async fn release_inputs(
    tx: &mut SqliteConnection,
    reconciliation: &Uuid,
    window: Uuid,
    release: &[String],
    failed_open: bool,
) -> Result<()> {
    // Closed constant identifiers, never caller data.
    let (table, column) = if failed_open {
        ("execution_window_open_failure_inputs", "failure_id")
    } else {
        ("execution_window_released_inputs", "reconciliation_id")
    };
    for event in release {
        sqlx::query(&format!("INSERT INTO {table}(event_id,{column},window_id,owner_id,conversation_id,request_key,semantic_digest,message_id,input_request_key,receipt_json) SELECT event_id,?,window_id,owner_id,conversation_id,request_key,semantic_digest,message_id,input_request_key,receipt_json FROM execution_window_inputs WHERE event_id=? AND window_id=?"))
            .bind(reconciliation.to_string()).bind(event).bind(window.to_string())
            .execute(&mut *tx).await.map_err(db)?;
        let deleted =
            sqlx::query("DELETE FROM execution_window_inputs WHERE event_id=? AND window_id=?")
                .bind(event)
                .bind(window.to_string())
                .execute(&mut *tx)
                .await
                .map_err(db)?
                .rows_affected();
        if deleted != 1 {
            return Err(RuntimeStoreError::Fenced);
        }
        super::super::cut_retry::finish_unrun(tx, window, event).await?;
    }
    Ok(())
}
