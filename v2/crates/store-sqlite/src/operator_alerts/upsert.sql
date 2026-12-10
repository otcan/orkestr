INSERT INTO operator_alerts
 (id,owner_id,source,name,severity,state,action_item,case_id,title,what,impact,action,link,
  first_seen,last_seen,count,resolved_at,updated_ms)
VALUES (?,?,?,?,?,CASE WHEN ?='ok' THEN 'resolved' ELSE 'firing' END,?,?,?,?,?,?,?,
        ?,?,1,CASE WHEN ?='ok' THEN ? END,?)
ON CONFLICT(owner_id,source,name) DO UPDATE SET
 first_seen=min(operator_alerts.first_seen,excluded.first_seen),
 count=operator_alerts.count+1,
 updated_ms=excluded.updated_ms,
 last_seen=max(operator_alerts.last_seen,excluded.last_seen),
 severity=CASE
  WHEN excluded.last_seen<operator_alerts.last_seen THEN operator_alerts.severity
  WHEN excluded.state='resolved' OR operator_alerts.state='resolved' THEN excluded.severity
  WHEN operator_alerts.severity='crit' OR excluded.severity='crit' THEN 'crit'
  WHEN operator_alerts.severity='warn' OR excluded.severity='warn' THEN 'warn'
  ELSE 'info' END,
 state=CASE WHEN excluded.last_seen>=operator_alerts.last_seen THEN excluded.state ELSE operator_alerts.state END,
 resolved_at=CASE
  WHEN excluded.last_seen<operator_alerts.last_seen THEN operator_alerts.resolved_at
  WHEN excluded.state='firing' THEN NULL
  ELSE coalesce(operator_alerts.resolved_at,excluded.resolved_at) END,
 action_item=CASE WHEN excluded.last_seen>=operator_alerts.last_seen THEN excluded.action_item ELSE operator_alerts.action_item END,
 case_id=CASE WHEN excluded.last_seen>=operator_alerts.last_seen THEN excluded.case_id ELSE operator_alerts.case_id END,
 title=CASE WHEN excluded.last_seen>=operator_alerts.last_seen THEN excluded.title ELSE operator_alerts.title END,
 what=CASE WHEN excluded.last_seen>=operator_alerts.last_seen THEN excluded.what ELSE operator_alerts.what END,
 impact=CASE WHEN excluded.last_seen>=operator_alerts.last_seen THEN excluded.impact ELSE operator_alerts.impact END,
 action=CASE WHEN excluded.last_seen>=operator_alerts.last_seen THEN excluded.action ELSE operator_alerts.action END,
 link=CASE WHEN excluded.last_seen>=operator_alerts.last_seen THEN excluded.link ELSE operator_alerts.link END
