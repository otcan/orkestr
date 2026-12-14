//! Owner-authenticated read projection, independent of any supervisor lifetime.
use super::*;
use orkestr_v2_contracts::ledger::QuestionAnchor;
use orkestr_v2_contracts::{
    AcceptedResult, AcceptedResults, ConversationId, EventId, PayloadId, RunId,
};
use std::collections::BTreeMap;

/// Canonical accepted results. Callers must bind the owner and their result scope.
const ACCEPTED: &str = "SELECT a.run_id,a.conversation_id,a.completion_event_id,a.event_id,e.sequence,p.id AS payload_id,p.text IS NULL AS removed,EXISTS(SELECT 1 FROM production_auto_acceptances auto WHERE auto.run_id=a.run_id) AS auto FROM production_acceptances a JOIN events e ON e.id=a.event_id AND e.owner_id=a.owner_id AND e.conversation_id=a.conversation_id AND e.kind='execution_accepted' AND e.schema_version=9 JOIN production_runs r ON r.id=a.run_id AND r.owner_id=a.owner_id AND r.conversation_id=a.conversation_id JOIN production_observations o ON o.event_id=a.completion_event_id AND o.run_id=r.id AND o.kind='completed_proposal' AND o.receipt_state='awaiting_acceptance' JOIN events completion ON completion.id=o.event_id AND completion.owner_id=a.owner_id AND completion.conversation_id=a.conversation_id AND completion.kind='provider_observed' LEFT JOIN production_payloads p ON p.id=(SELECT payload.id FROM production_payloads payload JOIN production_observations progress ON progress.event_id=payload.event_id AND progress.run_id=r.id AND progress.kind='progress' WHERE payload.run_id=r.id AND payload.owner_id=a.owner_id AND payload.conversation_id=a.conversation_id AND progress.run_sequence<o.run_sequence ORDER BY progress.run_sequence DESC LIMIT 1) WHERE a.owner_id=?";
const ONE_CONVERSATION: &str = "AND a.conversation_id=?";

#[derive(Clone, Copy)]
enum Cursor {
    /// The oldest results after this acceptance sequence (forward pages).
    After(i64),
    /// The newest results below this acceptance sequence.
    Before(i64),
}

/// An accepted chat answer is addressed by its completion event in the UI.
pub(crate) async fn accepted_quote(
    tx: &mut sqlx::SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
    id: &str,
) -> sqlx::Result<Option<Option<String>>> {
    let sql = format!("SELECT p.text FROM ({ACCEPTED} {ONE_CONVERSATION} AND a.completion_event_id=?) answer LEFT JOIN production_payloads p ON p.id=answer.payload_id");
    sqlx::query_scalar(&sql)
        .bind(owner.to_string())
        .bind(conversation.to_string())
        .bind(id)
        .fetch_optional(tx)
        .await
}

/// Accepted final payloads of a bounded set of owner-scoped opening runs.
/// The ledger still checks each result against its request's conversation.
pub(crate) async fn accepted_question_sources(
    tx: &mut SqliteConnection,
    owner: &str,
    runs: &[Uuid],
) -> Result<BTreeMap<Uuid, (Uuid, QuestionAnchor, String)>> {
    if runs.is_empty() {
        return Ok(BTreeMap::new());
    }
    let rows = sqlx::query(&format!(
        "SELECT answer.run_id,answer.conversation_id,answer.completion_event_id,answer.sequence,payload.text
         FROM ({ACCEPTED} AND a.run_id IN (SELECT value FROM json_each(?))) answer
         JOIN production_payloads payload ON payload.id=answer.payload_id AND payload.text IS NOT NULL"
    ))
    .bind(owner)
    .bind(serde_json::to_string(runs).map_err(db)?)
    .fetch_all(tx)
    .await
    .map_err(db)?;
    rows.into_iter()
        .map(|row| {
            Ok((
                row.get::<String, _>("run_id").parse().map_err(db)?,
                (
                    row.get::<String, _>("conversation_id")
                        .parse()
                        .map_err(db)?,
                    QuestionAnchor {
                        completion_event_id: EventId(
                            row.get::<String, _>("completion_event_id")
                                .parse()
                                .map_err(db)?,
                        ),
                        acceptance_sequence: row.get("sequence"),
                    },
                    row.get("text"),
                ),
            ))
        })
        .collect()
}

