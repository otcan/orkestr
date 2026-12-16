"""Bounded owner HTTP client. No WhatsApp transport, retries, or auto-accept policy."""
import hashlib
import http.client
from http.cookies import SimpleCookie
import ipaddress
import json
import os
from pathlib import Path
import re
import socket
import stat
import sys
import threading
import time
from urllib.parse import parse_qsl, urlsplit
import uuid

from .service_peer import Connection as PeerConnection, PeerError

MAX_BODY = 1024 * 1024
LIMITS = dict(duration_ms=900000, attempts=32, bytes=67108864,
              cleanup_ms=30000, cleanup_attempts=4, cleanup_bytes=1048576)
SESSION = "/api/v2/browser/session"
SERVICE_SESSION = "/api/v2/machine/service-session"
# The owner's conversation directory, read by the shared watch (ORK-782).
CONVERSATIONS = "/api/v2/conversations"
# Matches the server JSON limit for raw-octet attachment bundles.
ATTACHMENT_MAX_JSON = 68 * 1024 * 1024
# Reads reuse a server identity + session check this recent. Every mutation
# (POST) and any read after a transport failure re-verifies first. Idle
# polling of many bindings otherwise costs two extra requests per read.
READ_RECHECK_S = 30
# The server issues sessions with a fixed 12 h lifetime. A 401 is treated as a
# revocation (no silent re-login), so the session is renewed well before it
# would expire instead.
SESSION_RENEW_S = 10 * 60 * 60
# Core's event stream writes every available event of a page at once, then
# polls its store every 100 ms. A stream read stops once this long passes
# without new bytes after a complete frame, so one read returns the whole
# page instead of the first chunk only (before: about one event per pass).
EVENT_IDLE_GAP_S = 0.05


class ClientError(RuntimeError):
    def __init__(self, code, status=None, outcome=None):
        self.code, self.status, self.outcome = code, status, outcome
        super().__init__(code if status is None else f"{code}:{status}")


def require(value, code):
    if not value:
        raise ClientError(code)


def identity(value):
    try:
        parsed = uuid.UUID(value)
        require(parsed.int and str(parsed) == value, "invalid_identity")
        return value
    except (ValueError, TypeError, AttributeError):
        raise ClientError("invalid_identity") from None


def integer(value, minimum=0):
    return type(value) is int and minimum <= value < 9007199254740992


def decode(data):
    def pairs(items):
        result = {}
        for key, value in items:
            require(key not in result, "invalid_json")
            result[key] = value
        return result
    try:
        return json.loads(data, object_pairs_hook=pairs,
                          parse_constant=lambda _: require(False, "invalid_json"))
    except (ValueError, UnicodeError):
        raise ClientError("invalid_json") from None


def credentials(path):
    """Open every component without following links; never return a path in errors."""
    path = Path(path)
    require(path.is_absolute() and ".." not in path.parts and path.name != "auth.json",
            "credential_path_refused")
    directory = os.open("/", os.O_RDONLY | os.O_DIRECTORY)
    try:
        for part in path.parts[1:-1]:
            child = os.open(part, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=directory)
            os.close(directory)
            directory = child
            info = os.fstat(directory)
            sticky_root = info.st_uid == 0 and bool(info.st_mode & stat.S_ISVTX)
            require(info.st_uid in (0, os.geteuid()) and
                    (not info.st_mode & 0o022 or sticky_root), "credential_parent_refused")
        fd = os.open(path.name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=directory)
        try:
            info = os.fstat(fd)
            require(stat.S_ISREG(info.st_mode) and info.st_uid in (0, os.geteuid()) and
                    stat.S_IMODE(info.st_mode) == 0o600 and info.st_nlink == 1 and
                    0 < info.st_size <= 8192, "credential_file_refused")
            raw = os.read(fd, 8193)
            require(len(raw) == info.st_size, "credential_file_changed")
        finally:
            os.close(fd)
    except OSError:
        raise ClientError("credential_file_refused") from None
    finally:
        os.close(directory)
    value = decode(raw)
    if isinstance(value, dict) and set(value) == {"service_token"}:
        token = value["service_token"]
        require(isinstance(token, str) and re.fullmatch("[0-9a-f]{64}", token), "credential_shape_refused")
        return {"service_token": token}
    require(isinstance(value, dict) and isinstance(value.get("username"), str) and
            isinstance(value.get("password"), str), "credential_shape_refused")
    require(0 < len(value["username"].encode()) <= 128 and
            12 <= len(value["password"].encode()) <= 1024, "credential_shape_refused")
    return {"username": value["username"], "password": value["password"]}


