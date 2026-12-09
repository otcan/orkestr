-- A cut retry can fail before its input identity is readable or after it
-- becomes unsafe to retire. Record the decision independently of the queue
-- so a refused queue write cannot also prevent the disposition.
CREATE TABLE cut_timer_retry_dispositions (
 event_id TEXT PRIMARY KEY NOT NULL REFERENCES events(id),
 reason TEXT NOT NULL
);