impl Store {
    pub async fn accepted_results_authenticated(
        &self,
        credential: &str,
        conversation: &ConversationId,
        after_sequence: i64,
        limit: u16,
    ) -> Result<AcceptedResults> {
        self.accepted_results_page(
            credential,
            conversation,
            Cursor::After(after_sequence),
            limit,
        )
        .await
    }

    /// The newest `limit` accepted results with an acceptance sequence below
    /// `before_sequence`, oldest first (`i64::MAX`: the newest page). The
    /// page never has `next_after_sequence`; a full page means older results
    /// may exist below its first row.
    pub async fn accepted_results_before_authenticated(
        &self,
        credential: &str,
        conversation: &ConversationId,
        before_sequence: i64,
        limit: u16,
    ) -> Result<AcceptedResults> {
        self.accepted_results_page(
            credential,
            conversation,
            Cursor::Before(before_sequence),
            limit,
        )
        .await
    }

    async fn accepted_results_page(
        &self,
        credential: &str,
        conversation: &ConversationId,
        cursor: Cursor,
        limit: u16,
    ) -> Result<AcceptedResults> {
        if self.authority.is_some() || credential.is_empty() || credential.len() > 1024 {
            return Err(RuntimeStoreError::Unauthorized);
        }
        let (bound, order, value, valid) = match cursor {
            Cursor::After(after) => ("e.sequence>?", "", after, after >= 0),
            Cursor::Before(before) => ("e.sequence<?", " DESC", before, before >= 1),
        };
        if conversation.0.is_nil() || !valid || !(1..=50).contains(&limit) {
            return Err(RuntimeStoreError::InvalidInput);
        }
        let mut tx = self.pool.begin().await.map_err(db)?;
        let owner: String = sqlx::query_scalar(
            "SELECT owner_id FROM auth_sessions WHERE token_hash=? AND expires_at>unixepoch()",
        )
        .bind(crate::digest(credential))
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?
        .ok_or(RuntimeStoreError::Unauthorized)?;
        let owner = OwnerId(owner.parse().map_err(db)?);
        crate::runtime::scope(&mut tx, &owner, conversation).await?;
        let sql =
            format!("{ACCEPTED} {ONE_CONVERSATION} AND {bound} ORDER BY e.sequence{order} LIMIT ?");
        let mut rows = sqlx::query(&sql)
            .bind(owner.to_string())
            .bind(conversation.to_string())
            .bind(value)
            .bind(i64::from(limit) + 1)
            .fetch_all(&mut *tx)
            .await
            .map_err(db)?;
        let more = rows.len() > usize::from(limit);
        // Newest first keeps the newest `limit`; the page is oldest first.
        rows.truncate(usize::from(limit));
        if matches!(cursor, Cursor::Before(_)) {
            rows.reverse();
        }
        let mut results = Vec::new();
        for row in rows {
            let payload: Option<String> = row.get("payload_id");
            results.push(AcceptedResult {
                run_id: RunId(row.get::<String, _>("run_id").parse().map_err(db)?),
                completion_event_id: EventId(
                    row.get::<String, _>("completion_event_id")
                        .parse()
                        .map_err(db)?,
                ),
                acceptance_event_id: EventId(row.get::<String, _>("event_id").parse().map_err(db)?),
                acceptance_sequence: row.get("sequence"),
                payload_removed: payload.is_some() && row.get::<i64, _>("removed") != 0,
                auto_accepted: row.get::<i64, _>("auto") != 0,
                payload_id: payload
                    .map(|p| p.parse().map(PayloadId).map_err(db))
                    .transpose()?,
            });
        }
        let next_after_sequence = (more && matches!(cursor, Cursor::After(_))).then(|| {
            results
                .last()
                .expect("nonempty bounded page")
                .acceptance_sequence
        });
        let result = AcceptedResults {
            conversation_id: conversation.clone(),
            results,
            next_after_sequence,
        };
        if !result.is_valid() {
            return Err(RuntimeStoreError::Unavailable);
        }
        tx.commit().await.map_err(db)?;
        Ok(result)
    }
}
