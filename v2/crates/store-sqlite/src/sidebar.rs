//! Owner sidebar observations: per-conversation activity, preview and unread
//! counts, forward-only read marks and write-once V1 lineage. Reads never
//! sweep, reconcile or admit anything.
use crate::conversation_resources::{now_ms, unavailable, ResourceError};
use crate::sidebar_visibility::UNLISTED_CONVERSATIONS;
use crate::Store;
use orkestr_v2_contracts::{
    ConversationId, ConversationLineage, OwnerId, SidebarAuthor, SidebarKey, SIDEBAR_MAX_ENTRIES,
};
use sqlx::{Row, Sqlite, Transaction};
#[path = "sidebar_link.rs"]
mod link;

type Result<T> = std::result::Result<T, ResourceError>;

/// One native conversation as the sidebar needs it. Timestamps stay the exact
/// stored strings (`events.occurred_at`, archived `created_at`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarConversation {
    pub conversation_id: ConversationId,
    pub name: String,
    pub sequence: i64,
    pub last_event_at: Option<String>,
    pub last_archived_at: Option<String>,
    /// Accepted replies after max(read mark, the owner's latest message).
    pub unread: u32,
    pub preview: Option<(SidebarAuthor, String)>,
    /// First archived source thread (the V1 thread it was imported from), or
    /// the V1 group thread created for it by "New WhatsApp chat".
    pub source_thread_id: Option<String>,
    pub lineage: Option<ConversationLineage>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarConversations {
    pub conversations: Vec<SidebarConversation>,
    pub truncated: bool,
    /// `v1:<thread>` marks, keyed by thread id.
    pub v1_marks: std::collections::BTreeMap<String, i64>,
    /// Hidden entry keys (`v2:<uuid>`, `v1:<thread>`), including durable
    /// native links, descendants and archived provisions.
    pub hidden: std::collections::BTreeSet<String>,
}

// Fetch previews in the same statement as the capped directory. Each archived
// source contributes only its newest timestamp via the source/time index.
// The accepted-reply CROSS JOIN starts at the acceptance and its run payloads,
// so the planner cannot start by scanning the entire observation history.
const LIST: &str = "SELECT d.conversation_id,d.name,c.sequence,
 (SELECT e.occurred_at FROM events e WHERE e.conversation_id=d.conversation_id AND e.owner_id=d.owner_id ORDER BY e.sequence DESC LIMIT 1) AS last_event_at,
 (SELECT max((SELECT m.created_at FROM archived_history_messages m
    WHERE m.source_row=s.row_sequence AND m.created_at IS NOT NULL
    ORDER BY m.created_at DESC LIMIT 1))
   FROM archived_history_sources s WHERE s.conversation_id=d.conversation_id AND s.owner_id=d.owner_id) AS last_archived_at,
 (SELECT count(*) FROM events e WHERE e.conversation_id=d.conversation_id AND e.owner_id=d.owner_id AND e.kind='execution_accepted'
   AND e.sequence>max(
     coalesce((SELECT r.marker FROM sidebar_read_marks r WHERE r.owner_id=d.owner_id AND r.entry_key='v2:'||d.conversation_id),0),
     coalesce((SELECT max(o.sequence) FROM messages o WHERE o.conversation_id=d.conversation_id AND o.owner_id=d.owner_id),0))) AS unread,
 l.source_instance AS lineage_instance,l.source_thread_id AS lineage_thread,l.source_parent_thread_id AS lineage_parent,
 coalesce(source.source_thread_id,(SELECT p.v1_thread_id FROM whatsapp_chat_provisions p WHERE p.owner_id=d.owner_id AND p.conversation_id=d.conversation_id)) AS source_thread_id,
 e.kind AS preview_kind,m.text AS owner_text,
 (SELECT p.text FROM production_acceptances a CROSS JOIN production_payloads p ON p.run_id=a.run_id AND p.owner_id=a.owner_id AND trim(p.text,char(32,9,10,13))<>'NO_REPLY'
   CROSS JOIN production_observations o ON o.event_id=p.event_id AND o.kind='progress'
   WHERE a.event_id=e.id ORDER BY o.run_sequence DESC LIMIT 1) AS reply_text,
 archived.role AS archived_role,archived.text AS archived_text
 FROM conversation_directory d
 JOIN conversations c ON c.id=d.conversation_id AND c.owner_id=d.owner_id
 LEFT JOIN conversation_lineage l ON l.owner_id=d.owner_id AND l.conversation_id=d.conversation_id
 LEFT JOIN archived_history_sources source ON source.row_sequence=(SELECT min(s.row_sequence)
   FROM archived_history_sources s WHERE s.conversation_id=d.conversation_id AND s.owner_id=d.owner_id)
 LEFT JOIN events e ON e.id=(SELECT x.id FROM events x
   WHERE x.conversation_id=d.conversation_id AND x.owner_id=d.owner_id AND x.kind IN ('message_accepted','execution_accepted')
   AND NOT EXISTS(SELECT 1 FROM owner_input_retirements r WHERE r.message_id=x.message_id AND r.reason='adapter_readmit')
   ORDER BY x.sequence DESC LIMIT 1)
 LEFT JOIN messages m ON m.id=e.message_id AND m.owner_id=e.owner_id
 LEFT JOIN archived_history_messages archived ON archived.archive_sequence=CASE WHEN e.id IS NULL THEN (
   SELECT a.archive_sequence FROM archived_history_messages a
   WHERE (a.role IN ('user','owner') OR trim(a.text,char(32,9,10,13))<>'NO_REPLY') AND a.source_row=(SELECT max(s.row_sequence) FROM archived_history_sources s
     WHERE s.conversation_id=d.conversation_id AND s.owner_id=d.owner_id
     AND EXISTS(SELECT 1 FROM archived_history_messages x WHERE x.source_row=s.row_sequence))
   ORDER BY a.source_position DESC LIMIT 1) END
 WHERE d.owner_id=? ORDER BY d.row_sequence LIMIT ?";

