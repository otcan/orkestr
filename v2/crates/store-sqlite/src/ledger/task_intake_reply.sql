SELECT (
    SELECT p.text FROM production_payloads p
    JOIN production_observations progress ON progress.event_id=p.event_id
    WHERE p.run_id=r.id AND p.owner_id=r.owner_id AND p.conversation_id=r.conversation_id
      AND progress.run_id=r.id AND progress.kind='progress' AND progress.run_sequence<o.run_sequence
    ORDER BY progress.run_sequence DESC LIMIT 1
)
FROM production_acceptances a
JOIN production_runs r ON r.id=a.run_id AND r.owner_id=a.owner_id AND r.conversation_id=a.conversation_id
JOIN production_observations o ON o.event_id=a.completion_event_id AND o.run_id=r.id
JOIN events e ON e.id=a.event_id
JOIN messages m ON m.id=?3 AND m.owner_id=?1 AND m.conversation_id=?2
WHERE a.owner_id=?1 AND a.conversation_id=?2 AND e.sequence<m.sequence
  AND r.role IN ('deep','fast')
ORDER BY e.sequence DESC LIMIT 1
