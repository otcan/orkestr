"""Best-effort client for the pinned, write-only operator alert route."""
from dataclasses import dataclass
import json
import os
import socket
import threading
import time

from . import service_client

CONFIG = "/etc/orkestr-services/operator-alerts/client.json"
CREDENTIAL = "/etc/orkestr-services/operator-alerts/credential.json"
PATH = "/api/v2/operator-alerts"
REQUEST_MAX = 256 * 1024
BATCH_MAX = 50
TIMEOUT = 3.0
CONFIG_FIELDS = service_client.FIELDS - {"cache_path"}


@dataclass(frozen=True)
class PushFailure:
    message: str
    retryable: bool

    def __str__(self):
        return self.message


def _authority():
    service_client.require(os.geteuid() == 0, "root_service_required")
    config = service_client.read_config(CONFIG, fields=CONFIG_FIELDS)
    service_client.require(config["credentials_path"] == CREDENTIAL, "credential_path_refused")
    service_client.protected(CREDENTIAL, 0o600)
    client, _ = service_client.runtime(config)
    token = client.credentials(CREDENTIAL)["service_token"]
    options = {k: v for k, v in config.items() if k not in {"runtime_directory", "runtime_files"}}
    session = client.RustSession(**options)
    service_client.require(session.peer_descriptor_path is not None, "service_peer_descriptor_required")
    return client.PeerConnection, session, token


def _shutdown(sock):
    try:
        sock.shutdown(socket.SHUT_RDWR)
    except OSError:
        pass


def _post(events):
    if not isinstance(events, list) or not 1 <= len(events) <= BATCH_MAX:
        return PushFailure("invalid batch", retryable=False)
    try:
        data = json.dumps(events, separators=(",", ":"), ensure_ascii=False, allow_nan=False).encode()
    except (TypeError, ValueError, RecursionError):
        return PushFailure("invalid batch", retryable=False)
    if len(data) > REQUEST_MAX:
        return PushFailure("oversized request", retryable=False)
    connect, session, token = _authority()
    deadline = time.monotonic() + TIMEOUT
    connection = connect(
        session.host, session.port, descriptor_path=session.peer_descriptor_path,
        owner=session.owner, source=session.source, timeout=TIMEOUT, deadline=deadline,
    )
    timer = None
    try:
        connection.connect()
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError
        timer = threading.Timer(remaining, _shutdown, (connection.sock,))
        timer.daemon = True
        timer.start()
        connection.request("POST", PATH, body=data, headers={
            "Host": session.authority, "Authorization": "Bearer " + token,
            "Content-Type": "application/json", "Connection": "close",
        })
        with connection.getresponse() as response:
            status = response.status
            if not 200 <= status < 300:
                return PushFailure(f"Core returned HTTP {status}",
                                   retryable=status == 429 or not 400 <= status < 500)
        return None
    finally:
        if timer is not None:
            timer.cancel()
        connection.close()


def push(events):
    """Return a classified, safe failure or None. Callers need no exception handling."""
    try:
        return _post(events)
    except TimeoutError:
        return PushFailure("Core request timed out", retryable=True)
    except Exception:
        return PushFailure("Core request failed", retryable=True)