async fn session(
    tx: &mut Transaction<'_, Sqlite>,
    credential: &str,
    owner: &OwnerId,
) -> Result<()> {
    let sessions: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM auth_sessions WHERE token_hash=? AND owner_id=? AND expires_at>unixepoch()",
    )
    .bind(crate::digest(credential))
    .bind(owner.to_string())
    .fetch_one(&mut **tx)
    .await
    .map_err(unavailable)?;
    if sessions == 1 {
        Ok(())
    } else {
        Err(ResourceError::Unauthorized)
    }
}

impl Store {
    async fn sidebar_scope(
        &self,
        credential: &str,
        owner: &OwnerId,
        write: bool,
    ) -> Result<Transaction<'_, Sqlite>> {
        if self.authority.is_some() || credential.is_empty() || credential.len() > 1024 {
            return Err(ResourceError::Unauthorized);
        }
        let mut tx = self
            .pool
            .begin_with(if write { "BEGIN IMMEDIATE" } else { "BEGIN" })
            .await
            .map_err(unavailable)?;
        session(&mut tx, credential, owner).await?;
        Ok(tx)
    }

    /// Every directory conversation of the owner (bounded), in one read
    /// transaction, plus the owner's V1 read marks.
    pub async fn sidebar_conversations(
        &self,
        credential: &str,
        owner: &OwnerId,
    ) -> Result<SidebarConversations> {
        let mut tx = self.sidebar_scope(credential, owner, false).await?;
        let owner_id = owner.to_string();
        let mut rows = sqlx::query(LIST)
            .bind(&owner_id)
            .bind(SIDEBAR_MAX_ENTRIES as i64 + 1)
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
        let truncated = rows.len() > SIDEBAR_MAX_ENTRIES;
        rows.truncate(SIDEBAR_MAX_ENTRIES);
        let mut conversations = Vec::with_capacity(rows.len());
        for row in rows {
            let id: String = row.get("conversation_id");
            let conversation_id = ConversationId(id.parse().map_err(unavailable)?);
            let preview = match row.get::<Option<&str>, _>("preview_kind") {
                Some("message_accepted") => row
                    .get::<Option<String>, _>("owner_text")
                    .map(|text| (SidebarAuthor::Owner, text)),
                Some(_) => row
                    .get::<Option<String>, _>("reply_text")
                    .map(|text| (SidebarAuthor::Assistant, text)),
                None => row.get::<Option<String>, _>("archived_text").map(|text| {
                    let author = match row.get::<&str, _>("archived_role") {
                        "user" | "owner" => SidebarAuthor::Owner,
                        _ => SidebarAuthor::Assistant,
                    };
                    (author, text)
                }),
            };
            let lineage = row
                .get::<Option<String>, _>("lineage_instance")
                .map(|source_instance| ConversationLineage {
                    source_instance,
                    source_thread_id: row.get("lineage_thread"),
                    source_parent_thread_id: row.get("lineage_parent"),
                });
            conversations.push(SidebarConversation {
                conversation_id,
                name: row.get("name"),
                sequence: row.get("sequence"),
                last_event_at: row.get("last_event_at"),
                last_archived_at: row.get("last_archived_at"),
                unread: u32::try_from(row.get::<i64, _>("unread")).unwrap_or(u32::MAX),
                preview,
                source_thread_id: row.get("source_thread_id"),
                lineage,
            });
        }
        let marks = sqlx::query(
            "SELECT substr(entry_key,4) AS thread,marker FROM sidebar_read_marks WHERE owner_id=? AND entry_key LIKE 'v1:%'",
        )
        .bind(&owner_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let v1_marks = marks
            .iter()
            .map(|r| (r.get::<String, _>("thread"), r.get::<i64, _>("marker")))
            .collect();
        let hidden_sql = format!(
            "{UNLISTED_CONVERSATIONS}
             SELECT entry_key FROM sidebar_hidden_entries WHERE owner_id=?1
             UNION SELECT 'v2:'||id FROM unlisted"
        );
        let hidden = sqlx::query_scalar::<_, String>(&hidden_sql)
            .bind(&owner_id)
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?
            .into_iter()
            .collect();
        tx.commit().await.map_err(unavailable)?;
        Ok(SidebarConversations {
            conversations,
            truncated,
            v1_marks,
            hidden,
        })
    }

    /// Hides a sidebar entry (a system chat) or shows it again. A native key
    /// must name an owned conversation; a V1 key any valid thread id (the V1
    /// thread may move to V2 later and stays hidden there). Returns whether
    /// anything changed; repeating the same request is a no-op.
    pub async fn set_sidebar_hidden(
        &self,
        credential: &str,
        owner: &OwnerId,
        key: &SidebarKey,
        hidden: bool,
        reason: Option<&str>,
    ) -> Result<bool> {
        if reason.is_some_and(|r| r.trim().is_empty() || r.chars().count() > 200) {
            return Err(ResourceError::Invalid);
        }
        let mut tx = self.sidebar_scope(credential, owner, true).await?;
        if let SidebarKey::V2(conversation) = key {
            crate::conversation_resources::owned(&mut tx, owner, conversation).await?;
        }
        let changed = if hidden {
            sqlx::query(
                "INSERT INTO sidebar_hidden_entries(owner_id,entry_key,reason,hidden_at_ms) VALUES(?,?,?,?)
                 ON CONFLICT(owner_id,entry_key) DO UPDATE SET reason=excluded.reason
                 WHERE excluded.reason IS NOT sidebar_hidden_entries.reason",
            )
            .bind(owner.to_string())
            .bind(key.to_string())
            .bind(reason)
            .bind(now_ms())
            .execute(&mut *tx)
            .await
        } else {
            sqlx::query("DELETE FROM sidebar_hidden_entries WHERE owner_id=? AND entry_key=?")
                .bind(owner.to_string())
                .bind(key.to_string())
                .execute(&mut *tx)
                .await
        }
        .map_err(unavailable)?
        .rows_affected()
            > 0;
        tx.commit().await.map_err(unavailable)?;
        Ok(changed)
    }

    /// Forward-only read mark. A native mark is bounded by the conversation's
    /// current sequence; an older mark than the stored one is a no-op.
    pub async fn mark_sidebar_read(
        &self,
        credential: &str,
        owner: &OwnerId,
        key: &SidebarKey,
        marker: i64,
    ) -> Result<i64> {
        if marker < 0 {
            return Err(ResourceError::Invalid);
        }
        let mut tx = self.sidebar_scope(credential, owner, true).await?;
        if let SidebarKey::V2(conversation) = key {
            crate::conversation_resources::owned(&mut tx, owner, conversation).await?;
            let sequence: i64 = sqlx::query_scalar("SELECT sequence FROM conversations WHERE id=?")
                .bind(conversation.to_string())
                .fetch_one(&mut *tx)
                .await
                .map_err(unavailable)?;
            if marker > sequence {
                return Err(ResourceError::Invalid);
            }
        }
        sqlx::query(
            "INSERT INTO sidebar_read_marks(owner_id,entry_key,marker,updated_at_ms) VALUES(?,?,?,?)
             ON CONFLICT(owner_id,entry_key) DO UPDATE SET marker=excluded.marker,updated_at_ms=excluded.updated_at_ms
             WHERE excluded.marker>sidebar_read_marks.marker",
        )
        .bind(owner.to_string())
        .bind(key.to_string())
        .bind(marker)
        .bind(now_ms())
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        let stored: i64 = sqlx::query_scalar(
            "SELECT marker FROM sidebar_read_marks WHERE owner_id=? AND entry_key=?",
        )
        .bind(owner.to_string())
        .bind(key.to_string())
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        Ok(stored)
    }

    /// Records where an imported conversation came from. The source must be
    /// one of the conversation's archived history sources. Identical replays
    /// return `false`; a different lineage is a conflict, never an overwrite.
    pub async fn record_conversation_lineage(
        &self,
        credential: &str,
        owner: &OwnerId,
        conversation: &ConversationId,
        lineage: &ConversationLineage,
    ) -> Result<bool> {
        if !lineage.is_valid() {
            return Err(ResourceError::Invalid);
        }
        let mut tx = self
            .owner_scope(credential, owner, conversation, true)
            .await?;
        let existing = sqlx::query(
            "SELECT source_instance,source_thread_id,source_parent_thread_id FROM conversation_lineage WHERE owner_id=? AND conversation_id=?",
        )
        .bind(owner.to_string())
        .bind(conversation.to_string())
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        if let Some(row) = existing {
            let same = ConversationLineage {
                source_instance: row.get("source_instance"),
                source_thread_id: row.get("source_thread_id"),
                source_parent_thread_id: row.get("source_parent_thread_id"),
            } == *lineage;
            tx.commit().await.map_err(unavailable)?;
            return if same {
                Ok(false)
            } else {
                Err(ResourceError::Conflict("lineage_conflict"))
            };
        }
        let sources: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM archived_history_sources WHERE owner_id=? AND conversation_id=? AND source_instance=? AND source_thread_id=?",
        )
        .bind(owner.to_string())
        .bind(conversation.to_string())
        .bind(&lineage.source_instance)
        .bind(&lineage.source_thread_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        if sources != 1 {
            return Err(ResourceError::Conflict("lineage_source_not_imported"));
        }
        sqlx::query("INSERT INTO conversation_lineage(owner_id,conversation_id,source_instance,source_thread_id,source_parent_thread_id,recorded_at_ms) VALUES(?,?,?,?,?,?)")
            .bind(owner.to_string())
            .bind(conversation.to_string())
            .bind(&lineage.source_instance)
            .bind(&lineage.source_thread_id)
            .bind(&lineage.source_parent_thread_id)
            .bind(now_ms())
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        Ok(true)
    }
}

