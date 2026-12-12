"""Conversation-scoped WhatsApp ledger calls through the adapter client."""
import json
import uuid

from .rust_client import ClientError, integer

GOALS = "/ledger/whatsapp/goals"
TASKS = "/ledger/whatsapp/tasks"
NAMESPACE = uuid.UUID("88cc01a4-4a73-4c6a-9b51-46abb150899c")


class LedgerError(RuntimeError):
    """Stable adapter error codes, without Core response text."""

    def __init__(self, code, status=None):
        self.code, self.status = code, status
        super().__init__(code)


def command_id(binding, input_id, command):
    normalized = json.dumps([binding, input_id, command], sort_keys=True, separators=(",", ":"))
    return str(uuid.uuid5(NAMESPACE, normalized))


def valid(condition):
    if not condition:
        raise LedgerError("invalid_response")


class GoalsTasksClient:
    """The transport is RustClient.request, or the same callable on an offline fake."""

    def __init__(self, request):
        self.request = request

    def _call(self, route, body=None, read=None):
        status = None
        try:
            if read is None:
                if self.request is None:
                    raise LedgerError("unavailable")
                status, value = self.request("GET" if body is None else "POST", route, body=body,
                                             allowed=(200,) if body is None else (200, 201, 204))
            else:
                value = read(route)
        except ClientError as error:
            status = error.status
            code = "unavailable"
            if body is not None and status in (400, 403, 409, 422):
                code = "refused"
            elif status in (429, 500, 502, 503, 504) or error.code in (
                    "transport_failed", "peer_connection_refused", "outbound_capacity_refused"):
                code = "temporary_failure"
            raise LedgerError(code, status) from None
        except OSError:
            raise LedgerError("temporary_failure") from None
        valid(isinstance(value, dict) or (body is not None and status == 204 and value is None))
        return value

    def goals(self):
        value = self._call(GOALS)
        rows = value.get("goals")
        valid(isinstance(rows, list) and all(
            isinstance(row, dict) and integer(row.get("n"), 1) and
            isinstance(row.get("title"), str) and row.get("status") in ("active", "paused", "done") and
            (row.get("next_step") is None or isinstance(row["next_step"], str)) for row in rows))
        return rows

    def tasks(self):
        value = self._call(TASKS)
        rows, count = value.get("tasks"), value.get("open_count")
        valid(isinstance(rows, list) and integer(count) and count >= len(rows) and all(
            isinstance(row, dict) and integer(row.get("t_number"), 1) and isinstance(row.get("title"), str) and
            (row.get("goal_n") is None or integer(row["goal_n"], 1)) and
            isinstance(row.get("state"), str) and
            (row.get("due_ms") is None or integer(row["due_ms"])) for row in rows))
        return rows, count

    def summary(self, read):
        value = self._call(GOALS, read=read).get("summary")
        valid(isinstance(value, dict))
        value = dict(value)
        main = value.get("main_goal")
        valid(main is None or (isinstance(main, dict) and integer(main.get("n"), 1) and
                              isinstance(main.get("title"), str)))
        if value.get("open_tasks") is None:
            value["open_tasks"] = self._call(TASKS, read=read).get("open_count")
        valid(all(integer(value.get(key, 0)) for key in ("extra_goals", "open_decisions", "open_tasks")))
        return value

    def change(self, binding, input_id, command, source_message_id):
        """Keep the replay identity independent of how Core resolves the source."""
        resource, fields = command
        result = self._call(resource + "/commands", dict(
            fields, command_id=command_id(binding, input_id, command), source_message_id=source_message_id))
        if fields["kind"] == "add":
            number = (result or {}).get("n")
            valid(integer(number, 1))
            return number
        return None
