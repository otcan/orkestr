"""Canonical database coverage for the 0129 -> 0134 thread-autonomy audit."""
import hashlib
import re
from pathlib import Path
from snapshot import need, sha

MIN_VERSION, MAX_VERSION = 129, 134
MIGRATIONS = Path(__file__).resolve().parents[1] / 'crates/store-sqlite/migrations'
TABLES = set('''
conversations conversation_settings conversation_timer_pauses conversation_posts
messages events outbox message_authors message_request_sources reasoning_inbox owner_input_retirements
agent_timers agent_timer_limits agent_timer_instruction_updates dormant_timers dormant_timer_controls
dormant_timer_claims dormant_timer_input_guards dormant_timer_inputs dormant_timer_targets
durable_timer_authorities timer_policies timer_outcomes timer_input_supersessions
production_stop_boundaries production_cancellations production_held_inputs production_control_revisions
production_runs fixture_runs execution_windows execution_window_queue execution_window_inputs
worker_tasks worker_running_budgets
thread_asks thread_ask_audit thread_ask_grants thread_ask_handoffs
ledger_binding_cursors ledger_command_receipts ledger_continuations ledger_continuous_goals
ledger_dependencies ledger_enrollment_batches ledger_enrollment_policy ledger_enrollments
ledger_events ledger_evidence_refs ledger_goal_completion_fences ledger_goal_events
ledger_goal_iterations ledger_goal_proposals ledger_goal_recovery_cursors ledger_goal_settings
ledger_goals ledger_message_links ledger_progress_marks ledger_request_sources ledger_requests
ledger_responses ledger_run_plans ledger_system_continuations ledger_system_limits
ledger_task_goal_links ledger_task_message_links ledger_task_runs ledger_tasks
ledger_turn_affected_tasks ledger_turn_disposition_events ledger_turn_dispositions
ledger_whatsapp_goal_receipts ledger_work_attention ledger_work_authority_sources
ledger_work_briefs ledger_work_fields
'''.split())

# Only nullable presentation metadata disappears in an otherwise retained table.
ADDED_COLUMNS = {
    ('ledger_work_attention', name): 132
    for name in ('dormant_ms', 'resurfaced_ms', 'resurface_basis')
}
CHANGED_SCHEMA = {
    'table:ledger_work_attention': 132,
    'table:agent_timer_instruction_updates': 133,
    'index:ledger_events_by_thread': 131,
    'index:ledger_goal_events_by_thread': 131,
    'index:ledger_turn_disposition_events_by_thread': 131,
}
VISIBLE = set('''
id namespace sequence revision generation state status lifecycle control priority mode
kind actor channel binding validation delivery author owner_input_source source_kind
source_namespace source_timer_id source_enabled stopped enabled opted_out caps_zero
blocking max_wakes per_hour per_day max_hops hop task_epoch eligibility_epoch
action_digest instruction_digest text_sha256 source_digest input_digest payload_digest
event entity subject_kind purpose cause deferral closed hold cancelled verified
paused_by silent_mode observed_run_state return_path provider_kind dispatch_state
'''.split())


def catalog():
    files, introduced = {}, {}
    for path in sorted(MIGRATIONS.glob('[0-9][0-9][0-9][0-9]_*.sql')):
        version = int(path.name[:4])
        if version > MAX_VERSION:
            continue
        raw = path.read_bytes()
        files[version] = hashlib.sha384(raw).hexdigest()
        for name in re.findall(r'(?im)^CREATE TABLE\s+(\w+)\s*\(', raw.decode()):
            if name in TABLES:
                introduced.setdefault(name, version)
    need(set(introduced) == TABLES, 'autonomy_catalog_incomplete')
    return files, introduced


def migration_receipt(connection):
    files, introduced = catalog()
    rows = connection.execute(
        'SELECT version,success,checksum FROM _sqlx_migrations ORDER BY version').fetchall()
    need(bool(rows), 'autonomy_migration_history_missing')
    latest = rows[-1][0]
    need(MIN_VERSION <= latest <= MAX_VERSION, 'autonomy_schema_unsupported')
    need([row[0] for row in rows] == [v for v in files if v <= latest],
         'autonomy_migration_history_incomplete')
    for version, success, checksum in rows:
        need(success == 1 and isinstance(checksum, bytes)
             and checksum.hex() == files[version], 'autonomy_migration_checksum')
    return [{'version': row[0], 'checksum': row[2].hex()} for row in rows], introduced


