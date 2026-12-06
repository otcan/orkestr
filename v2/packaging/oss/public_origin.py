"""The browser address of a Docker install: the one setting ORKESTR_PUBLIC_URL.

The server accepts browser sign-in and state-changing requests only when their
Origin and Host name this exact address (CSRF and DNS-rebinding guard). By
default that is http://127.0.0.1:19822, the address in the README. A different
host port, an SSH tunnel to another local port, or a TLS reverse proxy needs
ORKESTR_PUBLIC_URL set to the address people open:

- http://127.0.0.1:<port> for another loopback port, or
- https://<host>[:<port>] behind a TLS-terminating reverse proxy or tunnel.

Plain http is accepted only on 127.0.0.1, so a cleartext address on another
host is refused at start instead of sending passwords over the network.
"""
import re

DEFAULT = 'http://127.0.0.1:19822'
NAME = 'ORKESTR_PUBLIC_URL'
_LOOPBACK = re.compile(r'http://127\.0\.0\.1:([0-9]{1,5})')
_HTTPS = re.compile(r'https://([a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?)*)'
                    r'(?::([0-9]{1,5}))?')
REFUSAL = (NAME + ' must be http://127.0.0.1:<port> or https://<host>[:<port>], '
           'without a path, user name, query or fragment')


def _port(value):
    return value is None or (value[0] != '0' and 1 <= int(value) <= 65535)


def public_origin(environ):
    """Return the exact browser origin, without a trailing slash; raise ValueError."""
    value = environ.get(NAME, '')
    if value == '':
        return DEFAULT
    if value.endswith('/'):
        value = value[:-1]
    loopback = _LOOPBACK.fullmatch(value)
    # Port 80 is refused: browsers drop it from Origin, so it could never match.
    if loopback and _port(loopback.group(1)) and loopback.group(1) != '80':
        return value
    secure = _HTTPS.fullmatch(value.lower()) if value.isascii() else None
    if secure and len(value) <= 255 and _port(secure.group(2)):
        # Browsers omit the default port from Origin and Host.
        return value.lower()[:-len(':443')] if secure.group(2) == '443' else value.lower()
    raise ValueError(REFUSAL)


def authority(origin):
    """The Host header value browsers send for this origin."""
    return origin.split('://', 1)[1]


def is_loopback(origin):
    return _LOOPBACK.fullmatch(origin) is not None
