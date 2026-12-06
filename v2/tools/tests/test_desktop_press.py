"""Click hold of the native desktop controller; no test connects to a real desk."""
import hashlib
import importlib.util
import json
from pathlib import Path
import signal
import socket
import struct
import tempfile
import threading
import unittest
import unittest.mock
from unittest.mock import patch
import uuid

BASE = Path(__file__).resolve().parents[1]


def load(name):
    spec = importlib.util.spec_from_file_location(name, BASE / (name + '.py'))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def recording_desktop(module, budget=8):
    """A Desktop whose real write path sends into a recording socket."""
    desktop = object.__new__(module.Desktop)
    desktop.width, desktop.height, desktop.deadline = 100, 80, module.time.monotonic() + budget
    events, timeouts = [], []
    desktop.socket = unittest.mock.Mock()
    desktop.socket.settimeout.side_effect = timeouts.append
    desktop.socket.sendall.side_effect = lambda data: events.append(
        (module.time.monotonic(), struct.unpack('>BBHH', data)))
    return desktop, events, timeouts


def frames(events):
    return [event for _, event in events]


class PressTests(unittest.TestCase):
    def setUp(self):
        self.module = load('desktop_framebuffer')
        self.mask = signal.pthread_sigmask(signal.SIG_BLOCK, set())

    def tearDown(self):
        # The click restores the signal mask it found.
        self.assertEqual(signal.pthread_sigmask(signal.SIG_BLOCK, set()), self.mask)

    def test_click_holds_the_button_down_before_releasing_it(self):
        desktop, events, _ = recording_desktop(self.module)
        desktop.pointer(7, 9, 1)
        self.assertEqual(frames(events), [(5, 1, 7, 9), (5, 0, 7, 9)])
        self.assertGreaterEqual(events[1][0] - events[0][0], 0.09)
        desktop, events, _ = recording_desktop(self.module)
        with patch.object(self.module.time, 'sleep') as sleep:
            desktop.pointer(7, 9, 3, 250)
        sleep.assert_called_once_with(0.25)
        self.assertEqual(frames(events), [(5, 4, 7, 9), (5, 0, 7, 9)])

    def test_interrupted_or_overrun_hold_still_releases_the_button(self):
        desktop, events, _ = recording_desktop(self.module)
        with patch.object(self.module.time, 'sleep', side_effect=KeyboardInterrupt):
            with self.assertRaises(KeyboardInterrupt):
                desktop.pointer(7, 9, 1, 200)
        self.assertEqual(frames(events), [(5, 1, 7, 9), (5, 0, 7, 9)])
        desktop, events, timeouts = recording_desktop(self.module)
        def overrun(_):
            desktop.deadline = self.module.time.monotonic() - 1
        with patch.object(self.module.time, 'sleep', side_effect=overrun):
            desktop.pointer(7, 9, 1, 200)
        self.assertEqual(frames(events), [(5, 1, 7, 9), (5, 0, 7, 9)])
        self.assertEqual(timeouts, [self.module.SEND_TIMEOUT_SECONDS] * 2)

    def test_sigterm_during_the_hold_or_release_waits_until_the_button_is_up(self):
        inherited = signal.pthread_sigmask(signal.SIG_UNBLOCK, {signal.SIGTERM})
        try:
            for moment in ('hold', 'release'):
                desktop, events, _ = recording_desktop(self.module)
                send = desktop.socket.sendall.side_effect
                def deliver_on_release(data):
                    send(data)
                    if moment == 'release' and data[1] == 0:
                        signal.pthread_kill(threading.get_ident(), signal.SIGTERM)
                desktop.socket.sendall.side_effect = deliver_on_release
                def deliver_in_hold(_):
                    if moment == 'hold':
                        signal.pthread_kill(threading.get_ident(), signal.SIGTERM)
                previous = signal.signal(signal.SIGTERM, lambda *_: events.append((0, 'SIGTERM')))
                try:
                    with patch.object(self.module.time, 'sleep', side_effect=deliver_in_hold):
                        desktop.pointer(7, 9, 1, 200)
                finally:
                    signal.signal(signal.SIGTERM, previous)
                self.assertEqual(frames(events), [(5, 1, 7, 9), (5, 0, 7, 9), 'SIGTERM'], moment)
        finally:
            signal.pthread_sigmask(signal.SIG_SETMASK, inherited)

    def test_invalid_hold_or_short_deadline_sends_nothing(self):
        for hold in (0, 19, 501, True, 0.1, '100'):
            desktop, events, _ = recording_desktop(self.module)
            with self.assertRaisesRegex(ValueError, 'press_duration_invalid'):
                desktop.pointer(7, 9, 1, hold)
            self.assertEqual(events, [])
        desktop, events, _ = recording_desktop(self.module, budget=2.4)
        with self.assertRaisesRegex(ValueError, 'framebuffer_deadline'):
            desktop.pointer(7, 9, 1, 500)
        self.assertEqual(events, [])

    def test_click_reaches_a_tcp_framebuffer_unbatched_and_in_order(self):
        with socket.create_server(('127.0.0.1', 0)) as listener:
            desktop = self.module.Desktop(listener.getsockname()[1])
            server, _ = listener.accept()
        with server:
            try:
                self.assertEqual(desktop.socket.getsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY), 1)
                desktop.width, desktop.height = 100, 80
                desktop.write(bytes(8))  # A small write just before the click, as after the RFB setup.
                desktop.pointer(7, 9, 1, 20)
            finally:
                desktop.close()
            server.settimeout(3)
            received = b''
            while len(received) < 20:
                data = server.recv(20 - len(received))
                self.assertTrue(data, 'framebuffer closed early')
                received += data
        self.assertEqual([struct.unpack('>BBHH', received[i:i + 6]) for i in (8, 14)], [(5, 1, 7, 9), (5, 0, 7, 9)])

    def test_move_neither_presses_nor_waits(self):
        desktop, events, _ = recording_desktop(self.module, budget=0.5)
        with patch.object(self.module.time, 'sleep') as sleep:
            desktop.pointer(7, 9)
        sleep.assert_not_called()
        self.assertEqual(frames(events), [(5, 0, 7, 9)])


