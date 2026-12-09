"""The delegated adapter (v2/compat/v1_runtime) with a SYNTHETIC Core, for
e2e-delegated-reply.mjs. Not a provider run: the Core side is the adapter's
own test peer (tests/test_single_agent.SingleIntakePeer) plus agent
attachment manifests; the adapter side is real: its HTTP server, ledger,
worker, reply_files (markers -> descriptors only for files Core lists for
THIS conversation and whose delivery copy matches the digest) and the
thread-scoped download route.

Run from the repository root:
  python3 -B examples/mcp-file-download/delegated_reply_adapter.py <size-bytes>

Prints one JSON line {port, token, remote, otherRemote, files} and then
completes each Deep run with the next scripted reply, in order:
  "file"       the report (attached with a marker; Core lists it)
  "unverified" a marker whose manifest Core does not know
  "text"       plain text
  "corrupt"    another file, attached; corrupted on {"cmd":"corrupt"}
  "oversize"   a file over the bridge's 10 MiB limit (attached)
Commands on stdin (one JSON per line): corrupt, revoke, exports, relay_ack
(acknowledge, through the adapter's own mirror-acks route, every listed
assistant export V1 left to the WhatsApp relay - the group copies of
V1-local replies - as the relay would after sending; SIMULATED relay).
EOF stops.
"""
import copy
import hashlib
import http.client
import json
import os
import sys
import tempfile
import threading
import time
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT))

from v2.compat.v1_runtime import reply_files  # noqa: E402
from v2.compat.v1_runtime.registry import Registry  # noqa: E402
from v2.compat.v1_runtime.rust_client import ClientError  # noqa: E402
from v2.compat.v1_runtime.server import Server  # noqa: E402
from v2.compat.v1_runtime.worker import Worker  # noqa: E402
from v2.compat.v1_runtime.tests import intake_fixture as fixture  # noqa: E402
from v2.compat.v1_runtime.tests.test_single_agent import SingleIntakePeer  # noqa: E402

CONVERSATION = fixture.IntakePeer.conversation


def synthetic(size, seed):
    out, block = bytearray(), 0
    while len(out) < size:
        out += hashlib.sha256(("%s-%d" % (seed, block)).encode()).digest()
        block += 1
    return bytes(out[:size])


