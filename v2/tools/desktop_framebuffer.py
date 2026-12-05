"""Bounded native desktop input and PNG capture over a local, verified RFB socket."""
import signal
import socket
import struct
import time
import zlib

SEND_TIMEOUT_SECONDS = 1.0
CREDENTIAL_HOLD_SECONDS = 0.020
CREDENTIAL_GAP_SECONDS = 0.015
CREDENTIAL_KEY_SECONDS = CREDENTIAL_HOLD_SECONDS + CREDENTIAL_GAP_SECONDS

KEYS = {'Return': 0xff0d, 'Tab': 0xff09, 'Escape': 0xff1b,
        'BackSpace': 0xff08, 'Delete': 0xffff, 'Home': 0xff50, 'End': 0xff57,
        'Left': 0xff51, 'Up': 0xff52, 'Right': 0xff53, 'Down': 0xff54,
        'Page_Up': 0xff55, 'Page_Down': 0xff56, 'Shift_L': 0xffe1,
        'Control_L': 0xffe3, 'Alt_L': 0xffe9, 'space': 0x20}


def require(value, reason):
    if not value:
        raise ValueError(reason)


def text_keysym(character):
    value = ord(character)
    return value | 0x01000000 if value > 255 else value


def credential_keys(value):
    # Validate the whole value before sending any of it. Control characters
    # have no place here, even if a separate `key` action can send them.
    require(isinstance(value, str) and 0 < len(value) <= 1024 and all(c.isprintable() for c in value),
            'desktop_credential_value_unmappable')
    return [text_keysym(character) for character in value]


def key_frame(value, down):
    return struct.pack('>BBHI', 4, down, 0, value)


def png(pixels, width, height):
    require(0 < width * height <= 2 * 1024**2 and len(pixels) == width * height * 4,
            'framebuffer_size_invalid')
    # Requested little-endian 32-bit true color is B,G,R,pad.
    rows = bytearray()
    for y in range(height):
        rows.append(0)
        row = pixels[y * width * 4:(y + 1) * width * 4]
        rgb = bytearray(width * 3)
        rgb[0::3], rgb[1::3], rgb[2::3] = row[2::4], row[1::4], row[0::4]
        rows.extend(rgb)
    def chunk(kind, data):
        return struct.pack('>I', len(data)) + kind + data + struct.pack('>I', zlib.crc32(kind + data))
    return (b'\x89PNG\r\n\x1a\n' +
            chunk(b'IHDR', struct.pack('>IIBBBBB', width, height, 8, 2, 0, 0, 0)) +
            chunk(b'IDAT', zlib.compress(rows)) + chunk(b'IEND', b''))


