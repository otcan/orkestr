#!/usr/bin/env python3
"""Timers of THIS conversation, from a running V2 Deep turn (TASK-52).

Uses only this conversation's agent-timer grant (never owner credentials or
the V1 timer API) against the V2 API:

  list
  create --label LABEL (--at WHEN | --daily HH:MM [--weekdays 1,2,3] --timezone TZ
                       | --every N [--from HH:MM] [--to HH:MM] [--weekdays 1,2,3] --timezone TZ)
         (--text TEXT | --text-file PATH) [--request-key KEY]
  upsert (same options as create)
  cancel TIMER [--request-key KEY]
  pause TIMER [--until WHEN] [--request-key KEY]
  resume TIMER [--request-key KEY]
  skip-next TIMER [--request-key KEY]

Each change prints its request key first (stderr). After a failure or a lost
response, rerun with --request-key KEY: an accepted key never applies twice.

`upsert` moves this conversation's enabled (or already fired one-shot)
timer with the same label to the new time and text instead of creating
another one, so a recurring check keeps ONE watcher; only without such a
timer does it create one. A move is not a new create.

`--every N` repeats every N minutes (N is 10, 12, 15, 20, 30 or 60), starting
at --from (default 00:00) and not after --to (default 23:59) local time, on
the given weekdays (default every day).

TIMER is a timer ID or an exact (case-insensitive) label from `list`. WHEN is
an ISO 8601 time with an offset (2026-10-27T12:15:00+01:00 or ...Z). Every
timer belongs to this conversation: there is no way to name another one.
Orkestr enforces the caps (one-shot runs at least 2 minutes ahead, recurring
runs at most every 10 minutes, at most 32 live agent timers and 12 creates or
upserts an hour per conversation, a daily create cap the owner sets (24 by
default, 200 in an owner-only chat), pauses of at most 60 days). `cancel` disables a timer
(the owner can re-enable it); stop and rollback stay with the owner.

Exit status: 0 done (or nothing to change), 2 refused or failed.
The grant comes from --grant-file, ORKESTR_V2_AGENT_TIMER_GRANT, or the
provisioned file ORKESTR_V2_AGENT_TIMER_GRANT_DIR/<conversation>.grant (see
agent_timer_provision.py); it is never printed. `instructions` prints the
short agent rules.
"""
import argparse
import datetime as dt
import hashlib
import json
import os
from pathlib import Path
import stat
import sys
from urllib import error, parse, request
import uuid

GRANT_HEADER = 'X-Orkestr-Agent-Timer-Grant'
ERROR_EXIT = 2


class TimerError(RuntimeError):
    def __init__(self, status, code):
        super().__init__(f'{status}:{code}')
        self.status, self.code = status, code


AGENT_INSTRUCTIONS = """Timers of this thread (Orkestr agent timer tool)

Use agent_timer.py for standalone reminders and recurring schedules of THIS
thread. For a task's next action, use its canonical ledger wait or dependency;
do not also create a timer for the same action. Inspect the task's pending wake
and this timer list before creating or changing a schedule. Never
use the V1 timer API (/api/threads/.../timers, api-client.js, deltimers.mjs):
V1 no longer runs this thread and refuses changes to its timers.

  agent_timer.py list
  agent_timer.py create --label "Biocytogen 12:15" --at 2026-10-27T12:00:00+01:00 \\
      --text "Remind the owner: Biocytogen meeting at 12:15, booth B12."
  agent_timer.py create --label "CHECK 08:00" --daily 08:00 --timezone Europe/Berlin --text "..."
  agent_timer.py create --label "Inbox check" --every 10 --from 08:00 --to 20:00 \\
      --timezone Europe/Berlin --text "..."     # every 10 minutes, 08:00-20:00
  agent_timer.py upsert --label "Watcher" --at 2026-10-27T15:00:00+01:00 --text "Check X again."
  agent_timer.py cancel "Biocytogen 12:15"      # meeting cancelled
  agent_timer.py pause "CHECK 08:00" --until 2026-11-03T08:00:00+01:00
  agent_timer.py resume "CHECK 08:00"
  agent_timer.py skip-next "CHECK 08:00"

Retries: every change prints the request_key it uses. If a call fails or its
answer is lost (timeout, unreachable), rerun the SAME command with
--request-key <that key>. Never rerun skip-next without it: the next run has
already moved, so a new key would skip a second run.

For recurring checks, keep ONE watcher for the same purpose and ownership:
use `agent_timer.py upsert --label <same label>` to move it instead of creating
a new one-shot each time. Similar labels do not prove equivalent work. A check
at a fixed pace (every N minutes, N at least 10) is one `--every` timer. Include
why a later run is useful, the target work and a stop or review condition.
Preserve explicit owner reminders; suggest changes when cancellation is outside
your authority. Never schedule a review merely to review the schedules.

Write the timer text so a later turn can act on it without this chat. Confirm
the actual receipt before claiming a schedule exists. Keep routine receipts
internal; surface a requested reminder confirmation or a material change.
Updated instructions retire unstarted old inputs; already admitted runs retain
their original text. If the tool refuses, record the real hold and continue
independent permitted work. Explain a material impact without retrying in a loop.

If it reports grant_file_missing, this thread's timer access is not set up.
Tell the owner in one plain line that the timer was not set. Do not file a
repair or Root request and do not look for another way to set it: the operator
is alerted automatically.
"""