class RustSession:
    """One owner login shared by every binding. Never pinned to a conversation."""

    def __init__(self, *, origin, loopback_url, credentials_path, expected_owner,
                 expected_source, timeout_s=5, peer_descriptor_path=None, outbound_gate=None):
        try:
            public, local = urlsplit(origin), urlsplit(loopback_url)
            require(public.scheme in ("http", "https") and public.hostname and
                    public.username is None and public.password is None and
                    public.path in ("", "/") and not public.query and not public.fragment,
                    "origin_refused")
            require(local.scheme == "http" and ipaddress.ip_address(local.hostname).is_loopback and
                    local.port and local.username is None and local.password is None and
                    local.path in ("", "/") and not local.query and not local.fragment,
                    "loopback_refused")
            public.port  # Reject malformed ports before any credential read.
        except (ValueError, TypeError):
            raise ClientError("endpoint_refused") from None
        require(all(value.isascii() and not any(ord(c) < 33 for c in value)
                    for value in (origin, loopback_url)), "endpoint_refused")
        require(type(timeout_s) in (int, float) and 0 < timeout_s <= 20, "timeout_refused")
        require(isinstance(expected_source, str) and re.fullmatch("[0-9a-f]{40}", expected_source),
                "source_refused")
        self.origin, self.authority = origin.rstrip("/"), public.netloc
        self.host, self.port, self.timeout_s = local.hostname, local.port, timeout_s
        self.owner = identity(expected_owner)
        self.source, self.credentials_path = expected_source, credentials_path
        require(peer_descriptor_path is None or type(peer_descriptor_path) is str and
                Path(peer_descriptor_path).is_absolute() and '..' not in Path(peer_descriptor_path).parts,
                'peer_descriptor_path_refused')
        self.peer_descriptor_path = peer_descriptor_path
        self.outbound_gate = outbound_gate
        self._service_credentials = False
        self._cookie = self._csrf = None
        self.features = frozenset()
        self._revoked = False
        self._credential_digest = None
        self.generation = 0
        self._verified_at = None
        self._logged_in_at = 0.0
        self._lock = threading.RLock()

    def _wire(self, method, path, body=None, allowed=(200,), events=False,
              max_request=32768, timeout_s=None, frames=1, revoke=True, verified_generation=None):
        try:
            data = None if body is None else json.dumps(body, allow_nan=False, separators=(",", ":")).encode()
        except (TypeError, ValueError, UnicodeError):
            raise ClientError("request_shape_refused") from None
        require(data is None or len(data) <= max_request, "request_too_large")
        timeout_s = timeout_s or self.timeout_s
        # A short journal observation starts after peer proof and validated
        # HTTP headers. It must not shut down the socket during its own proof.
        # The ordinary session ceiling still bounds the complete exchange.
        transport_timeout_s = self.timeout_s if events else timeout_s
        # The login state is read once under the session lock; the exchange
        # itself runs without it (see `_lock` on RustClient), so one binding's
        # event wait never stalls every other binding's requests.
        # An optional footer read skips a session that is being refreshed.
        require(self._lock.acquire(blocking=verified_generation is None), "session_busy")
        try:
            require(verified_generation is None or (verified_generation == self.generation and
                    self._verified_at is not None and time.monotonic() - self._verified_at < READ_RECHECK_S),
                    "session_changed")
            cookie, csrf, revoked = self._cookie, self._csrf, self._revoked
        finally:
            self._lock.release()
        if not cookie and path not in ("/api/v2/health", SESSION, SERVICE_SESSION):
            # Another binding's renewal failed or its 401 revoked the session
            # after this binding's login check. Never send it unauthenticated:
            # the server's 401 would then look like a revocation of the
            # current (absent) session and refuse every binding.
            raise ClientError("session_revoked" if revoked else "transport_failed")
        headers ={"Host": self.authority, "Accept": "text/event-stream" if events else "application/json",
                   "Connection": "close"}
        if cookie and path != "/api/v2/health":
            headers["Cookie"] = cookie
        if method in ("POST", "PUT", "PATCH", "DELETE"):
            headers["Content-Type"] = "application/json"
            if path != SERVICE_SESSION:
                headers["Origin"] = self.origin
            if method != "POST" or path not in (SESSION, SERVICE_SESSION):
                headers["X-Orkestr-CSRF"] = csrf
        require(not (self._service_credentials or path == SERVICE_SESSION) or self.peer_descriptor_path is not None,
                'service_peer_descriptor_required')
        connection = None
        started, timer, response = time.monotonic(), None, None
        permit = None
        raw = bytearray()
        try:
            deadline = started + transport_timeout_s
            if self.outbound_gate is not None:
                permit = self.outbound_gate.acquire(deadline)
                if permit is None:
                    raise ClientError('outbound_capacity_refused', outcome='refused')
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise ClientError('outbound_capacity_refused', outcome='refused')
            connection = (PeerConnection(self.host,self.port,descriptor_path=self.peer_descriptor_path,
                          owner=self.owner,source=self.source,timeout=remaining,
                          deadline=deadline)
                          if self.peer_descriptor_path is not None else
                          http.client.HTTPConnection(self.host,self.port,timeout=remaining))
            connection.connect()
            retained_socket = connection.sock
            def expire():
                try:
                    retained_socket.shutdown(socket.SHUT_RDWR)
                except OSError:
                    pass
            timer = threading.Timer(max(0.001, transport_timeout_s - (time.monotonic() - started)), expire)
            timer.daemon = True
            timer.start()
            connection.request(method, path, body=data, headers=headers)
            response = connection.getresponse()
            if response.status == 401 and not revoke:
                # A read that is only a hint (the conversation watch) never
                # revokes every binding's session; their own requests would.
                raise ClientError("unexpected_status", 401)
            if response.status == 401:
                with self._lock:
                    if self._cookie != cookie:
                        # Sent with a session that another binding has since
                        # renewed: not a revocation of the current one. Auth
                        # is checked before any mutation, so a retry is safe.
                        raise ClientError("transport_failed", 401)
                    self._cookie = self._csrf = None
                    self._revoked = True
                raise ClientError("session_revoked", 401)
            if response.status in (301, 302, 303, 307, 308) or response.status not in allowed:
                raise ClientError("unexpected_status", response.status)
            if response.status == 204:
                return 204, None, response.getheaders()
            expected_type = "text/event-stream" if events else "application/json"
            if (response.getheader("Content-Type", "").split(";")[0].lower() != expected_type or
                    response.getheader("Content-Encoding", "identity") != "identity"):
                raise ClientError("response_type_refused", response.status)
            if events:
                timer.cancel()
                timer.join()  # A stale transport callback cannot close a new read.
                remaining = max(0.001, min(timeout_s, transport_timeout_s - (time.monotonic() - started)))
                try:
                    retained_socket.settimeout(remaining)
                except OSError:
                    pass  # An already buffered complete response can own no socket.
                timer = threading.Timer(remaining, expire)
                timer.daemon = True
                timer.start()
            complete, scanned = 0, 0
            while len(raw) <= MAX_BODY:
                try:
                    chunk = response.read1(min(8192, MAX_BODY + 1 - len(raw)))
                except (OSError, http.client.HTTPException):
                    if events:
                        break
                    raise
                if not chunk:
                    break
                raw.extend(chunk)
                if events:
                    # Count frame ends that start in the new bytes or straddle
                    # the previous chunk. Over-counting only ends a read early.
                    complete += (raw.count(b"\n\n", max(0, scanned - 1)) +
                                 raw.count(b"\r\n\r\n", max(0, scanned - 3)))
                    scanned = len(raw)
                    if complete and (complete >= frames or len(raw) > MAX_BODY - 8192):
                        break  # Enough frames; or keep the complete ones within the bound.
                    if complete:
                        try:
                            retained_socket.settimeout(EVENT_IDLE_GAP_S)
                        except OSError:
                            pass  # The response already ended and released the socket.
            if events and complete:
                return response.status, bytes(raw[:MAX_BODY]), response.getheaders()
            require(len(raw) <= MAX_BODY, "response_too_large")
            if events:
                return response.status, bytes(raw), response.getheaders()
            require(response.length in (None, 0), "response_incomplete")
            return response.status, decode(raw), response.getheaders()
        except PeerError as error:
            if verified_generation is None:
                self._verified_at = None
            offered = bool(connection is not None and getattr(connection,'offered_bytes',False))
            reason = str(error)
            if not re.fullmatch(r"peer_[a-z_]{1,100}", reason):
                reason = "peer_proof_unavailable"
            print("WARN orkestr-v2-wa-adapter peer_proof_refused reason=%s offered_bytes=%d"
                  % (reason, offered), file=sys.stderr, flush=True)
            raise ClientError('peer_changed_outcome_unknown' if offered else 'peer_identity_refused',
                              outcome='unknown' if offered else 'refused') from None
        except ClientError:
            raise
        except (OSError, http.client.HTTPException, ValueError, TypeError):
            # A lost or restarted server is checked again before the next main-path read.
            if verified_generation is None:
                self._verified_at = None
            if self.peer_descriptor_path is not None and not (connection is not None and getattr(connection,'offered_bytes',False)):
                raise ClientError('peer_connection_refused',outcome='refused') from None
            raise ClientError("transport_outcome_unknown" if method == "POST" else "transport_failed") from None
        finally:
            # HTTP/1.0/Connection:close detaches the response from the connection.
            # Rejected statuses must close its unread body/socket explicitly.
            try:
                try:
                    if response is not None:
                        response.close()
                finally:
                    try:
                        if connection is not None:
                            connection.close()
                    finally:
                        if timer:
                            timer.cancel()
                            timer.join()
            finally:
                if permit is not None:
                    permit.release()

    def _health(self):
        _, value, _ = self._wire("GET", "/api/v2/health")
        require(isinstance(value, dict) and value.get("status") == "ok" and
                value.get("product") == "orkestr-v2" and value.get("fixture_mode") is False and
                isinstance(value.get("build"), dict) and
                value["build"].get("format") == "orkestr-v2-build-identity-v1" and
                value["build"].get("component") == "server" and
                value["build"].get("source_commit") == self.source, "source_mismatch")
        # Optional request fields the server accepts (its request bodies refuse
        # unknown fields, so an unadvertised field is never sent).
        features = value.get("features")
        self.features = frozenset(f for f in features if isinstance(f, str)) if isinstance(features, list) else frozenset()

    def _session(self, value):
        require(isinstance(value, dict) and value.get("owner_id") == self.owner and
                value.get("csrf_token") == self._csrf, "session_scope_mismatch")

    def login(self, mutation=True):
        """Returns the session generation; a new generation needs scope re-verification.

        A read may reuse a verification younger than READ_RECHECK_S; a mutation
        always verifies the server identity and session first."""
        with self._lock:
            if self._revoked:
                # A privileged operator may replace the protected credential file.
                # Re-read only to detect that explicit recovery; unchanged revoked
                # credentials never cause automatic re-login or replay of a mutation.
                replacement = credentials(self.credentials_path)
                fingerprint = hashlib.sha256(json.dumps(replacement, sort_keys=True).encode()).digest()
                require(self._credential_digest is not None and fingerprint != self._credential_digest,
                        "session_revoked")
                self._revoked = False
                self._cookie = self._csrf = self._verified_at = None
            if self._cookie and time.monotonic() - self._logged_in_at >= SESSION_RENEW_S:
                # Log in again while the current session is still valid.
                self._cookie = self._csrf = None
                self._verified_at = None
            if (not mutation and self._cookie and self._verified_at is not None and
                    time.monotonic() - self._verified_at < READ_RECHECK_S):
                return self.generation
            self._verified_at = None
            self._health()
            if self._cookie:
                _, value, _ = self._wire("GET", SESSION)
                self._session(value)
                self._verified_at = time.monotonic()
                return self.generation
            secret = credentials(self.credentials_path)
            self._credential_digest = hashlib.sha256(json.dumps(secret, sort_keys=True).encode()).digest()
            self._service_credentials = "service_token" in secret
            require(not self._service_credentials or self.peer_descriptor_path is not None, "service_peer_descriptor_required")
            endpoint = SERVICE_SESSION if self._service_credentials else SESSION
            _, value, headers = self._wire("POST", endpoint, secret)
            cookies = [v for k, v in headers if k.lower() == "set-cookie"]
            require(len(cookies) == 1, "session_cookie_refused")
            parsed = SimpleCookie()
            try:
                parsed.load(cookies[0])
            except http.cookies.CookieError:
                raise ClientError("session_cookie_refused") from None
            require(set(parsed) == {"orkestr_v2_session"}, "session_cookie_refused")
            cookie = parsed["orkestr_v2_session"]
            require(re.fullmatch("[0-9a-f]{64}", cookie.value) and cookie["path"] == "/api/v2" and
                    cookie["httponly"] and cookie["samesite"].lower() == "strict" and
                    not cookie["domain"] and (not self.origin.startswith("https:") or cookie["secure"]),
                    "session_cookie_refused")
            self._csrf = hashlib.sha256(f"orkestr-v2-browser-csrf-v1:{cookie.value}".encode()).hexdigest()
            try:
                self._session(value)
            except ClientError:
                self._cookie = self._csrf = None
                self._revoked = True
                raise
            self._cookie = f"orkestr_v2_session={cookie.value}"
            self.generation += 1
            self._verified_at = self._logged_in_at = time.monotonic()
            return self.generation

    def conversations_page(self, after, limit):
        """One page of the owner's conversation directory (`last_sequence` of
        each conversation) for the shared watch (conversation_watch.py).
        Read-only; the only request not pinned to one conversation."""
        require(integer(after) and type(limit) is int and 1 <= limit <= 100, "cursor_refused")
        self.login(mutation=False)
        _, value, _ = self._wire("GET", f"{CONVERSATIONS}?after={after}&limit={limit}", revoke=False)
        return value


