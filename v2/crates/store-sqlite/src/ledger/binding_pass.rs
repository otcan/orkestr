//! The reply binder's pass (ORK-888): per enrolled conversation, read the
//! messages after the binder's read position (`ledger_binding_cursors`) in
//! sequence order through `UNIQUE(conversation_id,sequence)`, consider each
//! owner-authored one (`binding.rs`) and move the position with it in the
//! same transaction. Link rows written by other paths never move the
//! position, so nothing is skipped and nothing is read twice.
use super::binding::{consider, Candidate};
use super::{enrollment::PARTICIPATING, *};

/// Where a conversation's read position starts: its last message accepted
/// at or before the enrollment (read once, then kept in the cursor row).
const START: &str = "SELECT coalesce(max(m.sequence),0) FROM messages m JOIN events e ON e.message_id=m.id AND e.kind='message_accepted' WHERE m.conversation_id=? AND m.owner_id=? AND CAST(ROUND(unixepoch(e.occurred_at,'subsec')*1000) AS INTEGER)<=?";
/// Owner-authored messages after the read position, in sequence order.
const PENDING: &str = "SELECT m.id,m.sequence FROM messages m JOIN message_authors a ON a.message_id=m.id AND a.author='owner' WHERE m.conversation_id=? AND m.owner_id=? AND m.actor_kind='owner' AND m.sequence>? AND m.sequence<=? ORDER BY m.sequence LIMIT ?";

impl Store {
    /// Bind up to `limit` not yet considered owner messages of enrolled
    /// conversations to the requests they answer (internal background pass;
    /// it acts only on the owner's own messages under the owner's rules).
    /// Returns how many messages it considered.
    pub async fn ledger_bind_owner_messages(&self, limit: u32) -> Result<u32> {
        if self.authority.is_some() {
            return Err(ResourceError::Unauthorized);
        }
        let limit = limit.min(LEDGER_PAGE_MAX);
        let enrolled: Vec<(String, String, i64, Option<i64>)> = sqlx::query_as(&format!("SELECT n.owner_id,n.conversation_id,n.enrolled_ms,c.sequence FROM ledger_enrollments n LEFT JOIN ledger_binding_cursors c ON c.owner_id=n.owner_id AND c.conversation_id=n.conversation_id WHERE {PARTICIPATING} ORDER BY n.enrolled_ms,n.conversation_id"))
            .fetch_all(&self.pool).await.map_err(unavailable)?;
        let mut considered = 0;
        for (owner, conversation, enrolled_ms, cursor) in enrolled {
            if considered >= limit {
                break;
            }
            considered += self
                .bind_conversation(
                    &owner,
                    &conversation,
                    enrolled_ms,
                    cursor,
                    limit - considered,
                )
                .await?;
        }
        Ok(considered)
    }

    async fn bind_conversation(
        &self,
        owner: &str,
        conversation: &str,
        enrolled_ms: i64,
        cursor: Option<i64>,
        limit: u32,
    ) -> Result<u32> {
        // One snapshot: every owner message up to `last` is in `pending`
        // unless the limit cut the list.
        let mut read = self.pool.begin().await.map_err(unavailable)?;
        let position = match cursor {
            Some(position) => position,
            None => sqlx::query_scalar(START)
                .bind(conversation)
                .bind(owner)
                .bind(enrolled_ms)
                .fetch_one(&mut *read)
                .await
                .map_err(unavailable)?,
        };
        let pending: Vec<(String, i64)> = sqlx::query_as(PENDING)
            .bind(conversation)
            .bind(owner)
            .bind(position)
            .bind(i64::MAX)
            .bind(i64::from(limit))
            .fetch_all(&mut *read)
            .await
            .map_err(unavailable)?;
        let last: i64 = sqlx::query_scalar(
            "SELECT coalesce(max(sequence),0) FROM messages WHERE conversation_id=? AND owner_id=?",
        )
        .bind(conversation)
        .bind(owner)
        .fetch_one(&mut *read)
        .await
        .map_err(unavailable)?;
        read.commit().await.map_err(unavailable)?;
        let mut considered = 0;
        for (message, sequence) in &pending {
            let mut tx = self
                .pool
                .begin_with("BEGIN IMMEDIATE")
                .await
                .map_err(unavailable)?;
            // Another binder (a second process) got here first: skip it.
            if advance(&mut tx, owner, conversation, *sequence).await? {
                let candidate = Candidate {
                    message: Uuid::parse_str(message).map_err(unavailable)?,
                    owner: owner.to_owned(),
                    conversation: conversation.to_owned(),
                };
                considered += u32::from(consider(&mut tx, &candidate).await?);
            }
            tx.commit().await.map_err(unavailable)?;
        }
        // Everything up to `last` was read: move past the rest at once.
        let read_all = pending.len() < usize::try_from(limit).unwrap_or(usize::MAX);
        let reached = pending.last().map_or(position, |(_, sequence)| *sequence);
        if cursor.is_none() || (read_all && last > reached) {
            let mut tx = self
                .pool
                .begin_with("BEGIN IMMEDIATE")
                .await
                .map_err(unavailable)?;
            let to = if read_all { last.max(reached) } else { reached };
            advance(&mut tx, owner, conversation, to).await?;
            tx.commit().await.map_err(unavailable)?;
        }
        Ok(considered)
    }
}

