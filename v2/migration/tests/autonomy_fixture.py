"""Synthetic records in the real migration schema, never a running service."""
import hashlib
import sqlite3
from uuid import UUID
from autonomy_schema import MIGRATIONS


def uid(number):
    return str(UUID(int=number))


OWNER, THREAD, TASK, GOAL, REQUEST, RUN = map(uid, (1, 2, 3, 4, 5, 6))
TIMER, CLAIM, MESSAGE, EVENT = map(uid, (7, 8, 9, 10))


def insert(c, table, **values):
    c.execute(f'INSERT INTO {table}({",".join(values)}) VALUES({",".join("?" for _ in values)})',
              tuple(values.values()))


def migrate(c, version):
    c.execute('CREATE TABLE IF NOT EXISTS _sqlx_migrations '
              '(version INTEGER PRIMARY KEY,success INTEGER NOT NULL,checksum BLOB NOT NULL)')
    applied = {row[0] for row in c.execute('SELECT version FROM _sqlx_migrations')}
    for path in sorted(MIGRATIONS.glob('[0-9][0-9][0-9][0-9]_*.sql')):
        number = int(path.name[:4])
        if number <= version and number not in applied:
            c.executescript(path.read_text())
            insert(c, '_sqlx_migrations', version=number, success=1,
                   checksum=hashlib.sha384(path.read_bytes()).digest())
            c.commit()


