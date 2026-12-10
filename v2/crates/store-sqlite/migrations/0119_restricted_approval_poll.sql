-- The notifier pages in creation order and can skip all decided approvals.
CREATE INDEX restricted_approvals_pending_scan
 ON restricted_approvals(created_at_ms,id) WHERE state='pending';