/// Before dispatching a numbered WhatsApp input, finish the ordered prefix
/// through that input inside the same writer. An earlier explicit reply or
/// edit must get its chance first, even if the background pass has not run.
pub(crate) async fn bind_through(
    tx: &mut Transaction<'_, Sqlite>,
    owner: &str,
    conversation: &str,
    through: i64,
) -> Result<()> {
    let enrollment: Option<(i64, Option<i64>)> = sqlx::query_as(&format!("SELECT n.enrolled_ms,c.sequence FROM ledger_enrollments n LEFT JOIN ledger_binding_cursors c ON c.owner_id=n.owner_id AND c.conversation_id=n.conversation_id WHERE n.owner_id=? AND n.conversation_id=? AND {PARTICIPATING}"))
        .bind(owner).bind(conversation).fetch_optional(&mut **tx).await.map_err(unavailable)?;
    let Some((enrolled, cursor)) = enrollment else {
        return Ok(());
    };
    let mut position = match cursor {
        Some(position) => position,
        None => sqlx::query_scalar(START)
            .bind(conversation)
            .bind(owner)
            .bind(enrolled)
            .fetch_one(&mut **tx)
            .await
            .map_err(unavailable)?,
    };
    while position < through {
        let pending: Vec<(String, i64)> = sqlx::query_as(PENDING)
            .bind(conversation)
            .bind(owner)
            .bind(position)
            .bind(through)
            .bind(i64::from(LEDGER_PAGE_MAX))
            .fetch_all(&mut **tx)
            .await
            .map_err(unavailable)?;
        if pending.is_empty() {
            break;
        }
        for (message, sequence) in pending {
            let candidate = Candidate {
                message: Uuid::parse_str(&message).map_err(unavailable)?,
                owner: owner.to_owned(),
                conversation: conversation.to_owned(),
            };
            consider(tx, &candidate).await?;
            position = sequence;
        }
    }
    advance(tx, owner, conversation, through).await?;
    Ok(())
}

/// Move the conversation's read position forward to `sequence`; `false` when
/// it already is there or beyond.
async fn advance(
    tx: &mut Transaction<'_, Sqlite>,
    owner: &str,
    conversation: &str,
    sequence: i64,
) -> Result<bool> {
    let moved = sqlx::query("INSERT INTO ledger_binding_cursors(owner_id,conversation_id,sequence,updated_ms) VALUES(?,?,?,?) ON CONFLICT(owner_id,conversation_id) DO UPDATE SET sequence=excluded.sequence,updated_ms=excluded.updated_ms WHERE excluded.sequence>ledger_binding_cursors.sequence")
        .bind(owner).bind(conversation).bind(sequence).bind(now_ms())
        .execute(&mut **tx).await.map_err(unavailable)?
        .rows_affected();
    Ok(moved == 1)
}