def cell(column, value, key=False):
    """Keep identities and control state; fingerprint free text and credentials."""
    if isinstance(value, bytes):
        return {'sha256': hashlib.sha256(value).hexdigest(), 'bytes': len(value)}
    if isinstance(value, str) and value.lstrip().startswith(('{', '[')):
        return {'sha256': sha(value)}
    if (value is None or isinstance(value, (int, float)) or key or column in VISIBLE
            or column.endswith(('_id', '_revision', '_sequence', '_ms', '_cut'))):
        return value
    return {'sha256': sha(value)}


def table_snapshot(connection, name):
    info = connection.execute(f'PRAGMA table_info("{name}")').fetchall()
    need(bool(info), 'autonomy_canonical_table_missing')
    keys = [row[1] for row in sorted(info, key=lambda row: row[5]) if row[5]]
    if name == 'ledger_work_fields':
        keys = ['owner_id', 'task_id', 'goal_id']
    need(bool(keys), 'autonomy_table_identity_missing')
    columns = [row[1] for row in info]
    records, seen = [], set()
    for raw in connection.execute(f'SELECT * FROM "{name}"'):
        values = {column: cell(column, value, column in keys)
                  for column, value in zip(columns, raw)}
        identity = [values[column] for column in keys]
        identity_digest = sha(identity)
        need(identity_digest not in seen, 'autonomy_duplicate_canonical_identity')
        seen.add(identity_digest)
        records.append({'identity': identity, 'values': values})
    records.sort(key=lambda record: sha(record['identity']))
    objects = connection.execute(
        'SELECT type,name,sql FROM sqlite_schema WHERE tbl_name=? AND sql IS NOT NULL '
        'ORDER BY type,name', (name,)).fetchall()
    return {'keys': keys, 'columns': columns, 'schema_digest': sha(objects),
            'schema_objects': {f'{kind}:{object_name}': sha(sql)
                               for kind, object_name, sql in objects}, 'rows': records}


def unresolved(table, values):
    """Describe recorded unresolved state, without inferring approval/completion."""
    terminal = {
        'ledger_tasks': ('lifecycle', {'completed', 'cancelled'}),
        'ledger_requests': ('state', {'satisfied', 'declined', 'cancelled', 'superseded', 'expired'}),
        'ledger_dependencies': ('state', {'satisfied', 'superseded', 'cancelled'}),
        'ledger_continuations': ('state', {'finished', 'cancelled'}),
        'ledger_system_continuations': ('state', {'admitted', 'superseded', 'cancelled'}),
        'ledger_turn_dispositions': ('status', {'recorded', 'reconciled'}),
        'reasoning_inbox': ('state', {'consumed', 'retired'}),
        'execution_window_queue': ('state', {'dispatched', 'withdrawn'}),
        'execution_windows': ('state', {'closed'}),
        'production_runs': ('state', {'succeeded', 'failed', 'cancelled'}),
        'fixture_runs': ('state', {'failed', 'cancelled'}),
        'ledger_responses': ('validation', {'accepted', 'duplicate', 'rejected'}),
    }
    if table in terminal:
        column, done = terminal[table]
        if values[column] not in done:
            return {column: values[column]}
    if table == 'thread_asks' and values['return_path'] is None:
        return {'outcome_recorded': values['outcome'] is not None, 'return_path': None}
    if table == 'thread_ask_handoffs' and values['decision'] is None:
        return {'decision': None}
    if table == 'ledger_goal_iterations' and (
            values['decision'] is None or values['recovery_hold'] is not None):
        return {'decision_recorded': values['decision'] is not None,
                'recovery_hold_recorded': values['recovery_hold'] is not None}
    return None


def continuous_usage(connection):
    # Same lifetime admission count as ledger/continuous.rs::used, across
    # policy revisions, replacement tasks, cancellation and fuse resets.
    rows = connection.execute(
        "SELECT p.owner_id,p.goal_id,p.revision,p.max_wakes,count(DISTINCT s.id) "
        "FROM ledger_continuous_goals p LEFT JOIN ledger_goal_iterations i "
        "ON i.owner_id=p.owner_id AND i.goal_id=p.goal_id "
        "LEFT JOIN ledger_system_continuations s ON s.owner_id=i.owner_id "
        "AND s.id IN (i.planning_id,i.execution_id) AND s.state='admitted' "
        "GROUP BY p.owner_id,p.goal_id,p.revision,p.max_wakes ORDER BY p.owner_id,p.goal_id")
    return [dict(zip(('owner_id', 'goal_id', 'policy_revision', 'max_wakes', 'wakes_used'), row))
            for row in rows]
