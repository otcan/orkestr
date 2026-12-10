//! Attach the existing Fast rules, history and handoff context at dispatch.
use super::super::{execution_window, fast_digest, fast_rules};
use super::*;
use sqlx::sqlite::SqliteRow;

impl Store {
    /// Handoff context and the Fast history digest, both prefixed to `text`.
    async fn attach_turn_context(
        &self,
        tx: &mut SqliteConnection,
        provider: &ProviderAdmission,
        row: &sqlx::sqlite::SqliteRow,
        text: String,
    ) -> Result<String> {
        let text = execution_window::handoff_context::attach(tx, provider, text).await?;
        fast_digest::attach(
            tx,
            provider,
            row.get("event_id"),
            row.get("scope_sequence"),
            text,
        )
        .await
    }

    pub(super) async fn dispatch_text(
        &self,
        tx: &mut SqliteConnection,
        provider: &ProviderAdmission,
        row: &SqliteRow,
        text: String,
    ) -> Result<String> {
        // Fast gets the chat rules inline (no forced tool call per reply), but
        // only when the final turn still fits the provider input bound;
        // otherwise the savepoint drops that attempt and Fast keeps the line.
        // A warm same-window Fast continuation already received this exact
        // rules version earlier in its session: say so instead of inlining the
        // file again (or prompting a re-read), so the session does not grow by
        // one copy of the rules per reply.
        // Only the same native thread counts (a fresh native under the same
        // binding has no such history), never a timer turn (it saw only the
        // fixed note), and only while this version is inlinable, so the
        // earlier turn received the content rather than just the read line.
        let text = if provider.run.role == orkestr_v2_contracts::runtime::Role::Fast {
            match fast_rules::leading_line(&text) {
                Some(line)
                    if fast_rules::inline(text.clone()) != text
                        && sqlx::query_scalar::<_, i64>("SELECT count(*) FROM production_runs r JOIN messages m ON m.id=r.message_id WHERE r.session_id=? AND r.native_session_id=? AND r.id!=? AND r.role='fast' AND NOT EXISTS(SELECT 1 FROM dormant_timer_inputs t WHERE t.event_id=r.event_id) AND substr(m.text,1,?)=?")
                        .bind(provider.run.session_id.to_string())
                        .bind(provider.run.native_session_id.clone())
                        .bind(provider.run.run_id.to_string())
                        .bind(i64::try_from(line.chars().count() + 1).map_err(db)?)
                        .bind(format!("{line}\n"))
                        .fetch_one(&mut *tx)
                        .await
                        .map_err(db)?
                        != 0 =>
                {
                    fast_rules::already_given(text)
                }
                _ => text,
            }
        } else {
            text
        };
        let inlined = (provider.run.role == orkestr_v2_contracts::runtime::Role::Fast)
            .then(|| fast_rules::inline(text.clone()))
            .filter(|inlined| *inlined != text);
        let mut final_text = None;
        if let Some(inlined) = inlined {
            sqlx::query("SAVEPOINT fast_rules_inline")
                .execute(&mut *tx)
                .await
                .map_err(db)?;
            let attached = self.attach_turn_context(tx, provider, row, inlined).await?;
            if fast_rules::fits(&attached) {
                sqlx::query("RELEASE fast_rules_inline")
                    .execute(&mut *tx)
                    .await
                    .map_err(db)?;
                final_text = Some(attached);
            } else {
                sqlx::query("ROLLBACK TO fast_rules_inline")
                    .execute(&mut *tx)
                    .await
                    .map_err(db)?;
                sqlx::query("RELEASE fast_rules_inline")
                    .execute(&mut *tx)
                    .await
                    .map_err(db)?;
            }
        }
        Ok(match final_text {
            Some(text) => text,
            None => self.attach_turn_context(tx, provider, row, text).await?,
        })
    }
}
