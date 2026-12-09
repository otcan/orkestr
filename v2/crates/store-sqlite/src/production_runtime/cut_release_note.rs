//! ORK-902: the note of a Deep turn that answers input this process released
//! from a release cut's hold (`cut_release`) after a newer message was
//! already answered.
use super::cut_release::PERSON_INPUT;
use super::*;
use crate::change_feed::CutReleaseMark;
use sqlx::sqlite::SqliteRow;

/// Prefixed to a Deep turn that answers messages released from a release
/// cut after a newer message was already answered.
pub(crate) const UPDATE_NOTE: &str = "[Held during an Orkestr update: the message(s) below were sent before the update stopped the previous turn, and they waited until it finished. A newer message has been answered since. Answer what is still open; where the newer message already covered or replaced an item, say so in one line.]";

/// The same for a timer occurrence released that way.
pub(crate) const UPDATE_NOTE_TIMER: &str = "[Held during an Orkestr update: this scheduled task was due before the update stopped the previous turn, and it waited until the update finished. Newer messages have been answered since; where they already covered part of it, say so in one line.]";

/// The turn text with `note`: after the adapter's leading chat rules line
/// when it has one (that line stays first), else first.
pub(crate) fn with_update_note(text: &str, note: &str) -> String {
    match super::fast_rules::leading_line(text) {
        Some(line) => format!(
            "{line}\n\n{note}\n\n{}",
            text[line.len()..].trim_start_matches('\n')
        ),
        None => format!("{note}\n\n{text}"),
    }
}

/// The note for the Deep run `run` (a `production_runs` row), if it answers
/// input this process released from a release cut ([`Store::release_cut_holds`])
/// while a newer message of a person (not a continuation) was already
/// answered by an earlier Deep run. Message wording when the turn has a
/// released message, else the timer wording. Never an error: a failed read
/// leaves the note out.
pub(crate) async fn update_note(
    tx: &mut SqliteConnection,
    run: &SqliteRow,
    feed: &crate::ChangeFeed,
) -> Result<Option<&'static str>> {
    if run.get::<&str, _>("role") != "deep" {
        return Ok(None);
    }
    let conversation: String = run.get("conversation_id");
    let id: String = run.get("id");
    let Ok(events) = sqlx::query_scalar::<_, String>(
        "SELECT event_id FROM reasoning_inbox WHERE conversation_id=? AND admitted_run_id=? AND state='consumed'",
    )
    .bind(&conversation)
    .bind(&id)
    .fetch_all(&mut *tx)
    .await
    else {
        return Ok(None);
    };
    let marks: Vec<CutReleaseMark> = events.iter().filter_map(|e| feed.cut_released(e)).collect();
    let Some(through) = marks.iter().map(|m| m.through).min() else {
        return Ok(None);
    };
    let sql = format!(
        "SELECT EXISTS(SELECT 1 FROM production_runs n JOIN reasoning_inbox ni ON ni.conversation_id=n.conversation_id AND ni.admitted_run_id=n.id
  JOIN messages m ON m.id=ni.message_id
  LEFT JOIN message_authors a ON a.message_id=m.id LEFT JOIN message_request_sources s ON s.message_id=m.id
  WHERE n.conversation_id=?1 AND n.role='deep' AND n.id<>?3 AND ni.sequence>?2 AND {PERSON_INPUT}
   AND NOT EXISTS(SELECT 1 FROM source_admission_fences f WHERE f.message_id=m.id)
   AND NOT EXISTS(SELECT 1 FROM dormant_timer_inputs t WHERE t.event_id=ni.event_id)
   AND n.rowid<(SELECT r.rowid FROM production_runs r WHERE r.id=?3))"
    );
    let newer: bool = sqlx::query_scalar(&sql)
        .bind(&conversation)
        .bind(through)
        .bind(&id)
        .fetch_one(&mut *tx)
        .await
        .unwrap_or(false);
    Ok(newer.then(|| {
        if marks.iter().any(|m| !m.timer) {
            UPDATE_NOTE
        } else {
            UPDATE_NOTE_TIMER
        }
    }))
}
