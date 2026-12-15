//! Recorded resume evidence shared by ledger and Task Center reads.

// The caller's task alias is t. A scheduled or queued follow-up can have a
// resume trigger even after its original dependency has been satisfied.
macro_rules! task_wait_label {
    () => {
        "coalesce(
            (SELECT CASE WHEN w.kind='scheduled_time' THEN
               'Waiting until ' || strftime('%Y-%m-%d %H:%M UTC',w.until_ms/1000,'unixepoch') || ' · ' || w.description
               ELSE w.description END
             FROM ledger_dependencies w WHERE w.owner_id=t.owner_id AND w.task_id=t.id AND w.state='waiting'
             ORDER BY w.updated_ms DESC,w.rowid DESC LIMIT 1),
            (SELECT 'Waiting until ' ||
                strftime('%Y-%m-%d %H:%M UTC',coalesce(s.retry_ms,s.due_ms)/1000,'unixepoch') || ' · ' ||
                CASE WHEN s.retry_ms IS NOT NULL THEN 'Retry the follow-up'
                     ELSE 'Start the scheduled follow-up' END
             FROM ledger_system_continuations s
             WHERE s.owner_id=t.owner_id AND s.task_id=t.id AND s.task_epoch=t.eligibility_epoch
               AND s.state='scheduled' AND (s.deferral IS NULL OR s.retry_ms IS NOT NULL)
             ORDER BY s.due_ms,s.rowid LIMIT 1),
            (SELECT CASE WHEN c.state='held' THEN 'Waiting for queue capacity'
                ELSE 'Waiting for the queued follow-up to start' END
             FROM ledger_continuations c
             WHERE c.owner_id=t.owner_id AND c.task_id=t.id
               AND ((c.state='held' AND c.hold='queue_full')
                 OR (c.state='queued' AND EXISTS (SELECT 1 FROM reasoning_inbox i
                   WHERE i.message_id=c.message_id AND i.conversation_id=c.conversation_id
                     AND i.state IN ('queued','claimed'))))
             ORDER BY c.updated_ms DESC,c.rowid DESC LIMIT 1)
        )"
    };
}
pub(super) use task_wait_label;
