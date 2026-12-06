"""The browser address of a Docker install: the one setting ORKESTR_PUBLIC_URL.

The server accepts browser sign-in and state-changing requests only when their
Origin and Host name this exact address (CSRF and DNS-rebinding guard). By
default that is http://127.0.0.1:19822, the address in the README. A different
host port, an SSH tunnel to another local port, or a TLS reverse proxy needs
ORKESTR_PUBLIC_URL set to the address people open:

- http://127.0.0.1:<port> for another loopback port, or
- https://<host>[:<port>] behind a TLS-terminating reverse proxy or tunnel.

The rule below is an identical copy of canonical_origin() in
v2/packaging/service/prepare.py, which the configured service plan enforces,
so an address accepted at first start is also accepted after setup
(tests/test_public_origin.py checks that the two copies match). Plain http is
accepted only on 127.0.0.1, so a cleartext address on another host is refused.
"""
import re

DEFAULT = 'http://127.0.0.1:19822'
NAME = 'ORKESTR_PUBLIC_URL'
REFUSAL = (NAME + ' must be http://127.0.0.1:<port> or https://<host>[:<port>], '
           'without a path, user name, query or fragment')

# --- identical to v2/packaging/service/prepare.py ---
_LOOPBACK = re.compile(r'http://127\.0\.0\.1:([1-9][0-9]{0,4})')
_LABEL = r'[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?'
_HTTPS = re.compile(r'https://(' + _LABEL + r'(?:\.' + _LABEL + r')*)(?::([1-9][0-9]{0,4}))?')


def canonical_origin(value):
    """Return the canonical origin for value, or None when it is not allowed.

    Normalizes only what browsers normalize: scheme and host case, a single
    trailing slash and an explicit :443 on https."""
    if type(value) is not str or not value.isascii() or len(value) > 255:
        return None
    if value.endswith('/'):
        value = value[:-1]
    loopback = _LOOPBACK.fullmatch(value)
    if loopback:
        port = int(loopback.group(1))
        return value if port <= 65535 and port != 80 else None
    lowered = value.lower()
    secure = _HTTPS.fullmatch(lowered)
    if (not secure or (secure.group(2) and int(secure.group(2)) > 65535)
            or secure.group(1) == '0.0.0.0'):
        return None
    return lowered[:-len(':443')] if secure.group(2) == '443' else lowered
# --- end of the shared rule ---


def public_origin(environ):
    """Return the exact browser origin, without a trailing slash; raise ValueError."""
    value = environ.get(NAME, '')
    if value == '':
        return DEFAULT
    origin = canonical_origin(value)
    if origin is None:
        raise ValueError(REFUSAL)
    return origin


def authority(origin):
    """The Host header value browsers send for this origin."""
    return origin.split('://', 1)[1]


def is_loopback(origin):
    return type(origin) is str and _LOOPBACK.fullmatch(origin) is not None