class RustClient:
    """Conversation-pinned view of a shared owner session.

    Requests of one client (one binding) are serialized by the client's own
    lock; clients sharing a session run their requests concurrently. The
    session lock guards only the login state and (rare) login exchanges.
    Before, every request of every binding ran under the session lock, so
    one caught-up event read (up to the 5 s client deadline) froze all
    bindings: the adapter issued requests in ~5 s bursts and an owner
    message waited for several of them before its intake, Fast export and
    acceptance (live: 14 s to intake and 23 s from Fast proposal to export)."""

    def __init__(self, *, conversation_id, session=None, **session_options):
        self.session = session or RustSession(**session_options)
        self.owner, self.conversation = self.session.owner, identity(conversation_id)
        self.prefix = f"/api/v2/conversations/{self.conversation}"
        self._verified = None
        self._scope_refused = False
        self._client_lock = threading.RLock()

    @property
    def features(self):
        """Server features seen at the last identity check (empty before login)."""
        return self.session.features

    @property
    def source(self):
        """The server source commit every request is pinned to (`_health`)."""
        return self.session.source

    # Compatibility views used by diagnostics and tests.
    @property
    def _cookie(self):
        return self.session._cookie

    @property
    def _revoked(self):
        return self.session._revoked or self._scope_refused

    @_revoked.setter
    def _revoked(self, value):
        self.session._revoked = self._scope_refused = bool(value)

    @property
    def _lock(self):
        return self._client_lock

    def _wire(self, *args, **kwargs):
        return self.session._wire(*args, **kwargs)

    def ensure_login(self, mutation=True):
        with self._lock:
            require(not self._scope_refused, "conversation_scope_mismatch")
            generation = self.session.login(mutation)
            if self._verified == generation:
                return
            try:
                _, snapshot, _ = self._wire("GET", self.prefix)
                require(isinstance(snapshot, dict) and snapshot.get("conversation_id") == self.conversation,
                        "conversation_scope_mismatch")
            except ClientError as error:
                # A wrong conversation refuses only this binding, never the shared session.
                if error.code == "conversation_scope_mismatch" or error.status == 404:
                    self._scope_refused = True
                raise
            self._verified = generation

    def _path(self, method, suffix):
        require(isinstance(suffix, str) and suffix.isascii() and
                not any(c in suffix for c in "%#\\") and not any(ord(c) < 33 for c in suffix),
                "route_refused")
        path = urlsplit(suffix)
        require(not path.scheme and not path.netloc, "route_refused")
        read = {"/ledger/whatsapp-activity": (), "/ledger/whatsapp-status": (), "": ("after", "limit"), "/window": (), "/execution": ("run_id",),
                "/fast/execution": ("run_id",), "/accepted-results": ("after_sequence", "limit"),
                "/intelligence": (), "/held-inputs": ("after_sequence", "limit", "message_id"), "/window/queue": (), "/events": ("after", "limit"),
                "/timer-inputs": ("after_sequence", "limit", "include"), "/settings": ("include_goal_footer", "include_default_model"),
                "/timer-digests": ("limit",), "/posts": ("pending", "limit"),
                "/thread-ask-inputs": ("after_sequence", "limit"),
                "/ledger/whatsapp/tasks": (), "/ledger/whatsapp/goals": ()}
        payload = path.path.startswith("/payloads/") and identity(path.path[10:])
        digest_ack = (method == "POST" and path.path.startswith("/timer-digests/") and
                      path.path.endswith("/delivered") and identity(path.path[15:-10]))
        post_ack = (method == "POST" and path.path.startswith("/posts/") and
                    path.path.endswith("/delivered") and identity(path.path[7:-10]))
        steering = (method == "GET" and path.path.startswith("/steering/") and
                    re.fullmatch(r"[A-Za-z0-9:._-]{1,128}", path.path[10:]))
        # A file a Deep turn attached to its reply (reply_files.py).
        agent_attachment = (method == "GET" and path.path.startswith("/agent-attachments/") and
                            identity(path.path[19:]))
        retire = (method == "POST" and path.path.startswith("/inputs/") and path.path.endswith("/retire") and
                  identity(path.path[8:-7]))
        revision = (method == "POST" and path.path.startswith("/messages/") and path.path.endswith("/revisions") and
                    identity(path.path[10:-10]))
        require((method == "GET" and (path.path in read or payload or steering or agent_attachment)) or
                (method == "POST" and path.path == "/ledger/whatsapp/goals/commands") or
                digest_ack or post_ack or retire or revision or
                (method == "POST" and path.path in ("/messages", "/window", "/accept", "/settings/render", "/ledger/whatsapp-footer",
                                                    "/ledger/whatsapp/tasks/sources", "/ledger/whatsapp/tasks/commands",
                                                    "/ledger/whatsapp/goals/sources", "/ledger/whatsapp/goals/commands",
                                                    "/timer-outcomes", "/timer-triggers", "/steer")), "route_refused")
        try:
            query = parse_qsl(path.query, strict_parsing=True, max_num_fields=3)
        except ValueError:
            raise ClientError("query_refused") from None
        require(len(dict(query)) == len(query) and
                all(k in read.get(path.path, ()) for k, _ in query) and
                (method == "GET" or not query), "query_refused")
        for key, value in query:
            if key in ("run_id", "message_id"):
                identity(value)
            elif key in ("pending", "include_goal_footer", "include_default_model"):
                require(value == "true", "query_refused")
            elif key == "include":
                # ORK-896: task ledger system continuations with timer inputs.
                require(value == "ledger", "query_refused")
            else:
                require(value.isdecimal() and integer(int(value), 1 if key == "limit" else 0) and
                        (key != "limit" or int(value) <= 100), "query_refused")
        return self.prefix + suffix

    def request(self, method, suffix, body=None, allowed=(200,)):
        with self._lock:
            path = self._path(method, suffix)
            require((method == "GET" and body is None) or (method == "POST" and isinstance(body, dict)),
                    "request_shape_refused")
            require(urlsplit(suffix).path != "/events", "use_read_events")
            self.ensure_login(mutation=method != "GET")
            status, value, _ = self._wire(method, path, body, allowed)
            return status, self._scoped_response(value)

    def _scoped_response(self, value):
        if isinstance(value, dict):
            require(value.get("conversation_id", self.conversation) == self.conversation and
                    value.get("owner_id", self.owner) == self.owner, "response_scope_mismatch")
        return value

    def read_whatsapp_ledger_hint(self, suffix, timeout_s):
        """A background hint can use an already verified session without renewing it."""
        require(suffix in ("/ledger/whatsapp/tasks", "/ledger/whatsapp/goals",
                           "/settings?include_goal_footer=true"), "route_refused")
        generation = self._verified
        require(generation is not None and not self._scope_refused, "conversation_scope_unverified")
        allowed = (200, 403, 404, 409) if suffix == "/ledger/whatsapp/goals" else (200,)
        status, value, _ = self._wire("GET", self._path("GET", suffix), allowed=allowed,
                                      timeout_s=min(timeout_s, self.session.timeout_s),
                                      revoke=False, verified_generation=generation)
        return status, self._scoped_response(value)

    def import_attachments(self, request):
        """Copy staged V1 bytes into this conversation's attachment store (idempotent by request_key)."""
        require(isinstance(request, dict) and set(request) == {"request_key", "source", "target_manifest", "mapping"},
                "request_shape_refused")
        target = request["target_manifest"]
        require(isinstance(target, dict) and target.get("owner_id") == self.owner and
                target.get("conversation_id") == self.conversation, "attachment_scope_refused")
        with self._lock:
            self.ensure_login()
            _, value, _ = self._wire("POST", self.prefix + "/attachment-imports", request, (200,),
                                     max_request=ATTACHMENT_MAX_JSON, timeout_s=60)
        require(isinstance(value, dict) and value.get("manifest") == target and
                value.get("mapping") == request["mapping"] and
                value.get("source_manifest_id") == request["source"]["manifest"]["manifest_id"],
                "attachment_receipt_mismatch")
        identity(value.get("import_id"))
        return value

    def read_events(self, after, maximum=100, timeout_s=None):
        require(integer(after) and type(maximum) is int and 1 <= maximum <= 100, "cursor_refused")
        require(timeout_s is None or (type(timeout_s) in (int, float) and 0 < timeout_s <= 20),
                "event_deadline_refused")
        with self._lock:
            self.ensure_login(mutation=False)
            _, raw, _ = self._wire("GET", f"{self.prefix}/events?after={after}&limit={maximum}",
                                   events=True, timeout_s=None if timeout_s is None else min(timeout_s, self.session.timeout_s),
                                   frames=maximum)
        events, cursor = [], after
        for frame in raw.replace(b"\r\n", b"\n").split(b"\n\n")[:-1]:
            fields = {}
            for line in frame.split(b"\n"):
                if line.startswith(b":") or not line:
                    continue
                key, separator, value = line.partition(b":")
                require(separator and key not in fields, "event_frame_refused")
                fields[key] = value.removeprefix(b" ")
            if not fields:
                continue
            require(fields.get(b"event") not in (b"session_expired", b"resync_required"), "events_resync_required")
            value = decode(fields.get(b"data", b""))
            require(isinstance(value, dict) and integer(value.get("sequence"), cursor + 1) and
                    fields.get(b"id") == str(value["sequence"]).encode() and
                    value.get("owner_id") == self.owner and value.get("aggregate_id") == self.conversation,
                    "event_scope_mismatch")
            cursor = value["sequence"]
            events.append(value)
            if len(events) == maximum:
                break
        return events

    def window_request(self, intake, input_request_key, request_key, current_window):
        require(isinstance(intake, dict) and intake.get("status") == "accepted" and
                integer(intake.get("sequence"), 1), "intake_refused")
        identity(intake.get("message_id"))
        identity(intake.get("event_id"))
        require(all(isinstance(k, str) and re.fullmatch(r"[A-Za-z0-9_.:-]{1,128}", k)
                    for k in (input_request_key, request_key)), "request_key_refused")
        current = current_window
        if current is not None:
            require(isinstance(current, dict) and current.get("conversation_id") == self.conversation and
                    current.get("state") in ("active", "closed") and integer(current.get("generation"), 1) and
                    current.get("limits") == LIMITS and integer(current.get("opened_at_ms")) and
                    integer(current.get("work_deadline_ms")) and
                    870000 <= current["work_deadline_ms"] - current["opened_at_ms"] <= 14370000 and
                    current.get("expires_at_ms") == current["work_deadline_ms"] + 30000, "window_refused")
            identity(current.get("window_id"))
        return dict(request_key=request_key, input_message_id=intake["message_id"],
                    input_event_id=intake["event_id"], input_request_key=input_request_key,
                    expected_generation=0 if current is None else current["generation"],
                    window_id=current["window_id"] if current and current["state"] == "active" else None,
                    predecessor_window_id=current["window_id"] if current and current["state"] == "closed" else None)

    def matching_run_ids(self, events, intake):
        """Evidence only: caller must still select the exact Deep/Fast role endpoint."""
        message, event = identity(intake.get("message_id")), identity(intake.get("event_id"))
        runs = set()
        require(isinstance(events, list) and len(events) <= 100, "event_bound_refused")
        for value in events:
            require(value.get("owner_id") == self.owner and value.get("aggregate_id") == self.conversation,
                    "event_scope_mismatch")
            if value.get("source_message_id") != message or value.get("source_event_id") != event:
                continue
            payload = value.get("payload_ref_or_safe_payload", {})
            if payload.get("kind") == "provider_observed" and value.get("schema_version") in (5, 8):
                runs.add(identity(payload.get("run_id")))
        return sorted(runs)
