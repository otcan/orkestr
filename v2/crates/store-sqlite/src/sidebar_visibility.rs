//! Durable native chat visibility shared by the sidebar, Needs You and Task Center.

/// Parameter ?1 is the owner. The linked V1 thread follows the same precedence
/// as the sidebar: recorded lineage, the first imported source, then provision.
/// UNION visits each hidden conversation once, even if a lineage contains a cycle.
pub(crate) const UNLISTED_CONVERSATIONS: &str = "
WITH RECURSIVE linked(id, source, parent, archived) AS (
    SELECT d.conversation_id,
        coalesce(l.source_thread_id,
            (SELECT s.source_thread_id FROM archived_history_sources s
             WHERE s.conversation_id=d.conversation_id AND s.owner_id=d.owner_id
             ORDER BY s.row_sequence LIMIT 1),
            p.v1_thread_id),
        l.source_parent_thread_id,
        coalesce(p.archived,0)
    FROM conversation_directory d
    LEFT JOIN conversation_lineage l
        ON l.owner_id=d.owner_id AND l.conversation_id=d.conversation_id
    LEFT JOIN whatsapp_chat_provisions p
        ON p.owner_id=d.owner_id AND p.conversation_id=d.conversation_id
    WHERE d.owner_id=?1
),
unlisted(id, source) AS (
    SELECT id,source FROM linked
    WHERE archived=1 OR EXISTS(
        SELECT 1 FROM sidebar_hidden_entries h
        WHERE h.owner_id=?1 AND h.entry_key IN ('v2:'||id,'v1:'||source,'v1:'||parent)
    )
    UNION
    SELECT child.id,child.source FROM linked child JOIN unlisted parent
        ON child.parent=parent.source
)";