/// One owner input or accepted reply with its durable event time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventTime {
    pub sequence: i64,
    pub reply: bool,
    pub event_id: String,
    pub occurred_at: String,
}

impl Store {
    /// Event times of owner inputs and accepted replies after `after`.
    pub async fn message_times(
        &self,
        credential: &str,
        owner: &OwnerId,
        conversation: &ConversationId,
        after: i64,
        limit: u32,
    ) -> Result<(Vec<EventTime>, bool)> {
        if after < 0 || !(1..=200).contains(&limit) {
            return Err(ResourceError::Invalid);
        }
        let mut tx = self
            .owner_scope(credential, owner, conversation, false)
            .await?;
        let mut rows = sqlx::query(
            "SELECT sequence,kind,id,occurred_at FROM events WHERE conversation_id=? AND owner_id=? AND sequence>? \
             AND kind IN ('message_accepted','execution_accepted') ORDER BY sequence LIMIT ?",
        )
        .bind(conversation.to_string())
        .bind(owner.to_string())
        .bind(after)
        .bind(i64::from(limit) + 1)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        let more = rows.len() > limit as usize;
        rows.truncate(limit as usize);
        Ok((
            rows.iter()
                .map(|r| EventTime {
                    sequence: r.get("sequence"),
                    reply: r.get::<String, _>("kind") == "execution_accepted",
                    event_id: r.get("id"),
                    occurred_at: r.get("occurred_at"),
                })
                .collect(),
            more,
        ))
    }
}