def grant_path(conversation, environ=os.environ):
    root = environ.get('ORKESTR_V2_AGENT_TIMER_GRANT_DIR', '').strip()
    return Path(root) / f'{conversation}.grant' if root else None


def read_grant(path=None, environ=os.environ):
    if path:
        path = Path(path)
        try:
            info = path.lstat()
            if not stat.S_ISREG(info.st_mode) or info.st_mode & 0o077 or info.st_uid != os.getuid():
                raise TimerError(0, 'grant_file_must_be_private')
            value = path.read_text().strip()
        except FileNotFoundError:
            # No grant installed for this chat: a setup gap, not a bad grant.
            raise TimerError(0, 'grant_file_missing') from None
        except (OSError, UnicodeError):
            # Filesystem and decoding errors can include private paths or
            # grant bytes. Keep them inside the CLI's structured boundary.
            raise TimerError(0, 'grant_missing_or_invalid') from None
    else:
        value = environ.get('ORKESTR_V2_AGENT_TIMER_GRANT', '').strip()
    if len(value) != 64 or any(c not in '0123456789abcdef' for c in value):
        raise TimerError(0, 'grant_missing_or_invalid')
    return value


def instant_ms(value):
    """ISO 8601 with an explicit offset to epoch milliseconds."""
    try:
        moment = dt.datetime.fromisoformat(value.strip().replace('Z', '+00:00'))
    except ValueError:
        raise TimerError(0, 'invalid_time') from None
    if moment.tzinfo is None:
        raise TimerError(0, 'time_needs_offset')
    return int(moment.timestamp() * 1000)


# Minutes `--every` accepts: they divide the hour evenly (so every gap is the
# same) and are never below Orkestr's 10-minute floor for recurring timers.
EVERY_MINUTES = (10, 12, 15, 20, 30, 60)


def minute_of_day(clock, code):
    try:
        hour, minute = (int(part) for part in clock.split(':'))
    except ValueError:
        raise TimerError(0, code) from None
    if not (0 <= hour < 24 and 0 <= minute < 60):
        raise TimerError(0, code)
    return hour * 60 + minute


def weekday_list(weekdays):
    if not weekdays:
        return []
    try:
        return sorted({int(d) for d in weekdays.split(',')})
    except ValueError:
        raise TimerError(0, 'invalid_weekdays') from None


def daily_schedule(clock, timezone, weekdays=None):
    start = minute_of_day(clock, 'invalid_daily_time')
    if not timezone:
        raise TimerError(0, 'invalid_daily_time')
    days = weekday_list(weekdays)
    return {'kind': 'calendar', 'timezone': timezone, 'weekdays': days,
            'start_minute': start, 'end_minute': start, 'every_hours': 1, 'minutes': [start % 60]}


def every_schedule(every, timezone, weekdays=None, start=None, end=None):
    """Every N minutes from `start` to `end` (local, inclusive): the calendar
    rule fires at the minutes of every hour that are N apart from `start`."""
    try:
        step = int(every)
    except ValueError:
        raise TimerError(0, 'invalid_every') from None
    if step not in EVERY_MINUTES:
        raise TimerError(0, 'invalid_every')
    if not timezone:
        raise TimerError(0, 'every_needs_timezone')
    first = minute_of_day('00:00' if start is None else start, 'invalid_window')
    last = minute_of_day('23:59' if end is None else end, 'invalid_window')
    if first > last:
        raise TimerError(0, 'invalid_window')
    return {'kind': 'calendar', 'timezone': timezone, 'weekdays': weekday_list(weekdays),
            'start_minute': first, 'end_minute': last, 'every_hours': 1,
            'minutes': list(range(first % step, 60, step))}


