"""Client for the scoped WhatsApp worker's group read action."""
import http.client
import json
from pathlib import Path
import re
import shlex
import socket
import stat
from urllib.parse import quote

GROUP_ID = re.compile(r'[0-9]+(?:-[0-9]+)?@g\.us')
INBOUND_ID = re.compile(r'[a-zA-Z0-9@._-]{1,192}')
MAX_INPUTS = 64
MAX_PROOF_LENGTH = 12_288
STATUSES = ('seen', 'unread:0', 'unconsumed', 'rate_limited', 'unavailable', 'uncertain')


def inbound_id(chat, value):
    return isinstance(value, str) and value.startswith(f'false_{chat}_') and INBOUND_ID.fullmatch(value) is not None


def protected_stat(path):
    for parent in path.parents:
        info = parent.lstat()
        if info.st_uid != 0 or info.st_mode & 0o022 or not stat.S_ISDIR(info.st_mode):
            raise ValueError('worker_path_permissions')
    return path.lstat()


def worker_token(path):
    info = protected_stat(path)
    if not stat.S_ISREG(info.st_mode) or info.st_uid != 0 or info.st_mode & 0o022:
        raise ValueError('worker_credentials_permissions')
    keys = ('ORKESTR_WA_WORKER_TOKEN', 'ORKESTR_WA_SERVICE_TOKEN')
    values = {}
    for key, equals, value in (line.partition('=') for line in path.read_text().splitlines()):
        if equals and key.strip() in keys:
            parts = shlex.split(value.strip())
            if len(parts) > 1:
                raise ValueError('worker_credentials_format')
            values[key.strip()] = parts[0] if parts else ''
    for key in keys:
        token = values.get(key, '')
        if token and all(33 <= ord(char) <= 126 for char in token):
            return token
    raise ValueError('worker_credentials_unavailable')


class UnixConnection(http.client.HTTPConnection):
    def __init__(self, path):
        super().__init__('localhost', timeout=5)
        self.path = Path(path)

    def connect(self):
        info = protected_stat(self.path)
        if not stat.S_ISSOCK(info.st_mode) or info.st_uid != 0 or info.st_mode & 0o007:
            raise ValueError('worker_socket_permissions')
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.settimeout(self.timeout)
        self.sock.connect(str(self.path))


class Transport:
    def __init__(self, settings):
        self.settings = settings

    def seen(self, chat, consumed=None, *, operator=False):
        if not GROUP_ID.fullmatch(chat):
            raise ValueError('invalid_group_id')
        headers = {'Content-Type': 'application/json'}
        if operator and consumed is None:
            headers['X-Orkestr-Operator'] = 'root-cli'
        else:
            if (operator or not isinstance(consumed, (tuple, list)) or not 1 <= len(consumed) <= MAX_INPUTS
                    or not all(inbound_id(chat, value) for value in consumed)
                    or len(set(consumed)) != len(consumed)):
                raise ValueError('invalid_consumed_ids')
            proof = ','.join(consumed)
            if len(proof) > MAX_PROOF_LENGTH:
                raise ValueError('invalid_consumed_ids')
            headers['X-Orkestr-Consumed-WA'] = proof
        conn = UnixConnection(self.settings['worker_socket'])
        try:
            headers['Authorization'] = 'Bearer ' + worker_token(self.settings['worker_env'])
            conn.request('POST', f'/accounts/sender/chats/{quote(chat, safe="")}/seen', '{}', headers)
            response = conn.getresponse()
            if response.status != 200:
                return 'unavailable'
            payload = json.loads(response.read(4096))
        finally:
            conn.close()
        if (not isinstance(payload, dict) or payload.get('ok') is not True or payload.get('accountId') != 'sender'
                or payload.get('chatId') != chat or payload.get('status') not in STATUSES):
            return 'unavailable'
        return payload['status']
