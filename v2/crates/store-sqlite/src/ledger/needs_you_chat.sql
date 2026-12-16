-- A later owner chat message clears the information reminder. It leaves the
-- request available to the agent and keeps explicit decisions revision bound.
NOT (r.kind='information' AND r.state='open' AND coalesce((
  SELECT CAST(ROUND(unixepoch(e.occurred_at,'subsec')*1000) AS INTEGER)
  FROM messages m
  JOIN message_authors a ON a.message_id=m.id AND a.author='owner'
  JOIN message_request_sources s ON s.message_id=m.id AND s.owner_id=m.owner_id
  JOIN events e ON e.message_id=m.id AND e.kind='message_accepted'
  WHERE m.owner_id=r.owner_id AND m.conversation_id=r.conversation_id
    AND s.owner_input_source IN ('web_composer','whatsapp_adapter')
    AND substr(m.request_key,1,7)<>'ledger:'
    AND NOT EXISTS(SELECT 1 FROM owner_input_retirements x WHERE x.message_id=m.id)
    AND NOT EXISTS(SELECT 1 FROM message_revisions v WHERE v.notice_message_id=m.id)
    AND coalesce((SELECT v.kind FROM message_revisions v
      WHERE v.target_message_id=m.id AND v.part=0 ORDER BY v.revision DESC LIMIT 1),'')<>'delete'
  ORDER BY m.sequence DESC LIMIT 1
),0)>max(r.updated_ms,
  coalesce((SELECT s.created_ms FROM ledger_request_sources s
    WHERE s.owner_id=r.owner_id AND s.request_id=r.id AND s.request_revision=r.revision),0),
  coalesce((SELECT a.resurfaced_ms FROM ledger_work_attention a
    WHERE a.owner_id=r.owner_id AND a.request_id=r.id AND a.request_revision=r.revision),0)))
