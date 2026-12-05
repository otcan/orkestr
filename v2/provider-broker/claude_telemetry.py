"""Closed non-authoritative native telemetry; selected-account data never forwarded."""
import json
import math
import re
import secrets
import threading
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from protocol import exact, require
from claude_control import canonical
from claude_policy import reported_model

# Per-request turn progress scales with turn length (one "requesting" status
# per model request, one thinking estimate per thinking delta), so it has its
# own per-channel bound, like keep-alives and drained tool frames.
PROGRESS_LIMIT = 65536
PROGRESS_FIELDS = {
    'thinking_tokens': (('type', 'subtype', 'estimated_tokens', 'estimated_tokens_delta',
                         'session_id', 'uuid'), 'user_message_uuid'),
    'status': (('type', 'subtype', 'status', 'session_id', 'uuid'), 'user_message_uuids'),
}


def number(value):
    return type(value) in (int, float) and math.isfinite(value) and value >= 0


def progress_notice(frame, input_uuid):
    """Whether a system frame is installed-CLI turn progress; refuses a bad shape.

    Only `thinking_tokens` and `status: requesting` qualify, each with its exact
    installed fields plus the optional join key the CLI stamps on them. A join
    key must name this channel's one input. Metadata only, never forwarded.
    """
    subtype = frame.get('subtype')
    if not isinstance(subtype, str) or subtype not in PROGRESS_FIELDS:
        return False
    if subtype == 'status' and frame.get('status') != 'requesting':
        return False  # Other status notices stay in the rare-notice budget.
    fields, join = PROGRESS_FIELDS[subtype]
    require(set(frame) in (set(fields), set(fields) | {join}))
    canonical(frame['uuid'])
    if subtype == 'thinking_tokens':
        require(all(number(frame[key]) and frame[key] <= 2 ** 32
                    for key in ('estimated_tokens', 'estimated_tokens_delta')))
    if join in frame:
        require(input_uuid is not None and
                frame[join] == (input_uuid if subtype == 'thinking_tokens' else [input_uuid]))
    return True


def validate_telemetry(frame, input_uuid):
    if frame['type'] == 'command_lifecycle':
        exact(frame, ('type', 'session_id', 'uuid', 'command_uuid', 'state'))
        require(input_uuid is not None and frame['command_uuid'] == input_uuid)
        # Native command fate is metadata, including removal or failed turns.
        # None of these states is an interrupt acknowledgement or run terminal.
        require(frame['state'] in ('queued', 'started', 'completed',
                                   'cancelled', 'discarded', 'refused'))
        return
    exact(frame, ('type', 'session_id', 'uuid', 'rate_limit_info'))
    info = frame['rate_limit_info']
    # Account rate-limit telemetry is never forwarded and grants nothing. The
    # installed CLI adds fields over time (e.g. overageEnabled); refusing an
    # unknown informational field would kill the turn, so only its shape and
    # size are bounded. Quota failure itself arrives as the assistant error.
    require(isinstance(info, dict) and isinstance(info.get('status'), str)
            and 0 < len(info['status']) <= 64 and len(info) <= 32
            and all(isinstance(key, str) and len(key) <= 64 for key in info)
            and len(json.dumps(info, allow_nan=False).encode()) <= 4096)


ANSWER_EFFORTS = ("low", "medium", "high", "xhigh", "max")
MAX_EFFORT_BATCH = 256 * 1024
MAX_EFFORT_EVENTS = 512


def event_uuid(value):
    if isinstance(value, str) and len(value) == 36:
        try:
            return str(uuid.UUID(value)) == value
        except ValueError:
            pass
    return False


def event_rows(value):
    for resource in value["resourceLogs"]:
        for scope in resource["scopeLogs"]:
            for record in scope["logRecords"]:
                # Standard Claude event attributes, excluding the event body.
                yield {field["key"]: field["value"].get("stringValue")
                       for field in record.get("attributes", [])}


