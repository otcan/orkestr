//! Task ledger system continuations in the durable timer pass (ORK-896).
//!
//! The same trusted supervisor Store, pass, drain pause and window-dispatch
//! choice as timer occurrences and thread asks: a due continuation is
//! admitted with its Core-owned window intent or not at all. Like thread
//! asks, a refusal never stops timers: continuations stay durable and are
//! retried on the next pass; a lasting refusal is logged once. While a
//! release cut this process accepted still holds inputs of a conversation
//! (ORK-902), its continuations wait (`cut_release::CutReleases`).
use orkestr_v2_store_sqlite::Store;

/// One bounded pass; returns how many continuations were admitted.
/// `release_cuts`: `CutReleases::accepted_cuts`.
pub(super) async fn advance(
    supervisor: &Store,
    queue_window: bool,
    release_cuts: &[String],
    refusal: &mut Option<String>,
) -> u32 {
    match supervisor
        .advance_ledger_system(queue_window, release_cuts)
        .await
    {
        Ok(tick) => {
            *refusal = None;
            tick.admitted
        }
        Err(error) => {
            let reason = format!("{error:?}");
            if refusal.as_deref() != Some(reason.as_str()) {
                eprintln!(
                    "{}",
                    serde_json::json!({"event":"ledger_system_pass_refused","reason":reason,"continuations_remain_durable":true})
                );
                *refusal = Some(reason);
            }
            0
        }
    }
}