class Desktop:
    def __init__(self, port, timeout=8):
        require(type(port) is int and 1 <= port <= 65535, 'framebuffer_port_invalid')
        self.deadline = time.monotonic() + timeout
        self.socket = socket.create_connection(('127.0.0.1', port), timeout=timeout)
        # Send each input frame at once, so a held button reaches the desktop as held.
        self.socket.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)

    def close(self):
        self.socket.close()

    def remaining(self):
        seconds = self.deadline - time.monotonic()
        require(seconds > 0, 'framebuffer_deadline')
        self.socket.settimeout(seconds)

    def read(self, size):
        result = bytearray()
        while len(result) < size:
            self.remaining()
            data = self.socket.recv(size - len(result))
            require(data, 'framebuffer_connection_closed')
            result.extend(data)
        return result

    def write(self, data):
        self.remaining()
        self.socket.sendall(data)

    def initialize(self):
        require(self.read(12) in (b'RFB 003.007\n', b'RFB 003.008\n'), 'framebuffer_protocol_invalid')
        self.write(b'RFB 003.008\n')
        count = self.read(1)[0]
        require(count and 1 in self.read(count), 'framebuffer_auth_required')
        self.write(b'\x01')
        require(self.read(4) == b'\0' * 4, 'framebuffer_auth_required')
        self.write(b'\x01')  # Shared: preserve owner viewers.
        init = self.read(24)
        self.width, self.height = struct.unpack_from('>HH', init)
        size = struct.unpack_from('>I', init, 20)[0]
        require(0 < self.width * self.height <= 2 * 1024**2 and size <= 4096,
                'framebuffer_size_invalid')
        self.read(size)
        self.write(bytes([0, 0, 0, 0, 32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0]))
        self.write(bytes([2, 0, 0, 1, 0, 0, 0, 0]))

    def require_no_other_clients(self):
        # A noVNC viewer connects to this RFB listener through websockify.
        # Exclude our own connection by matching its source port.
        local = f'0100007F:{self.socket.getpeername()[1]:04X}'
        ours = f'0100007F:{self.socket.getsockname()[1]:04X}'
        peers = set()
        with open('/proc/self/net/tcp', encoding='ascii') as connections:
            next(connections)
            for line in connections:
                row = line.split()
                if row[1] == local and row[3] == '01':  # Established server side
                    peers.add(row[2])
        require(ours in peers, 'controller_viewer_state_unavailable')
        require(peers == {ours}, 'controller_viewer_active')

    def pointer(self, x, y, button=0, hold_ms=100):
        """Move, or press and hold `button` for `hold_ms` (20-500 ms) before releasing it."""
        require(type(x) is int and type(y) is int and 0 <= x < self.width and 0 <= y < self.height,
                'desktop_coordinates_invalid')
        require(type(button) is int and 0 <= button <= 5, 'desktop_button_invalid')
        require(type(hold_ms) is int and 20 <= hold_ms <= 500, 'desktop_press_duration_invalid')
        if not button:
            self.write(struct.pack('>BBHH', 5, 0, x, y))
            return
        # Leave time for the hold and both sends within the connection deadline before pressing at all.
        require(self.deadline - time.monotonic() > hold_ms / 1000 + 2 * SEND_TIMEOUT_SECONDS, 'framebuffer_deadline')
        # A SIGTERM waits until the button is up again: at most the hold plus two send timeouts.
        mask = signal.pthread_sigmask(signal.SIG_BLOCK, {signal.SIGTERM})
        try:
            try:
                self.socket.settimeout(SEND_TIMEOUT_SECONDS)
                self.socket.sendall(struct.pack('>BBHH', 5, 1 << (button - 1), x, y))
                time.sleep(hold_ms / 1000)
            finally:
                # Sent even if the hold overran the connection deadline.
                self.socket.settimeout(SEND_TIMEOUT_SECONDS)
                self.socket.sendall(struct.pack('>BBHH', 5, 0, x, y))
        finally:
            signal.pthread_sigmask(signal.SIG_SETMASK, mask)

    def key(self, key):
        require(key in KEYS, 'desktop_key_invalid')
        value = KEYS[key]
        self.write(key_frame(value, True))
        self.write(key_frame(value, False))

    def text(self, text):
        require(type(text) is str and 0 < len(text) <= 1024 and all(c.isprintable() for c in text),
                'desktop_text_invalid')
        for character in text:
            value = text_keysym(character)
            self.write(key_frame(value, True))
            self.write(key_frame(value, False))

    def type_credential(self, keys, recheck_access):
        require(self.deadline - time.monotonic() > len(keys) * CREDENTIAL_KEY_SECONDS + 2 * SEND_TIMEOUT_SECONDS,
                'framebuffer_deadline')
        recheck_at = time.monotonic() + 1
        for value in keys:
            if time.monotonic() >= recheck_at:
                recheck_access()
                recheck_at = time.monotonic() + 1
            self.require_no_other_clients()
            require(self.deadline - time.monotonic() > CREDENTIAL_KEY_SECONDS + 2 * SEND_TIMEOUT_SECONDS,
                    'framebuffer_deadline')
            # One key can be down at a time. Wait to deliver cancellation
            # until its release has been attempted with an independent timeout.
            mask = signal.pthread_sigmask(signal.SIG_BLOCK, {signal.SIGTERM, signal.SIGINT})
            try:
                try:
                    self.socket.settimeout(SEND_TIMEOUT_SECONDS)
                    self.socket.sendall(key_frame(value, True))
                    time.sleep(CREDENTIAL_HOLD_SECONDS)
                finally:
                    self.socket.settimeout(SEND_TIMEOUT_SECONDS)
                    self.socket.sendall(key_frame(value, False))
            finally:
                signal.pthread_sigmask(signal.SIG_SETMASK, mask)
            time.sleep(CREDENTIAL_GAP_SECONDS)

    def screenshot(self):
        self.write(struct.pack('>BBHHHH', 3, 0, 0, 0, self.width, self.height))
        header = self.read(4)
        require(header[0] == 0 and struct.unpack_from('>H', header, 2)[0] == 1,
                'framebuffer_update_invalid')
        require(struct.unpack('>HHHHi', self.read(12)) == (0, 0, self.width, self.height, 0),
                'framebuffer_rectangle_invalid')
        return png(self.read(self.width * self.height * 4), self.width, self.height)
