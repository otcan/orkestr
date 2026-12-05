"""Split-identity HTTP fixture with a separately stoppable Root manager."""
from contextlib import closing, contextmanager, ExitStack, suppress
import json
import os
from pathlib import Path
import signal
import socket
import struct
import sqlite3
import subprocess
import sys
import time

from identity_split_host_http import HostRehearsal
from identity_split_service_http import GID, ROOT, exists, wait
from codex_bounded.trust import belongs, process
from owned_native_probe import descendants


def kill_fixture_tree(child):
    """Last-resort cleanup confined to the original Root fixture process tree."""
    if child.poll() is not None:
        return
    root = process(child.pid)
    assert root["ppid"] == os.getpid()
    child.send_signal(signal.SIGSTOP)
    with ExitStack() as descriptors:
        for pid in descendants(child.pid):
            with suppress(ProcessLookupError):
                fd = os.pidfd_open(pid)
                descriptors.callback(os.close, fd)
                if belongs(pid, root):
                    signal.pidfd_send_signal(fd, signal.SIGKILL)
    child.kill()
    child.wait(timeout=5)


class StallService(HostRehearsal):
    def __init__(self, binary, scenario):
        self.scenario = scenario
        self.direct_listener = None
        self.direct_deliveries = []
        self.manager_process = None
        self.manager_log = None
        try:
            super().__init__(binary)
        except BaseException:
            if hasattr(self, "fixture"):
                self.fixture.close()
            raise

    def configure_host_native(self):
        super().configure_host_native()
        generated = self.fixture.root / "synthetic-managed-host.c"
        source = generated.read_text()
        start = source.index("    if (argc != 4")
        end = source.index("#ifdef ORKESTR_TEST_AUTHORITY_CORE", start)
        source = source[:start] + "    mcp_configuration(argc, argv);\n" + source[end:]
        source = source.replace("int main(int argc, char **argv) {",
                                '#include "managed_mcp_native.h"\n#include "root_stall_native.h"\n'
                                'int main(int argc, char **argv) {')
        source = source.replace("alarm(90)", "alarm(160)").replace("time(NULL) + 60", "time(NULL) + 150")
        start = source.index('            const char *text = strstr(line, "synthetic ordinary HTTP input");')
        end = source.index("            ++turns;", start)
        source = source[:start] + '''            int resuming = strstr(line, "Continue the interrupted owner turn from the saved conversation.") != NULL;
            int original = strstr(line, "synthetic ordinary HTTP input") != NULL;
            if (!ready || !strstr(line, native) || (instance == 1 ? (!original || resuming) : (!resuming || original))) return 36;
            int input = 1;
''' + source[end:]
        source = source.replace('            record("turn", input, 0);', '''            int direct = !access("execute-direct", F_OK);
            int progress = !access("emit-progress", F_OK);
            record("turn", input, resuming);
            if (resuming && !direct) isolate_continuation();''')
        # The safe original publishes no progress or final. The separate
        # ambiguity case emits progress with no terminal observation.
        source = source.replace('            printf("{\\"method\\":\\"item/agentMessage/delta\\"',
                                '            if (resuming || progress) printf("{\\"method\\":\\"item/agentMessage/delta\\"')
        source = source.replace("synthetic %s progress", "synthetic %s answer")
        source = source.replace("            char mode[32];", r'''            if (direct) {
                direct_send();
                record("direct-send", input, resuming);
            }
            if (!resuming && !access("execute-effect", F_OK))
                mcp_request("orkestr_desk_login", "{\"operation_id\":\"synthetic-login\"}", input);
            char mode[32];''')
        # After the continuation seccomp filter the native cannot open files.
        # It holds on the release marker and completes over the protocol pipe.
        source = source.replace('char mode[32]; read_fixed("mode", mode, sizeof(mode));',
                                'char mode[32] = "hold"; if (!resuming) read_fixed("mode", mode, sizeof(mode));')
        generated.write_text(source)
        native = self.package.root / "native"
        subprocess.run(["/usr/bin/cc", "-std=c11", "-O2", "-Wall", "-Wextra", "-Werror",
                        "-I", str(ROOT / "v2/tests"),
                        "-DORKESTR_TEST_AUTHORITY_CORE=" + json.dumps(str(self.package.data / "core.sqlite3")),
                        str(generated), "-o", str(native)],
                       env={"PATH": "/usr/bin:/bin"}, check=True, timeout=15)
        os.chown(native, 0, GID)
        native.chmod(0o550)

    def initialize_core(self):
        super().initialize_core()
        self.fixture.write_private(self.mapped / "mode", b"hold")
        service = self.package.root / "service.json"
        value = json.loads(service.read_text())
        value["managed_operations"] = True
        self.effect_log = self.fixture.root / "effects"
        if self.scenario == "resume":
            attach = self.fixture.root / "native-attach"
            attach.mkdir(mode=0o755)
            attach.chmod(0o755)
            self.attach_record = attach / f"{self.conversation}.json"
            beta = self.package.root / "beta.json"
            config = json.loads(beta.read_text())
            config["native_attach_dir"] = str(attach)
            beta.write_text(json.dumps(config))
        if self.scenario == "ambiguous":
            self.fixture.write_private(self.mapped / "emit-progress", b"")
        if self.scenario == "direct":
            self.fixture.write_private(self.mapped / "execute-direct", b"")
            self.direct_listener = socket.socket(socket.AF_UNIX)
            endpoint = self.mapped / "delivery.sock"
            self.direct_listener.bind(str(endpoint))
            os.chown(endpoint, self.package.executor_uid, self.package.executor_gid)
            endpoint.chmod(0o600)
            self.direct_listener.listen()
            self.direct_listener.setblocking(False)
        if self.scenario == "effect":
            self.fixture.write_private(self.mapped / "execute-effect", b"")
            helper = self.fixture.root / "synthetic-desk-helper"
            helper.write_text("#!/usr/bin/python3 -B\nfrom pathlib import Path\n"
                              f"with Path({str(self.effect_log)!r}).open('a') as log:\n"
                              "    log.write('synthetic-login\\n')\n")
            helper.chmod(0o550)
            operations = self.fixture.root / "desk-operations.json"
            operations.write_text(json.dumps({
                "format": "orkestr-desk-operations-v1",
                "operations": {"synthetic-login": {
                    "helper": str(helper), "sha256": self.digest(helper),
                    "conversation_id": self.conversation, "desk": "synthetic-desk",
                    "site": "example.invalid", "duration_ms": 10000}},
            }))
            operations.chmod(0o440)
            value["desk_login"] = {"path": str(operations), "sha256": self.digest(operations)}
        service.write_text(json.dumps(value))
        self.refresh_manifest()

    def read_direct_delivery(self):
        if self.direct_listener is None:
            return False
        try:
            connection, _ = self.direct_listener.accept()
        except BlockingIOError:
            return False
        with connection:
            connection.settimeout(3)
            credentials = connection.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, struct.calcsize("3i"))
            pid, uid, _ = struct.unpack("3i", credentials)
            assert uid == self.package.executor_uid and pid in descendants(self.manager_process.pid)
            with connection.makefile("rb") as stream:
                text = stream.readline(128).decode().rstrip("\n")
            assert text == "synthetic-root-stall:direct answer", text
            self.direct_deliveries.append(text)
            connection.sendall(b"1")
        return True

    def hold_dispatch(self, original):
        now = time.time_ns() // 1_000_000
        self.attach_record.write_text(json.dumps({
            "format": "orkestr-native-attach-hold-v1", "conversation_id": self.conversation,
            "session_id": original["session_id"], "native_session_id": original["native_session_id"],
            "provider": "codex", "binding_generation": original["binding_generation"],
            "holder_pid": os.getpid(), "acquired_at_ms": now, "renewed_at_ms": now,
            "expires_at_ms": now + 120_000,
        }))
        self.attach_record.chmod(0o644)

    def attest_fixture_profile(self, window, event):
        # The existing Store test control is compiled only in the fixture
        # server. This marker grants nothing in the ordinary server build.
        with closing(sqlite3.connect(self.package.data / "core.sqlite3")) as db, db:
            changed = db.execute(
                "UPDATE execution_window_inputs SET receipt_json=json_set(receipt_json,'$.manager_stall_fixture',1) "
                "WHERE window_id=? AND event_id=?", (window, event),
            ).rowcount
            assert changed == 1

    def start_manager(self, label):
        assert self.manager_process is None
        self.peer_path = self.package.control.parent / "service-peer.json"
        self.manager_log = self.fixture.root / f"{label}.log"
        with self.manager_log.open("xb") as log:
            self.manager_process = subprocess.Popen(
                [sys.executable, "-I", "-S", "-B", str(Path(__file__).with_name("root_stall_manager.py")),
                 str(self.package.root), self.manifest],
                env={"PATH": "/usr/bin:/bin", "PYTHONDONTWRITEBYTECODE": "1"},
                cwd="/", stdin=subprocess.DEVNULL, stdout=log, stderr=log,
            )

        def published():
            assert self.manager_process.poll() is None, self.manager_log.read_text()
            if self.peer_path.exists():
                peer = json.loads(self.peer_path.read_text())
                assert peer["manager"]["pid"] == self.manager_process.pid and exists(peer["core"]), peer
                return peer
            return None

        self.peer = wait(published, "Root manager did not publish its owned Core", seconds=25)

    @contextmanager
    def pause_manager(self):
        child = self.manager_process
        assert child.poll() is None and exists(self.peer["manager"])
        child.send_signal(signal.SIGSTOP)
        try:
            def stopped():
                assert child.poll() is None
                status = Path("/proc", str(child.pid), "status").read_text()
                return any(line.split()[1] == "T" for line in status.splitlines()
                           if line.startswith("State:"))
            wait(stopped, "Root manager did not enter the stopped state")
            yield
            assert stopped(), "Root resumed before the end of the stall"
        finally:
            child.send_signal(signal.SIGCONT)

    def stop_manager(self):
        if self.manager_process is None:
            return
        child = self.manager_process
        owned = []
        if child.poll() is None:
            owned = [identity for pid in descendants(child.pid) if (identity := process(pid))]
        child.send_signal(signal.SIGTERM)
        try:
            status = child.wait(timeout=45)
        except subprocess.TimeoutExpired:
            kill_fixture_tree(child)
            raise
        finally:
            self.manager_process = None
        wait(lambda: not any(map(exists, owned)), "original fixture descendants remained after shutdown",
             seconds=5)
        if hasattr(self, "peer"):
            assert not exists(self.peer["core"]), self.peer["core"]
        assert not self.package.control.exists()
        assert not self.package.endpoint.exists()
        assert status == 0, self.manager_log.read_text()

    def close(self):
        if self.direct_listener is not None:
            self.direct_listener.close()
        try:
            self.stop_manager()
        finally:
            super().close()

    def rows(self, query, args=(), *, manager=False):
        db = self.package.ledger_directory / "budget.sqlite3" if manager else self.package.data / "core.sqlite3"
        with closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True)) as connection:
            connection.row_factory = sqlite3.Row
            return [dict(row) for row in connection.execute(query, args)]
