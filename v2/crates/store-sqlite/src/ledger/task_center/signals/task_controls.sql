   EXISTS(SELECT 1 FROM ledger_dependencies d WHERE d.owner_id=?1 AND d.task_id=t.id
     AND d.conversation_id=t.conversation_id AND d.kind='scheduled_time'
     AND d.state='waiting' AND d.until_ms>?2) AS future_wait,
   EXISTS(SELECT 1 FROM ledger_continuations c INDEXED BY ledger_continuations_by_task
     WHERE c.owner_id=?1 AND c.task_id=t.id AND c.conversation_id=t.conversation_id
       AND c.state IN ('pending','queued','carried','started')
       AND (
        (c.message_id IS NULL AND (c.state='pending' OR EXISTS (
          SELECT 1 FROM production_runs r WHERE r.id=c.run_id AND r.owner_id=?1
            AND r.conversation_id=t.conversation_id AND r.state IN ('starting','running','awaiting_acceptance'))))
        OR EXISTS(SELECT 1 FROM reasoning_inbox i WHERE i.message_id=c.message_id
         AND i.conversation_id=t.conversation_id AND i.state IN ('queued','claimed')
         AND NOT EXISTS(SELECT 1 FROM ordinary_input_holds h WHERE h.event_id=i.event_id)
         AND NOT EXISTS(SELECT 1 FROM execution_window_queue q WHERE q.event_id=i.event_id
           AND q.owner_id=?1 AND q.state='withdrawn'))
       ))
   OR EXISTS(SELECT 1 FROM ledger_system_continuations s INDEXED BY ledger_system_one_scheduled
     WHERE s.owner_id=?1 AND s.task_id=t.id AND s.conversation_id=t.conversation_id
       AND s.state='scheduled' AND s.cause='dependency_satisfied' AND s.deferral IS NULL) OR v.thread_continuation AS continuation
