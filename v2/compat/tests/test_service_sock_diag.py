"""INET_DIAG wire format and the exact client/peer proof inputs."""
import errno
from pathlib import Path
import socket
import struct
import sys
import time
from types import SimpleNamespace
import unittest
from unittest.mock import MagicMock, patch

sys.path.insert(0, str(Path(__file__).parents[1]))
from v1_runtime import service_peer


LOCAL = ('127.0.0.1', 12345)
REMOTE = ('127.0.0.1', 54321)
CLIENT_INODE = 123456
CORE_UID = 62121
CORE_INODE = 654321
PORT_ID = 4000


def tuple_bytes(local, remote):
    v4 = b'\x7f\x00\x00\x01' + bytes(12)
    return struct.pack('!HH', local[1], remote[1]) + v4 + v4


def row(local, remote, uid, inode, *, state=1, family=2, interface=0):
    # inet_diag_msg, including non-zero cookie and queue fields ahead of the
    # UID/inode to catch accidental reads at the wrong offset.
    return (struct.pack('BBBB', family, state, 0, 0) + tuple_bytes(local, remote)
            + struct.pack('=8I', interface, 55, 66, 77, 88, 99, uid, inode))


class SockDiagTests(unittest.TestCase):
    def setUp(self):
        self.diag = MagicMock()
        self.diag.getsockname.return_value = (PORT_ID, 0)
        self.diag.sendto.side_effect = lambda data, _address: len(data)
        self.deadline = time.monotonic() + 10
        self.client = row(LOCAL, REMOTE, 0, CLIENT_INODE)
        self.core = row(REMOTE, LOCAL, CORE_UID, CORE_INODE)
        self.proc = self.enterContext(patch.object(service_peer, '_proc_tcp_peer', return_value=CORE_INODE))
        self.open = self.enterContext(patch.object(service_peer.socket, 'socket', return_value=self.diag))

    def datagram(self, seq, payload, *, kind=20, flags=0, recv_flags=0, sender=(0, 0), pid=PORT_ID):
        data = struct.pack('=IHHII', 16 + len(payload), kind, flags, seq, pid) + payload
        return data, [], recv_flags, sender

    def error(self, seq, code):
        sent = self.diag.sendto.call_args.args[0]
        return self.datagram(seq, struct.pack('=i', -code) + sent, kind=2)

    def lookup(self):
        return service_peer._tcp_peer_inode(LOCAL, REMOTE, CLIENT_INODE, CORE_UID, self.deadline)

    def test_exact_requests_in_both_directions_and_parse_uid_and_inode(self):
        self.diag.recvmsg.side_effect = (self.datagram(1, self.client), self.datagram(2, self.core))
        self.assertEqual(self.lookup(), CORE_INODE)
        self.open.assert_called_once_with(socket.AF_NETLINK, socket.SOCK_RAW, 4)
        self.diag.bind.assert_called_once_with((0, 0))
        requests = self.diag.sendto.call_args_list
        self.assertEqual(len(requests), 2)
        for seq, (call, (local, remote)) in enumerate(zip(requests, ((LOCAL, REMOTE), (REMOTE, LOCAL))), 1):
            expected = (struct.pack('=IHHIIBBBBI', 72, 20, 1, seq, PORT_ID, 2, 6, 0, 0, 2)
                        + tuple_bytes(local, remote) + struct.pack('=III', 0, 0xffffffff, 0xffffffff))
            self.assertEqual(call.args, (expected, (0, 0)))
        self.proc.assert_not_called()

    def test_wrong_client_inode_and_wrong_core_uid(self):
        self.diag.recvmsg.side_effect = (
            self.datagram(1, row(LOCAL, REMOTE, 0, CLIENT_INODE + 1)),
            self.datagram(1, self.client),
            self.datagram(2, row(REMOTE, LOCAL, CORE_UID + 1, CORE_INODE)),
        )
        self.assertIsNone(self.lookup())
        self.assertIsNone(self.lookup())
        self.assertEqual(self.diag.sendto.call_count, 3)
        self.proc.assert_not_called()

    def test_binding_refuses_wrong_core_uid_and_an_inode_core_does_not_hold(self):
        core_pid = 42
        binding = service_peer.Binding.__new__(service_peer.Binding)
        binding.value = {'endpoint': {'port': REMOTE[1]}, 'core': {'pid': core_pid, 'uid': CORE_UID}}
        binding.deadline = self.deadline
        sock = MagicMock()
        sock.fileno.return_value = 10
        sock.getsockname.return_value = LOCAL
        sock.getpeername.return_value = REMOTE
        for uid, inode in ((CORE_UID + 1, CORE_INODE), (CORE_UID, CORE_INODE + 1)):
            with self.subTest(uid=uid, inode=inode):
                self.diag.recvmsg.side_effect = (
                    self.datagram(1, self.client), self.datagram(2, row(REMOTE, LOCAL, uid, inode)))
                with (patch.object(binding, 'actors') as actors,
                      patch.object(binding, '_owns_socket', side_effect=lambda pid, fd_inode:
                                   (pid, fd_inode) == (core_pid, CORE_INODE)) as owns,
                      patch.object(service_peer.os, 'fstat', return_value=SimpleNamespace(st_ino=CLIENT_INODE)),
                      self.assertRaisesRegex(service_peer.PeerError, 'peer_accepted_socket_not_original_core')):
                    binding.verify(sock)
                actors.assert_called_once_with()
                if uid == CORE_UID:
                    owns.assert_called_once_with(core_pid, inode)
                else:
                    owns.assert_not_called()
        self.proc.assert_not_called()

    def test_non_established_client_row_does_not_probe_support_or_fall_back(self):
        self.diag.recvmsg.side_effect = (
            self.datagram(1, row(LOCAL, REMOTE, 0, CLIENT_INODE, state=10)),
            self.datagram(2, struct.pack('=i', -errno.ENOENT), kind=3, flags=2),
        )
        self.assertIsNone(self.lookup())
        self.diag.sendto.assert_called_once()
        self.proc.assert_not_called()

    def test_missing_reverse_row_and_backlog_inode_never_fall_back(self):
        self.diag.recvmsg.side_effect = lambda _size: (
            self.datagram(1, self.client) if self.diag.sendto.call_count == 1
            else self.error(2, errno.ENOENT))
        self.assertIsNone(self.lookup())
        self.diag.recvmsg.side_effect = (
            self.datagram(1, self.client),
            self.datagram(2, row(REMOTE, LOCAL, CORE_UID, CORE_INODE, state=10)),
            self.datagram(1, self.client),
            self.datagram(2, row(REMOTE, LOCAL, CORE_UID, 0)),
        )
        self.assertIsNone(self.lookup())
        self.assertIsNone(self.lookup())
        self.proc.assert_not_called()

    def test_missing_client_row_only_falls_back_when_handler_is_absent(self):
        for status in (0, -errno.ENOENT):
            with self.subTest(status=status):
                self.diag.sendto.reset_mock()
                self.diag.recvmsg.side_effect = lambda _size: (
                    self.error(1, errno.ENOENT) if self.diag.sendto.call_count == 1 else
                    self.datagram(2, struct.pack('=i', status), kind=3, flags=2))
                self.assertEqual(self.lookup(), CORE_INODE if status else None)
                if not status:
                    self.proc.assert_not_called()
        self.proc.assert_called_once_with(LOCAL, REMOTE, CLIENT_INODE, CORE_UID)

    def test_only_unsupported_socket_creation_can_fall_back(self):
        self.open.side_effect = OSError(errno.EPROTONOSUPPORT, 'protocol unavailable')
        self.assertEqual(self.lookup(), CORE_INODE)
        self.proc.assert_called_once_with(LOCAL, REMOTE, CLIENT_INODE, CORE_UID)
        self.proc.reset_mock()
        self.open.side_effect = PermissionError(errno.EACCES, 'permission denied')
        with self.assertRaises(PermissionError):
            self.lookup()
        self.proc.assert_not_called()

    def test_netlink_error_refuses_proof_without_proc(self):
        self.diag.recvmsg.side_effect = lambda _size: self.error(1, errno.EPERM)
        with self.assertRaisesRegex(service_peer.PeerError, 'peer_kernel_proof_unavailable'):
            self.lookup()
        self.proc.assert_not_called()

    def test_incomplete_or_unexpected_replies_refuse_proof(self):
        valid = self.datagram(2, self.core)
        for reply in (
            self.datagram(2, b''),
            self.datagram(2, self.core[:-1]),
            (valid[0][:-1], *valid[1:]),
            (valid[0] * 2, *valid[1:]),
            self.datagram(1, self.core),
            self.datagram(2, self.core, pid=PORT_ID + 1),
            self.datagram(2, self.core, sender=(42, 0)),
            self.datagram(2, self.core, recv_flags=socket.MSG_TRUNC),
            self.datagram(2, self.core, flags=2),
            self.datagram(2, self.client),
            self.datagram(2, row(REMOTE, LOCAL, CORE_UID, CORE_INODE, family=10)),
            self.datagram(2, row(REMOTE, LOCAL, CORE_UID, CORE_INODE, interface=1)),
        ):
            with self.subTest(reply=reply):
                self.diag.recvmsg.side_effect = (self.datagram(1, self.client), reply)
                with self.assertRaisesRegex(service_peer.PeerError, 'peer_kernel_proof_unavailable'):
                    self.lookup()
        self.proc.assert_not_called()

    def test_expired_budget_prevents_netlink_io(self):
        self.deadline = time.monotonic() - 1
        with self.assertRaisesRegex(service_peer.PeerError, 'peer_proof_deadline_expired'):
            self.lookup()
        self.diag.sendto.assert_not_called()
        self.proc.assert_not_called()

    def test_unavailable_reply_after_deadline_cannot_start_proc_scan(self):
        now = self.deadline - 1

        def receive(_size):
            nonlocal now
            if self.diag.sendto.call_count == 1:
                return self.error(1, errno.ENOENT)
            now = self.deadline
            return self.datagram(2, struct.pack('=i', -errno.ENOENT), kind=3, flags=2)

        self.diag.recvmsg.side_effect = receive
        with (patch.object(service_peer.time, 'monotonic', side_effect=lambda: now),
              self.assertRaisesRegex(service_peer.PeerError, 'peer_proof_deadline_expired')):
            self.lookup()
        self.proc.assert_not_called()


if __name__ == '__main__':
    unittest.main()