def create(path, version=134):
    c = sqlite3.connect(path)
    migrate(c, version)
    c.execute('PRAGMA foreign_keys=ON')
    insert(c, 'owners', id=OWNER, username='synthetic-owner', password_hash='fixture-not-credential')
    insert(c, 'conversations', id=THREAD, owner_id=OWNER, sequence=4)
    insert(c, 'ledger_enrollments', owner_id=OWNER, conversation_id=THREAD, enrolled_ms=1)
    insert(c, 'ledger_tasks', id=TASK, owner_id=OWNER, conversation_id=THREAD, number=1,
           task_key='synthetic-task', title='Sample task', outcome='Retain work.', acceptance='Evidence.',
           lifecycle='active', control='paused', paused_by='owner', paused_until_ms=500,
           priority=1, revision=3, created_by='owner', created_ms=1, updated_ms=2)
    insert(c, 'ledger_goals', id=GOAL, owner_id=OWNER, conversation_id=THREAD,
           state='{"objective":"Synthetic private goal text"}', revision=2, last_actor='owner')
    insert(c, 'ledger_continuous_goals', owner_id=OWNER, conversation_id=THREAD, goal_id=GOAL,
           task_id=TASK, revision=2, max_wakes=7, updated_ms=2)
    insert(c, 'ledger_system_limits', owner_id=OWNER, conversation_id=THREAD,
           per_hour=2, per_day=7, max_hops=1, updated_ms=2)
    insert(c, 'ledger_requests', id=REQUEST, owner_id=OWNER, conversation_id=THREAD, task_id=TASK,
           number=1, request_key='synthetic-approval', kind='approval', question='Synthetic private question',
           after_answer='Continue only the exact approved action.', blocking=1,
           action_digest='a' * 64, action_summary='Synthetic private action scope',
           state='open', revision=2, delivery='sent', created_ms=1, updated_ms=2)
    for index in range(3):
        message, event = uid(9 + index * 2), uid(10 + index * 2)
        insert(c, 'messages', id=message, owner_id=OWNER, conversation_id=THREAD,
               request_key=f'synthetic-input-{index}', payload_digest='b' * 64,
               text='Synthetic private owner text', actor_kind='owner', sequence=index + 1)
        insert(c, 'events', id=event, owner_id=OWNER, conversation_id=THREAD, message_id=message,
               sequence=index + 1, occurred_at='2026-01-01T00:00:00Z')
        insert(c, 'reasoning_inbox', conversation_id=THREAD, sequence=index + 1,
               message_id=message, event_id=event, state='queued')
    insert(c, 'conversation_posts', id=uid(15), owner_id=OWNER, conversation_id=THREAD,
           request_key='synthetic-question-post', author='agent', label='Question',
           text='Synthetic private question', after_sequence=3, created_ms=1, delivered_ms=2)
    insert(c, 'ledger_request_sources', request_id=REQUEST, owner_id=OWNER,
           conversation_id=THREAD, request_revision=2, source_kind='post', source_id=uid(15),
           text_sha256='b' * 64, created_ms=1)
    insert(c, 'production_supervisors', context_id=uid(16), owner_id=OWNER, provider_kind='codex',
           namespace='synthetic', supervisor_key='synthetic', incarnation_id=uid(17),
           generation=1, lease_deadline_ms=1000)
    insert(c, 'session_bindings', id=uid(18), owner_id=OWNER, conversation_id=THREAD,
           role='deep', provider_kind='codex', provider_namespace='synthetic',
           native_session_id='synthetic-native', generation=1, state='busy')
    insert(c, 'production_runs', id=RUN, context_id=uid(16), incarnation_id=uid(17), owner_id=OWNER,
           conversation_id=THREAD, session_id=uid(18), native_session_id='synthetic-native',
           provider_kind='codex', binding_generation=1, message_id=MESSAGE, event_id=EVENT,
           scope_sequence=1, claim_generation=1, request_key='synthetic-run', input_digest='c' * 64,
           lease_generation=1, dispatch_fence=1, lease_deadline_ms=1000, attempt=1,
           state='running', dispatch_state='delivery_unknown')
    c.execute("UPDATE reasoning_inbox SET state='consumed',admitted_run_id=? WHERE event_id=?", (RUN, EVENT))
    insert(c, 'production_run_leases', run_id=RUN, generation=1, lease_deadline_ms=1000, dispatch_fence=1)
    insert(c, 'events', id=uid(19), owner_id=OWNER, conversation_id=THREAD, sequence=4,
           kind='cancellation_requested', schema_version=6, occurred_at='2026-01-01T00:00:01Z')
    insert(c, 'production_cancellations', run_id=RUN, event_id=uid(19), request_key='synthetic-stop',
           lease_generation=1, dispatch_fence=1, lease_deadline_ms=1000,
           receipt_state='cancel_requested', inflight_status='unknown', request_revision=1)
    insert(c, 'production_stop_boundaries', event_id=uid(19), owner_id=OWNER,
           conversation_id=THREAD, run_id=RUN, through_scope_sequence=3)
    insert(c, 'production_held_inputs', event_id=uid(12), conversation_id=THREAD,
           scope_sequence=2, message_id=uid(11), boundary_event_id=uid(19), reason='stop_boundary')
    insert(c, 'execution_window_queue', owner_id=OWNER, conversation_id=THREAD,
           request_key='synthetic-window', semantic_digest='d' * 64, message_id=uid(13),
           event_id=uid(14), input_request_key='synthetic-input-2', state='queued', queued_at_ms=3)
    insert(c, 'dormant_timers', owner_id=OWNER, namespace=TIMER, source_namespace='orkestr:calendar',
           source_timer_id=TIMER, source_enabled=0, source_digest='e' * 64,
           schedule_json='{"kind":"once","due_ms":100}', state='enabled', revision=4,
           generation=2, conversation_id=THREAD, next_due_ms=100)
    insert(c, 'dormant_timer_input_guards', owner_id=OWNER, namespace=TIMER, generation=2,
           conversation_id=THREAD, stop_sequence=4, request_key='synthetic-enable')
    insert(c, 'durable_timer_authorities', owner_id=OWNER, namespace=TIMER, generation=2,
           authority_id=uid(20), conversation_id=THREAD, request_key='synthetic-enable',
           expected_revision=3, instruction='Synthetic private timer instruction',
           instruction_digest='f' * 64, stop_sequence=4)
    insert(c, 'dormant_timer_claims', owner_id=OWNER, namespace=TIMER, request_key='synthetic-claim',
           generation=2, due_ms=90, claim_id=CLAIM, conversation_id=THREAD, source_digest='e' * 64)
    insert(c, 'dormant_timer_inputs', claim_id=CLAIM, owner_id=OWNER, namespace=TIMER, generation=2,
           input_digest='e' * 64, message_id=uid(11), event_id=uid(12), scope_sequence=2)
    insert(c, 'timer_policies', owner_id=OWNER, namespace=TIMER, revision=2,
           pause_until_ms=500, updated_ms=3)
    insert(c, 'agent_timer_limits', conversation_id=THREAD, owner_id=OWNER,
           mode='fixed', daily_creates_max=3, updated_ms=3)
    insert(c, 'conversation_timer_pauses', owner_id=OWNER, conversation_id=THREAD,
           pause_until_ms=600, updated_ms=3)
    insert(c, 'ledger_dependencies', id=uid(21), owner_id=OWNER, conversation_id=THREAD,
           task_id=TASK, dependency_key='synthetic-fact', kind='fact', description='Await evidence.',
           state='waiting', created_ms=1, updated_ms=2)
    for index in (1, 2):
        insert(c, 'ledger_system_continuations', id=uid(21 + index), owner_id=OWNER,
               conversation_id=THREAD, task_id=TASK, task_epoch=index, cause='dependency_satisfied',
               dependency_id=uid(21), hop=index, stop_cut=0, due_ms=1, state='admitted',
               message_id=uid(9 + index * 2), admitted_ms=index,
               created_by='system', created_ms=1, updated_ms=2)
    insert(c, 'ledger_evidence_refs', id=uid(24), owner_id=OWNER, conversation_id=THREAD,
           task_id=TASK, kind='run', source_id=RUN, source_ms=1, reason='Synthetic result.',
           recorded_by='agent', recorded_ms=2, command_id='synthetic-evidence')
    insert(c, 'ledger_goal_iterations', owner_id=OWNER, conversation_id=THREAD, goal_id=GOAL,
           evidence_id=uid(24), task_id=TASK, policy_revision=1, goal_revision=1, task_revision=1,
           result_run_id=RUN, result_input_id=MESSAGE, stop_cut=0, outcome='{}', recorded_ms=2,
           planning_id=uid(22), execution_id=uid(23), recovery_hold='synthetic-held-result')
    assert not c.execute('PRAGMA foreign_key_check').fetchall()
    c.commit()
    return c