def main():
    size = int(sys.argv[1])
    temp = tempfile.TemporaryDirectory()
    base = Path(temp.name)
    bindings, ledgers, exports = base / "bindings", base / "ledgers", base / "core-exports"
    for d in (bindings, ledgers):
        d.mkdir(mode=0o700)
    (exports / CONVERSATION).mkdir(parents=True)
    os.environ[reply_files.EXPORT_DIR_ENV] = str(exports)

    files = {}
    def add(key, name, media, data):
        manifest, reference = str(uuid.uuid4()), str(uuid.uuid4())
        sha = hashlib.sha256(data).hexdigest()
        (exports / CONVERSATION / (sha + ".bin")).write_bytes(data)
        files[key] = dict(manifest=manifest, reference=reference, name=name, media=media, size=len(data), sha256=sha)
    add("file", "report.pdf", "application/pdf", b"%PDF-1.7\n" + synthetic(size - 9, "report"))
    add("corrupt", "notes.txt", "text/plain", synthetic(300_000, "notes"))
    add("oversize", "huge.bin", "application/octet-stream", synthetic(10 * 1024 * 1024 + 1, "huge"))
    manifests = {f["manifest"]: dict(schema_version=1, manifest_id=f["manifest"], owner_id=fixture.IntakePeer.owner,
                                     conversation_id=CONVERSATION, references=[dict(
                                         reference_id=f["reference"], message_id=None, filename=f["name"], media_type=f["media"],
                                         byte_length=f["size"], sha256=f["sha256"], state="available")])
                 for f in files.values()}

    class Peer(SingleIntakePeer):
        def request(self, method, route, body=None, allowed=(200,)):
            if method == "GET" and route.startswith("/agent-attachments/"):
                value = manifests.get(route.rsplit("/", 1)[1])
                if value is None:
                    raise ClientError("unexpected_status", 404)
                return 200, copy.deepcopy(value)
            return super().request(method, route, body, allowed)

    def marker(f):
        return '[orkestr-attachment manifest=%s reference=%s name="%s"]' % (f["manifest"], f["reference"], f["name"])
    script = [
        "Here is the report.\n\n" + marker(files["file"]),
        "I tried to attach it.\n\n" + marker(dict(files["file"], manifest=str(uuid.uuid4()))),
        "Just text, no file.",
        "Notes attached.\n\n" + marker(files["corrupt"]),
        "The full dump.\n\n" + marker(files["oversize"]),
    ]

    remote, other = str(uuid.uuid4()), str(uuid.uuid4())
    def doc(remote_id, public, revoked=False):
        return dict(conversation_id=CONVERSATION if remote_id == remote else str(uuid.uuid4()), remote_thread_id=remote_id,
                    public_thread_id=public, chat_id="group-1" if remote_id == remote else "group-2", account_id="account", allowed_principals=["owner"],
                    excluded_public_ids=[], automatic_accept_roles=["fast", "deep"], outbound_role="deep", enabled=True,
                    revoked=revoked, progress_updates=False, attachments=True, max_outstanding_inputs=32)
    def write(value):
        p = bindings / (value["remote_thread_id"] + ".json")
        p.write_text(json.dumps(value))
        p.chmod(0o600)
    write(doc(remote, "delegated"))
    write(doc(other, "other-thread"))
    token = uuid.uuid4().hex + uuid.uuid4().hex
    config = dict(listen_port=0, token=token, expected_owner=fixture.IntakePeer.owner, bindings_dir=str(bindings), ledger_dir=str(ledgers))
    registry = Registry(config, lambda conversation: None, workers=False)
    registry.reload()
    server = Server(config, registry)
    # Count the download route's answers per attachment id (the route itself is unchanged).
    served = {}
    original = server.RequestHandlerClass.reply_file
    def counted(handler, remote_id, attachment_id, query):
        served[attachment_id] = served.get(attachment_id, 0) + 1
        return original(handler, remote_id, attachment_id, query)
    server.RequestHandlerClass.reply_file = counted
    threading.Thread(target=server.serve_forever, daemon=True).start()

    peer = Peer()
    ledger = registry.get(remote).ledger
    worker = Worker(peer, ledger)
    worker.fast_reply_policy, worker.web_mirror, worker.attachments = "disabled", False, True
    lock, stop, handled = threading.Lock(), threading.Event(), []

    def loop():
        while not stop.is_set():
            with lock:
                worker._timers_checked = worker._posts_checked = worker._digest_checked = time.monotonic()
                try:
                    worker.run_once(fixture.Stop())
                except Exception as error:  # keep serving; report once
                    sys.stderr.write("worker: %r\n" % (error,))
                for key, run in sorted(peer.runs.items(), key=lambda item: item[0]):
                    if key[1] != "deep" or run["run_id"] in handled or not run.get("acceptance_candidate"):
                        continue
                    text = script[len(handled)] if len(handled) < len(script) else "Done."
                    handled.append(run["run_id"])
                    peer.texts[run["run_id"]] = text
                    run["phase"] = "awaiting_acceptance"
                    peer.request("POST", "/accept", body={
                        "run_id": run["run_id"], "completion_event_id": run["acceptance_candidate"]["completion_event_id"],
                        "expected_revision": peer.revision, "request_key": "synthetic-core-accept-%d" % len(handled)})
            stop.wait(0.1)
    threading.Thread(target=loop, daemon=True).start()

    print(json.dumps(dict(port=server.server_port, token=token, remote=remote, otherRemote=other,
                          files={k: dict(reference=f["reference"], size=f["size"], sha256=f["sha256"], name=f["name"]) for k, f in files.items()})),
          flush=True)
    for line in sys.stdin:
        command = json.loads(line).get("cmd")
        if command == "corrupt":
            f = files["corrupt"]
            path = exports / CONVERSATION / (f["sha256"] + ".bin")
            data = bytearray(path.read_bytes())
            data[1000] ^= 0xFF
            path.write_bytes(bytes(data))
            print(json.dumps(dict(ok=True, cmd=command)), flush=True)
        elif command == "revoke":
            write(doc(remote, "delegated", revoked=True))
            registry.reload()
            print(json.dumps(dict(ok=True, cmd=command, state=registry.get(remote).state)), flush=True)
        elif command == "relay_ack":
            def call(method, route, body=None):
                c = http.client.HTTPConnection("127.0.0.1", server.server_port, timeout=10)
                c.request(method, route, None if body is None else json.dumps(body),
                          {"Authorization": "Bearer " + token, "Content-Type": "application/json"})
                r = c.getresponse()
                value = json.loads(r.read() or b"{}")
                c.close()
                return r.status, value
            _, listing = call("GET", "/threads/%s/messages?limit=100" % remote)
            parents = {m["id"]: m for m in listing.get("messages", []) if m.get("role") == "user"}
            results = []
            for m in listing.get("messages", []):
                parent = parents.get(m.get("parentMessageId"))
                if m.get("role") != "assistant" or not parent or parent.get("origin") == "v1_local":
                    continue
                status, value = call("POST", "/threads/%s/mirror-acks" % remote, dict(
                    remoteMessageId=m["id"], parentPublicMessageId=parent.get("publicMessageId"), localMessageId="relay-" + m["id"],
                    publicThreadId="delegated", outcome="delivered", outboxJobId="relay-job", connectorMessageIds=["wa-synthetic"]))
                results.append(status)
            print(json.dumps(dict(ok=True, cmd=command, acks=results)), flush=True)
        elif command == "exports":
            with lock:
                finals = [m for m in ledger.messages() if m["role"] == "assistant"]
            print(json.dumps(dict(ok=True, cmd=command, count=len(finals), handled=len(handled), served=served)), flush=True)
    stop.set()
    server.shutdown()
    server.server_close()
    temp.cleanup()


if __name__ == "__main__":
    main()