class ClickArgumentTests(unittest.TestCase):
    def test_click_takes_an_optional_bounded_hold(self):
        module = load('desktop_control')
        for values in (['1', '2', '1'], ['1', '2', '1', '20'], ['1', '2', '1', '500']):
            module.argument_shape('click', values)
        for operation, values in [('click', ['1', '2', '1', '19']), ('click', ['1', '2', '1', '501']),
                                  ('click', ['1', '2', '1', '-1']), ('click', ['1', '2', '1', '1e2']),
                                  ('click', ['1', '2', '1', '100', '100']), ('move', ['1', '2', '100'])]:
            with self.assertRaises(ValueError):
                module.argument_shape(operation, values)

    def test_three_value_click_keeps_its_request_fingerprint(self):
        module = load('desktop_control')
        request, session = str(uuid.uuid4()), str(uuid.uuid4())
        # Journal written by a release without the hold value.
        fingerprint = hashlib.sha256(json.dumps(['click', ['7', '9', '1'], session],
                                                separators=(',', ':')).encode()).hexdigest()
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / ('request-' + request + '.json')
            path.write_text(json.dumps({'state': 'complete', 'fingerprint': fingerprint, 'result': {'ok': True}}))
            config = {'state_directory': temporary}
            with patch.object(module, 'read', side_effect=lambda p: Path(p).read_bytes()), \
                 patch.object(module, 'Lease') as lease:
                self.assertEqual(module.execute(config, 'click', ['7', '9', '1'], session, request),
                                 {'ok': True, 'duplicate': True})
                with self.assertRaisesRegex(ValueError, 'request_id_conflict'):
                    module.execute(config, 'click', ['7', '9', '1', '100'], session, request)
                lease.assert_not_called()


if __name__ == '__main__':
    unittest.main()