def default_key(label, schedule, text):
    """Stable for the same timer, so a retried call creates it once."""
    body = json.dumps([label, schedule, text], sort_keys=True)
    return 'timer-' + hashlib.sha256(body.encode()).hexdigest()[:40]


class Client:
    def __init__(self, base_url, conversation, grant, timeout=30):
        parsed = parse.urlsplit(base_url)
        if parsed.scheme not in {'http', 'https'} or not parsed.netloc or parsed.path not in {'', '/'}:
            raise TimerError(0, 'invalid_base_url')
        try:
            uuid.UUID(conversation)
        except ValueError:
            raise TimerError(0, 'invalid_conversation') from None
        self.base = f'{parsed.scheme}://{parsed.netloc}/api/v2/conversations/{conversation}'
        self.grant, self.timeout = grant, timeout

    def call(self, method, path, body=None):
        data = None if body is None else json.dumps(body).encode()
        headers = {'Accept': 'application/json', GRANT_HEADER: self.grant}
        if data is not None:
            headers['Content-Type'] = 'application/json'
        req = request.Request(self.base + path, data=data, method=method, headers=headers)
        try:
            with request.urlopen(req, timeout=self.timeout) as response:
                raw = response.read()
        except error.HTTPError as failure:
            try:
                code = str(json.loads(failure.read()).get('code') or 'http_error')[:64]
            except (ValueError, AttributeError):
                code = 'http_error'
            finally:
                failure.close()
            raise TimerError(failure.code, code) from None
        except (error.URLError, OSError):
            raise TimerError(0, 'unreachable') from None
        return json.loads(raw) if raw else None

    def list(self):
        return self.call('GET', '/agent-timers')['timers']

    def resolve(self, timer):
        try:
            return str(uuid.UUID(timer))
        except ValueError:
            pass
        matches = [t for t in self.list() if (t.get('label') or '').casefold() == timer.casefold()]
        if len(matches) != 1:
            raise TimerError(0, 'timer_ambiguous' if matches else 'timer_unknown')
        return matches[0]['namespace']

    def create(self, label, schedule, text, request_key=None):
        body = {'request_key': request_key or default_key(label, schedule, text),
                'label': label, 'schedule': schedule, 'text': text}
        try:
            return self.call('POST', '/agent-timers', body)
        except TimerError as failure:
            failure.request_key = body['request_key']
            raise

    def upsert(self, label, schedule, text, request_key=None, announce=None):
        """Move the timer with this label (or create it). A fresh key per
        call: the same label is what makes a repeat move the same timer."""
        key = request_key or f'upsert-{uuid.uuid4().hex[:24]}'
        if announce:
            announce(key)
        body = {'request_key': key, 'label': label, 'schedule': schedule, 'text': text}
        try:
            return self.call('POST', '/agent-timers/upsert', body)
        except TimerError as failure:
            failure.request_key = key
            raise

    def control_key(self, namespace, operation):
        """A fresh key for one control step. For skip_next it names the run
        it skips. Reuse the printed key on a retry: after a lost response
        the next run has already moved, so a recomputed key would skip
        twice."""
        if operation == 'skip_next':
            due = next((t.get('next_due_ms') for t in self.list() if t['namespace'] == namespace), None)
            return f'skip_next-{namespace}-{due}'
        return f'{operation}-{uuid.uuid4().hex[:24]}'

    def control(self, timer, operation, until_ms=None, request_key=None, announce=None):
        namespace = self.resolve(timer)
        key = request_key or self.control_key(namespace, operation)
        if announce:
            announce(key)
        body = {'request_key': key, 'operation': operation}
        if until_ms is not None:
            body['until_ms'] = until_ms
        try:
            return self.call('POST', f'/agent-timers/{parse.quote(namespace)}/control', body)
        except TimerError as failure:
            failure.request_key = key
            raise


def summary(receipt, verb):
    timer = receipt['timer']
    label = timer.get('label') or timer['namespace']
    if not receipt['changed']:
        return f'Timer "{label}": nothing to change ({timer["state"]}).'
    when = timer.get('next_due_ms')
    nxt = (dt.datetime.fromtimestamp(when / 1000, dt.timezone.utc).strftime('%Y-%m-%d %H:%M UTC')
           if when else 'none')
    return f'Timer "{label}" {verb}: {timer["state"]}, {timer["schedule"]}, next run {nxt}.'


