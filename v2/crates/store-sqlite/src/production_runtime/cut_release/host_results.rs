//! ORK-919: carry the original held results into the dispatch of the next
//! post-cut input on the cut turn's native session. Pre-cut inputs keep their
//! own grouping; these results precede the receiving run's input sequence.
//! The source fence would refuse a standalone turn
//! once the originating run stopped. The dispatch and carry commit together.
use super::*;
use crate::production_runtime::capability::PROVIDER_INPUT_MAX;
use sqlx::sqlite::SqliteRow;

const OPERATION: &str = "lower(substr(m.text,32,36))";
const NOTE: &str = "\n\n[Host tool results held during the release. Use these results to continue the existing task. The operations have already been attempted.]";

// The reserved request key and operation header distinguish host results
// from other continuations and relayed notes. Keep human authors out even
// if their text happens to match the header.
pub(in crate::production_runtime) const HOST_RESULT: &str = "
 m.request_key GLOB 'automatic-host-result-*'
 AND m.text GLOB 'Host tool result for operation ????????-????-????-????-????????????.*'
 AND length(replace(substr(m.text,32,36),'-',''))=32
 AND lower(replace(substr(m.text,32,36),'-','')) NOT GLOB '*[^0-9a-f]*'
 AND (a.author IS 'v1_agent' OR (a.author IS NULL AND f.message_id IS NOT NULL))";

pub(in crate::production_runtime) async fn attach(
    tx: &mut SqliteConnection,
    run: &SqliteRow,
    mut text: String,
) -> Result<String> {
    let rows = sqlx::query(&format!(
        "SELECT i.event_id,m.text,{OPERATION} AS operation
         FROM production_held_inputs h
         JOIN production_stop_boundaries b ON b.event_id=h.boundary_event_id
         JOIN production_cancellations sc ON sc.event_id=b.event_id AND sc.run_id=b.run_id
         JOIN production_runs cut ON cut.id=b.run_id
         JOIN reasoning_inbox i ON i.event_id=h.event_id AND i.conversation_id=h.conversation_id
         JOIN messages m ON m.id=i.message_id AND m.owner_id=b.owner_id AND m.conversation_id=i.conversation_id
         LEFT JOIN source_admission_fences f ON f.message_id=m.id
         LEFT JOIN message_authors a ON a.message_id=m.id
         WHERE h.conversation_id=?1 AND b.owner_id=?2 AND b.through_scope_sequence<?3
           AND h.reason='stop_boundary' AND {} AND cut.state='cancelled'
           AND cut.session_id=?4 AND cut.native_session_id=?5 AND cut.provider_kind=?6
           AND (f.message_id IS NULL OR (f.source_native_session_id=?5 AND f.source_provider=?6
             AND f.expected_provider_generation=COALESCE((SELECT provider_generation FROM conversation_settings WHERE conversation_id=?1),0)))
           AND i.state='queued' AND i.claimant_session_id IS NULL
           AND i.admitted_run_id IS NULL AND i.admitted_fixture_run_id IS NULL
           AND NOT EXISTS(SELECT 1 FROM owner_input_retirements r WHERE r.event_id=i.event_id)
           AND NOT EXISTS(SELECT 1 FROM production_stop_boundaries ob JOIN production_cancellations oc ON oc.event_id=ob.event_id
             WHERE ob.conversation_id=b.conversation_id AND ob.owner_id=b.owner_id
               AND ob.through_scope_sequence>b.through_scope_sequence AND {})
           AND ({HOST_RESULT})
         ORDER BY h.scope_sequence LIMIT ?7",
        release_stop("sc"),
        explicit_stop("oc"),
    ))
    .bind(run.get::<&str, _>("conversation_id"))
    .bind(run.get::<&str, _>("owner_id"))
    .bind(run.get::<i64, _>("scope_sequence"))
    .bind(run.get::<&str, _>("session_id"))
    .bind(run.get::<&str, _>("native_session_id"))
    .bind(run.get::<&str, _>("provider_kind"))
    .bind(super::super::continuation_groups::CONTINUATION_GROUP_MAX_INPUTS as i64)
    .fetch_all(&mut *tx)
    .await
    .map_err(db)?;

    let mut needs_heading = true;
    for row in rows {
        let body = row.get::<&str, _>("text");
        let duplicate = already_delivered(tx, run, row.get("operation")).await?;
        if !duplicate {
            let heading = if needs_heading { NOTE } else { "" };
            if text.len() + heading.len() + 2 + body.len() > PROVIDER_INPUT_MAX {
                break;
            }
            text.push_str(heading);
            text.push_str("\n\n");
            text.push_str(body);
            needs_heading = false;
        }
        let event = row.get::<&str, _>("event_id");
        // Consume the existing message and its operation identity in the
        // same commit that authorizes provider dispatch. A replay has no hold
        // to carry, and the old queue intent cannot launch a separate turn.
        sqlx::query(
            "UPDATE reasoning_inbox SET state='consumed',admitted_run_id=? WHERE event_id=?",
        )
        .bind(run.get::<&str, _>("id"))
        .bind(event)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        sqlx::query("DELETE FROM production_held_inputs WHERE event_id=?")
            .bind(event)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        sqlx::query("UPDATE execution_window_queue SET state='withdrawn',withdrawal='input_unavailable' WHERE event_id=? AND state='queued'")
            .bind(event)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
    }
    Ok(text)
}

// An exact retry normally maps to the original message at intake. The
// operation id also handles aliases posted with a different request key.
async fn already_delivered(
    tx: &mut SqliteConnection,
    run: &SqliteRow,
    operation: &str,
) -> Result<bool> {
    sqlx::query_scalar(&format!(
        "SELECT EXISTS(SELECT 1 FROM messages m
         JOIN reasoning_inbox i ON i.conversation_id=m.conversation_id AND i.sequence=m.sequence
         JOIN production_runs d ON d.id=i.admitted_run_id
         LEFT JOIN source_admission_fences f ON f.message_id=m.id
         LEFT JOIN message_authors a ON a.message_id=m.id
         WHERE m.conversation_id=? AND m.owner_id=? AND i.state='consumed'
           AND d.dispatch_state='delivery_unknown' AND ({HOST_RESULT}) AND {OPERATION}=?)"
    ))
    .bind(run.get::<&str, _>("conversation_id"))
    .bind(run.get::<&str, _>("owner_id"))
    .bind(operation)
    .fetch_one(tx)
    .await
    .map_err(db)
}
