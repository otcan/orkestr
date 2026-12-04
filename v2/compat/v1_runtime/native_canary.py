"""One opt-in, owner-only WhatsApp route independent of the V1 relay process.

The transport authenticates and normalizes provider events before forwarding
them here. Its sender owns provider-receipt lookup by the supplied durable key.
This module is never registered by the default adapter server.
"""
from dataclasses import dataclass
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from threading import RLock

from .ledger import Conflict
from .server import Handler


@dataclass(frozen=True)
class Destination:
    conversation: str
    thread: str
    account: str
    chat: str
    owner: str


class NativeCanary:
    def __init__(self, destination, binding, transport):
        self.destination = destination
        self.binding = binding
        self.transport = transport
        self.lock = RLock()
        self.closed = False
        self.require_binding()

    def require_binding(self):
        config = self.binding.config
        selected = self.destination
        scope = self.binding.ledger.scope
        identity = (selected.conversation, selected.thread, selected.account, selected.chat)
        fields = ("conversation_id", "public_thread_id", "account_id", "chat_id")
        if (self.binding.state != "enabled"
                or any(not isinstance(value, str) or not value for value in vars(selected).values())
                or tuple(config.get(field) for field in fields) != identity
                or tuple(scope.get(field) for field in fields) != identity
                or config["allowed_principals"] != [selected.owner]
                or any(row["role"] != "owner" for row in config.get("participants", ()))
                or config.get("attachments") or config.get("local_reply_mirror")
                or getattr(getattr(self.binding, "worker", None), "legacy_companions", False)):
            raise ValueError("an exact dedicated owner-only canary binding is required")

    def key(self, kind, event):
        scope = self.destination
        data = json.dumps([kind, scope.conversation, scope.thread, scope.account, scope.chat, event])
        return "wa-canary-" + hashlib.sha256(data.encode()).hexdigest()

    def ingest(self, event):
        with self.lock:
            self.require_open()
            target = self.destination
            if (set(event) != {"account", "chat", "sender", "event_id", "text"}
                    or (event["account"], event["chat"], event["sender"])
                    != (target.account, target.chat, target.owner)):
                return 403, {"error": "destination_refused"}
            event_id, text = event["event_id"], event["text"]
            if (not isinstance(event_id, str) or not 1 <= len(event_id) <= 256
                    or not isinstance(text, str) or not text.strip() or len(text.encode()) > 8192):
                return 422, {"error": "invalid_text_event"}
            body = {"publicThreadId": target.thread, "publicMessageId": self.key("input", event_id),
                    "chatId": target.chat, "accountId": target.account, "externalId": event_id,
                    "text": "[WhatsApp: Private canary]\n\n" + text}
            author = {"role": "owner", "id": target.owner, "label": "Owner", "labelled": False}
            data, duplicate = self.binding.ledger.enqueue(body, author)
            if not duplicate:
                self.binding.stop.wake()
            return (200 if duplicate else 202), {"input_id": data["remote_id"], "duplicate": duplicate}

    def require_open(self):
        if self.closed:
            raise RuntimeError("native canary is closed")
        self.require_binding()

    def deliver_one(self):
        """One bounded text final. Unknown sends are lookup-only on every retry."""
        with self.lock:
            self.require_open()
            ledger = self.binding.ledger
            rows = ledger.messages(500)
            parents = {row["id"]: row for row in rows if row["role"] == "user"}
            for final in rows:
                if final.get("phase") != "final_answer" or final.get("firstResponse"):
                    continue
                parent = parents.get(final.get("parentMessageId"))
                target = self.destination
                if (not parent or (parent.get("publicThreadId"), parent.get("accountId"), parent.get("chatId"))
                        != (target.thread, target.account, target.chat) or parent.get("postAuthor")):
                    raise ValueError("unexpected canary export")
                inbound = (parent.get("source") == "whatsapp_inbound" and parent.get("authorId") == target.owner
                           and parent["publicMessageId"].startswith("wa-canary-"))
                timer = parent.get("source") == "orkestr-v2-timer" and parent["publicMessageId"].startswith("v2timer-")
                if not inbound and not timer:
                    raise ValueError("unexpected canary origin")
                if final.get("attachments"):
                    raise ValueError("canary delivery is text-only")
                ident = final["id"]
                key = self.key("send", ident)
                ack = {"parentPublicMessageId": parent["publicMessageId"], "outboxJobId": key}
                if final.get("noReply"):
                    ledger.acknowledge(ident, {**ack, "outcome": "no_reply"})
                    return "suppressed"
                text = final.get("text")
                if not isinstance(text, str) or not text.strip() or len(text.encode()) > 16384:
                    raise ValueError("invalid canary final")
                intent = ledger.acknowledge(ident, {**ack, "outcome": "uncertain"})
                if intent["duplicate"]:
                    receipt = self.transport.lookup(self.destination, key)
                else:
                    receipt = self.transport.send(self.destination, key, text)
                if receipt is None:
                    return "reconcile_required"
                if not isinstance(receipt, str) or not 1 <= len(receipt) <= 256:
                    raise ValueError("invalid provider receipt")
                ledger.acknowledge(ident, {**ack, "outcome": "delivered", "connectorMessageIds": [receipt]})
                return "delivered"
            return "idle"

    def close(self):
        """Fence this route after both input and delivery have settled."""
        with self.lock:
            status = self.binding.ledger.health()
            if any(status[key] for key in ("outstandingInputs", "pendingExports", "uncertainDeliveries")):
                raise RuntimeError("unsettled canary work blocks rollback")
            self.closed = True


class Ingress(BaseHTTPRequestHandler):
    log_message = Handler.log_message
    answer = Handler.answer
    authorized = Handler.authorized
    json_body = Handler.json_body

    def setup(self):
        super().setup()
        self.connection.settimeout(5)

    def do_POST(self):
        if not self.authorized():
            return
        if self.path != "/input":
            return self.answer(404, {"error": "unknown_canary_route"})
        try:
            event = self.json_body(16384)
        except (ValueError, UnicodeError):
            return self.answer(400, {"error": "invalid_canary_event"})
        try:
            status, value = self.server.route.ingest(event)
        except Conflict:
            status, value = 409, {"error": "canary_input_conflict"}
        except (RuntimeError, ValueError):
            status, value = 503, {"error": "canary_unavailable"}
        self.answer(status, value)


class NativeCanaryServer(ThreadingHTTPServer):
    daemon_threads = True
    request_queue_size = 8

    def __init__(self, route, token, port=0):
        if not isinstance(token, str) or len(token) < 32 or not token.isascii():
            raise ValueError("a dedicated canary ingress token is required")
        self.config = {"token": token}
        self.route = route
        super().__init__(("127.0.0.1", port), Ingress)
