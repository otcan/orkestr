"""Conversation-scoped WhatsApp ledger calls through the adapter client."""
import json
import uuid

from .rust_client import ClientError, identity, integer

GOALS = "/ledger/whatsapp/goals"
TASKS = "/ledger/whatsapp/tasks"
NAMESPACE = uuid.UUID("88cc01a4-4a73-4c6a-9b51-46abb150899c")
TASK_STATES = ("planned", "waiting", "stalled", "due")
LEDGER_ERRORS = (403, 404, 409)


class LedgerError(RuntimeError):
    """Stable adapter error codes, without Core response text."""

    def __init__(self, code):
        self.code = code
        super().__init__(code)


def command_id(binding, input_id, command):
    normalized = json.dumps([binding, input_id, command], sort_keys=True, separators=(",", ":"))
    return str(uuid.uuid5(NAMESPACE, normalized))


def valid(condition):
    if not condition:
        raise LedgerError("invalid_response")


def i64(value, minimum=-(1 << 63)):
    return type(value) is int and minimum <= value < 1 << 63


def failure_code(status, value=None):
    code = value.get("code") if isinstance(value, dict) else None
    if status == 403 and code == "adapter_required":
        return "adapter_required"
    if status == 409 and code == "ledger_not_enrolled":
        return "ledger_not_enrolled"
    if status == 404:
        return "not_found" if code == "ledger_not_found" else "route_missing"
    return "unavailable" if status in (401, 403) else "refused"


def source_id(_status, value):
    try:
        return identity(value.get("message_id"))
    except ClientError:
        raise LedgerError("invalid_response") from None


class GoalsTasksClient:
    """Use the binding's conversation-pinned Core session for ledger calls."""

    def __init__(self, request, goals_request=None):
        self.request = request
        self.goals_request = goals_request

    def _read(self, route, read=None):
        request = self.goals_request if route == GOALS else self.request
        if request is None and read is None:
            raise LedgerError("unavailable")
        allowed = (200, *LEDGER_ERRORS) if route == GOALS else (200,)
        try:
            status, value = read(route) if read else request("GET", route, body=None, allowed=allowed)
        except ClientError as error:
            code = failure_code(error.status) if error.status in LEDGER_ERRORS else "unavailable"
            raise LedgerError(code) from None
        except OSError:
            raise LedgerError("unavailable") from None
        if status != 200:
            raise LedgerError(failure_code(status, value))
        valid(isinstance(value, dict))
        return value

    def goals(self):
        rows = self._read(GOALS).get("goals")
        valid(isinstance(rows, list) and all(
            isinstance(row, dict) and integer(row.get("n"), 1) and
            isinstance(row.get("title"), str) and row.get("status") in ("active", "paused", "done") and
            (row.get("next_step") is None or isinstance(row["next_step"], str)) for row in rows))
        return rows

    def tasks(self, read=None):
        value = self._read(TASKS, read)
        rows, count = value.get("tasks"), value.get("open_count")
        valid(isinstance(rows, list) and type(count) is int and count == len(rows) and all(
            isinstance(row, dict) and i64(row.get("t_number"), 1) and isinstance(row.get("title"), str) and
            (row.get("goal_n") is None or i64(row["goal_n"], 1)) and row.get("state") in TASK_STATES and
            (row.get("due_ms") is None or i64(row["due_ms"])) for row in rows))
        return rows, count

    def summary(self, read):
        if self.goals_request is None:
            return {"open_tasks": self.tasks(read)[1]}
        try:
            value = self._read(GOALS, read).get("summary")
        except LedgerError as error:
            if error.code not in ("route_missing", "ledger_not_enrolled"):
                raise
            return {"open_tasks": self.tasks(read)[1]}
        valid(isinstance(value, dict))
        value = dict(value)
        main = value.get("main_goal")
        valid(main is None or (isinstance(main, dict) and integer(main.get("n"), 1) and
                              isinstance(main.get("title"), str)))
        if value.get("open_tasks") is None:
            value["open_tasks"] = self.tasks(read)[1]
        valid(all(integer(value.get(key, 0)) for key in ("extra_goals", "open_decisions", "open_tasks")))
        return value

    def _post(self, request, route, body, receipt, *, source=False):
        if request is None:
            raise LedgerError("unavailable")
        # A missing receipt is ambiguous. Retry once with exactly the same body.
        uncertain = False
        for _ in range(2):
            try:
                status, value = request("POST", route, body=body, allowed=(200, 201, *LEDGER_ERRORS))
                if status in LEDGER_ERRORS:
                    code = failure_code(status, value)
                    raise LedgerError("uncertain" if uncertain and not source else code)
                if isinstance(value, dict) and status in (200, 201):
                    return receipt(status, value)
            except ClientError as error:
                if error.status in (400, 401, 403, 404, 409, 422):
                    code = failure_code(error.status)
                    raise LedgerError("uncertain" if uncertain and not source else code) from None
                if error.outcome == "refused":
                    continue
            except OSError:
                pass
            except LedgerError as error:
                if error.code != "invalid_response":
                    raise
            uncertain = True
        raise LedgerError("uncertain" if uncertain and not source else "unavailable")

    def change(self, binding, input_id, command):
        resource, fields = command
        body = dict(fields, command_id=command_id(binding, input_id, command))
        request = self.goals_request if resource == GOALS else self.request
        body["source_message_id"] = self._post(request, resource + "/sources", body.copy(), source_id, source=True)

        if resource == TASKS:
            def task_receipt(status, value):
                task = value.get("task")
                valid(value.get("command_id") == body["command_id"] and value.get("kind") == "task.owner_edit" and
                      type(value.get("applied")) is bool and value.get("duplicate") is (status == 200) and
                      i64(value.get("event_sequence"), 0) and isinstance(task, dict) and
                      task.get("short_ref") == "T-%d" % fields["task_n"] and
                      task.get("lifecycle") == ("completed" if fields["kind"] == "done" else "cancelled"))

            return self._post(self.request, TASKS + "/commands", body, task_receipt)

        def goal_receipt(status, value):
            number, goal = value.get("n"), value.get("goal")
            kind = fields["kind"]
            expected = 1 if kind == "make_main" else fields["goal_n"]
            valid(value.get("command_id") == body["command_id"] and value.get("kind") == "goal.set" and
                  type(value.get("applied")) is bool and value.get("duplicate") is (status == 200) and
                  integer(number, 1) and isinstance(goal, dict) and goal.get("n") == number and
                  (expected is None or number == expected))
            return number if kind == "add" else None

        return self._post(request, GOALS + "/commands", body, goal_receipt)
