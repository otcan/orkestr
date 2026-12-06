"""One rule for the browser origin the server trusts (ORKESTR_V2_ORIGIN).

Shared by prepare.settings() (every service plan, including the Docker
install once configured) and the Docker setting ORKESTR_PUBLIC_URL
(packaging/oss/public_origin.py). The server then accepts browser sign-in and
state-changing requests only when Origin and Host name exactly this address.

Accepted, in canonical form (what browsers send as Origin):
- http://127.0.0.1:<port>: plain http only on loopback; port 1-65535 except 80,
  which browsers omit from Origin;
- https://<host>[:<port>]: lower-case DNS name or IPv4 address, no :443 (also
  omitted by browsers).
Never a path, user name, query or fragment.
"""
import re

_LOOPBACK = re.compile(r'http://127\.0\.0\.1:([1-9][0-9]{0,4})')
_LABEL = r'[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?'
_HTTPS = re.compile(r'https://(' + _LABEL + r'(?:\.' + _LABEL + r')*)(?::([1-9][0-9]{0,4}))?')


def canonical(value):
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


def is_loopback(origin):
    return type(origin) is str and _LOOPBACK.fullmatch(origin) is not None
