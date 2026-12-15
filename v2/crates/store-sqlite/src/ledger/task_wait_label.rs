//! Recorded resume evidence shared by ledger and Task Center reads.

// A later verified deliverable or blocker resolution is an outcome, not a
// checkpoint or a rerun of an unchanged check. Do not cross task boundaries.
macro_rules! current_wait {
    () => {
        "NOT EXISTS (SELECT 1 FROM ledger_progress_marks p
             WHERE p.owner_id=w.owner_id AND p.conversation_id=w.conversation_id
               AND p.subject_kind='task' AND p.subject_id=w.task_id
               AND p.verified=1 AND p.kind IN ('deliverable','blocker_resolution')
               AND p.occurred_ms>w.updated_ms)
         AND NOT EXISTS (SELECT 1 FROM ledger_tasks upstream
             WHERE upstream.owner_id=w.owner_id AND upstream.id=w.upstream_task_id
               AND upstream.lifecycle='completed' AND json_array_length(upstream.completion,'$.evidence')>0)
         AND NOT EXISTS (SELECT 1 FROM ledger_goal_iterations i
             WHERE i.owner_id=w.owner_id AND i.task_id=w.task_id AND i.recorded_ms>w.updated_ms
               AND json_extract(i.outcome,'$.audit.kind')='outcome_delta'
               AND json_extract(i.outcome,'$.no_progress_passes')=0)"
    };
}
pub(super) use current_wait;

// The caller's task alias is t. A scheduled or queued follow-up can have a
// resume trigger even after its original dependency has been satisfied.
macro_rules! task_wait_label {
    () => {
        concat!("coalesce(
            (SELECT CASE WHEN w.kind='scheduled_time' THEN
               'Waiting until ' || strftime('%Y-%m-%d %H:%M UTC',w.until_ms/1000,'unixepoch') || ' · ' || w.description
               ELSE w.description END
             FROM ledger_dependencies w WHERE w.owner_id=t.owner_id AND w.task_id=t.id AND w.state='waiting' AND ", current_wait!(), "
             ORDER BY w.updated_ms DESC,w.rowid DESC LIMIT 1),
            (SELECT 'Waiting until ' ||
                strftime('%Y-%m-%d %H:%M UTC',coalesce(s.retry_ms,s.due_ms)/1000,'unixepoch') || ' · ' ||
                CASE WHEN s.retry_ms IS NOT NULL THEN 'Retry the follow-up'
                     ELSE 'Start the scheduled follow-up' END
             FROM ledger_system_continuations s
             WHERE s.owner_id=t.owner_id AND s.task_id=t.id AND s.task_epoch=t.eligibility_epoch
               AND s.state='scheduled' AND s.cause<>'wait_elapsed'
               AND (s.deferral IS NULL OR s.retry_ms IS NOT NULL)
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
        )")
    };
}
pub(super) use task_wait_label;
