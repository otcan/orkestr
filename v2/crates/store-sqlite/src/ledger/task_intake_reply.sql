WITH latest AS (
    SELECT r.id,o.run_sequence
    FROM production_acceptances a
    JOIN production_runs r ON r.id=a.run_id AND r.owner_id=a.owner_id AND r.conversation_id=a.conversation_id
    JOIN production_observations o ON o.event_id=a.completion_event_id AND o.run_id=r.id
    JOIN events e ON e.id=a.event_id
    JOIN messages m ON m.id=?3 AND m.owner_id=?1 AND m.conversation_id=?2
    WHERE a.owner_id=?1 AND a.conversation_id=?2 AND e.sequence<m.sequence AND r.role='deep'
    ORDER BY e.sequence DESC LIMIT 1
)
SELECT p.text
FROM latest r
JOIN production_payloads p ON p.run_id=r.id AND p.owner_id=?1 AND p.conversation_id=?2
JOIN production_observations progress ON progress.event_id=p.event_id AND progress.run_id=r.id
WHERE progress.kind='progress' AND progress.run_sequence<r.run_sequence AND instr(p.text,'Task T-')>0
ORDER BY progress.run_sequence