def parser():
    root = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    root.add_argument('--v2-url', default=os.environ.get('ORKESTR_V2_URL'))
    root.add_argument('--conversation', default=os.environ.get('ORKESTR_V2_CONVERSATION'))
    root.add_argument('--grant-file')
    commands = root.add_subparsers(dest='action', required=True)
    commands.add_parser('list')
    commands.add_parser('instructions')
    for name in ('create', 'upsert'):
        create = commands.add_parser(name)
        create.add_argument('--label', required=True)
        when = create.add_mutually_exclusive_group(required=True)
        when.add_argument('--at')
        when.add_argument('--daily', metavar='HH:MM')
        when.add_argument('--every', metavar='N', help='minutes: ' + ', '.join(map(str, EVERY_MINUTES)))
        create.add_argument('--from', dest='window_from', metavar='HH:MM', help='with --every (default 00:00)')
        create.add_argument('--to', dest='window_to', metavar='HH:MM', help='with --every (default 23:59)')
        create.add_argument('--timezone')
        create.add_argument('--weekdays', help='1=Monday .. 7=Sunday, comma separated')
        text = create.add_mutually_exclusive_group(required=True)
        text.add_argument('--text')
        text.add_argument('--text-file')
        create.add_argument('--request-key')
    for name in ('cancel', 'resume', 'skip-next', 'pause'):
        command = commands.add_parser(name)
        command.add_argument('timer')
        command.add_argument('--request-key', help='reuse the key a failed or unanswered call printed')
        if name == 'pause':
            command.add_argument('--until')
    return root


def main(argv=None):
    args = parser().parse_args(argv)
    if args.action == 'instructions':
        print(AGENT_INSTRUCTIONS, end='')
        return 0
    try:
        if not args.v2_url or not args.conversation:
            raise TimerError(0, 'v2_url_and_conversation_required')
        path = args.grant_file
        if not path and not os.environ.get('ORKESTR_V2_AGENT_TIMER_GRANT'):
            path = grant_path(args.conversation)
        client = Client(args.v2_url, args.conversation, read_grant(path))
        if args.action == 'list':
            print(json.dumps({'ok': True, 'timers': client.list()}, indent=2, sort_keys=True))
            return 0
        if args.action in ('create', 'upsert'):
            # Branch on which option was given, not on its truthiness: an empty
            # value is refused by its own parser, never read as another option.
            if (args.window_from is not None or args.window_to is not None) and args.every is None:
                raise TimerError(0, 'from_and_to_need_every')
            if args.at is not None:
                if args.timezone or args.weekdays:
                    raise TimerError(0, 'timezone_and_weekdays_need_daily')
                schedule = {'kind': 'once', 'due_ms': instant_ms(args.at)}
            elif args.every is not None:
                schedule = every_schedule(args.every, args.timezone, args.weekdays,
                                          args.window_from, args.window_to)
            else:
                schedule = daily_schedule(args.daily, args.timezone, args.weekdays)
            body = Path(args.text_file).read_text() if args.text_file else args.text
            if args.action == 'create':
                receipt = client.create(args.label, schedule, body, args.request_key)
                verb = 'set'
            else:
                receipt = client.upsert(
                    args.label, schedule, body, args.request_key,
                    announce=lambda key: print(json.dumps({'request_key': key}), file=sys.stderr))
                verb = 'set (upsert)'
        else:
            operation = args.action.replace('-', '_')
            until = instant_ms(args.until) if getattr(args, 'until', None) else None
            receipt = client.control(
                args.timer, operation, until, args.request_key,
                announce=lambda key: print(json.dumps({'request_key': key}), file=sys.stderr))
            verb = {'cancel': 'cancelled', 'pause': 'paused', 'resume': 'resumed',
                    'skip_next': 'skips its next run'}[operation]
    except TimerError as failure:
        line = {'ok': False, 'status': failure.status, 'code': failure.code}
        key = getattr(failure, 'request_key', None)
        if key:
            # Rerun with --request-key KEY: the same key never applies twice.
            line['request_key'] = key
            line['retry'] = f'rerun the same command with --request-key {key}'
        print(json.dumps(line), file=sys.stderr)
        return ERROR_EXIT
    print(json.dumps({'ok': True, **receipt}, indent=2, sort_keys=True))
    print(summary(receipt, verb), file=sys.stderr)
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