class ClaudeAnswerEffort:
    """Optional loopback-only OTLP sink scoped to one owned native invocation."""

    def __init__(self, native):
        self.native = native
        self.condition = threading.Condition()
        self.requests = {}
        self.responses = {}
        self.overflow = False
        self.server = None
        self.thread = None

    def start(self):
        receiver = self
        path = "/" + secrets.token_urlsafe(24) + "/v1/logs"

        class Handler(BaseHTTPRequestHandler):
            def setup(self):
                self.request.settimeout(0.25)
                super().setup()

            def do_POST(self):
                if self.path != path or self.headers.get_content_type() != "application/json":
                    self.send_error(404)
                    return
                try:
                    size = int(self.headers.get("Content-Length", "0"))
                    if not 0 < size <= MAX_EFFORT_BATCH:
                        raise ValueError
                    receiver.observe(json.loads(self.rfile.read(size)))
                except (AttributeError, KeyError, TypeError, ValueError, RecursionError, OSError):
                    self.send_error(400)
                    return
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", "2")
                self.end_headers()
                self.wfile.write(b"{}")

            def log_message(self, *_args):
                pass

        class Server(ThreadingHTTPServer):
            slot = threading.BoundedSemaphore()

            def process_request(self, connection, address):
                if not self.slot.acquire(blocking=False):
                    self.shutdown_request(connection)
                    return
                try:
                    super().process_request(connection, address)
                except BaseException:
                    self.slot.release()
                    raise

            def process_request_thread(self, connection, address):
                try:
                    super().process_request_thread(connection, address)
                finally:
                    self.slot.release()

            def handle_error(self, *_args):
                pass

        self.server = Server(("127.0.0.1", 0), Handler)
        try:
            self.thread = threading.Thread(target=self.server.serve_forever,
                                           kwargs={"poll_interval": 0.05}, daemon=True)
            self.thread.start()
        except RuntimeError:
            self.server.server_close()
            self.server = None
            raise
        return "http://127.0.0.1:" + str(self.server.server_port) + path

    def close(self):
        if self.server is not None:
            self.server.shutdown()
            self.server.server_close()
            self.thread.join()

    def observe(self, batch):
        with self.condition:
            for event in event_rows(batch):
                if event.get("session.id") != self.native:
                    continue
                prompt, request = event.get("prompt.id"), event.get("request_id")
                if (not event_uuid(prompt) or not isinstance(request, str)
                        or not re.fullmatch(r"[a-zA-Z0-9_-]{1,128}", request)):
                    continue
                kind = str(event.get("event.name", "")).removeprefix("claude_code.")
                message = event.get("message.uuid")
                if kind == "assistant_response" and not event.get("tool_use_id") and event_uuid(message):
                    self._remember(self.responses, message, (prompt, request))
                elif kind == "api_request":
                    effort = event.get("effort")
                    model = reported_model(event.get("model"))
                    self._remember(self.requests, (prompt, request),
                                   (model, effort) if model and effort in ANSWER_EFFORTS else None)
            self.condition.notify_all()

    def _remember(self, rows, key, value):
        if len(rows) >= MAX_EFFORT_EVENTS and key not in rows:
            self.overflow = True
        elif key in rows and rows[key] != value:
            rows[key] = None  # Conflicting observations never select an effort.
        else:
            rows[key] = value

    def answer(self, message, model, timeout=0.35):
        if reported_model(model) is None:
            return None

        def received():
            return self.overflow or (message in self.responses and
                   (self.responses[message] is None or self.responses[message] in self.requests))

        with self.condition:
            if self.condition.wait_for(received, timeout) and not self.overflow:
                observation = self.requests.get(self.responses.get(message))
                if observation and observation[0] == model:
                    return observation[1]
        return None


def effort_environment(environment, endpoint):
    # Export logs only to this turn's in-memory receiver. Disable body capture
    # and keep provider request/response content out of the evidence.
    safe = {key: value for key, value in environment.items()
            if not key.startswith("OTEL_") and key != "ENABLE_BETA_TRACING_DETAILED"}
    return dict(safe, CLAUDE_CODE_ENABLE_TELEMETRY="1", OTEL_METRICS_EXPORTER="none",
                OTEL_TRACES_EXPORTER="none", OTEL_LOGS_EXPORTER="otlp",
                OTEL_EXPORTER_OTLP_LOGS_PROTOCOL="http/json",
                OTEL_EXPORTER_OTLP_LOGS_ENDPOINT=endpoint, OTEL_LOGS_EXPORT_INTERVAL="100",
                OTEL_LOG_USER_PROMPTS="0", OTEL_LOG_ASSISTANT_RESPONSES="0",
                OTEL_LOG_TOOL_DETAILS="0", OTEL_LOG_TOOL_CONTENT="0", OTEL_LOG_SYSTEM_PROMPT="0")