/// The V1 thread each directory conversation is linked to, in the sidebar's
/// precedence (lineage, first archived source, provisioned WhatsApp thread).
const V1_LINKS: &str = "SELECT d.conversation_id,coalesce(l.source_thread_id,
  (SELECT s.source_thread_id FROM archived_history_sources s WHERE s.conversation_id=d.conversation_id AND s.owner_id=d.owner_id
   ORDER BY s.row_sequence LIMIT 1),
  (SELECT p.v1_thread_id FROM whatsapp_chat_provisions p WHERE p.owner_id=d.owner_id AND p.conversation_id=d.conversation_id)) AS thread
 FROM conversation_directory d
 LEFT JOIN conversation_lineage l ON l.owner_id=d.owner_id AND l.conversation_id=d.conversation_id
 WHERE d.owner_id=? ORDER BY d.row_sequence LIMIT ?";

impl Store {
    /// Every directory conversation of the owner (the sidebar's bound) with
    /// the V1 thread it is linked to, if any. No previews or activity: a
    /// cheap read for views that only need the V1 link.
    pub async fn conversation_v1_links(
        &self,
        credential: &str,
        owner: &OwnerId,
    ) -> Result<Vec<(ConversationId, Option<String>)>> {
        let mut tx = self.sidebar_scope(credential, owner, false).await?;
        let rows = sqlx::query(V1_LINKS)
            .bind(owner.to_string())
            .bind(SIDEBAR_MAX_ENTRIES as i64)
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        rows.iter()
            .map(|row| {
                let id: String = row.get("conversation_id");
                Ok((
                    ConversationId(id.parse().map_err(unavailable)?),
                    row.get("thread"),
                ))
            })
            .collect()
    }
}

#[cfg(test)]
#[path = "sidebar_tests.rs"]
mod tests;
