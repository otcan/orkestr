"""The browser address of a Docker install: the one setting ORKESTR_PUBLIC_URL.

The server accepts browser sign-in and state-changing requests only when their
Origin and Host name this exact address (CSRF and DNS-rebinding guard). By
default that is http://127.0.0.1:19822, the address in the README. A different
host port, an SSH tunnel to another local port, or a TLS reverse proxy needs
ORKESTR_PUBLIC_URL set to the address people open:

- http://127.0.0.1:<port> for another loopback port, or
- https://<host>[:<port>] behind a TLS-terminating reverse proxy or tunnel.

The rule itself is packaging/service/browser_origin.py, the same one the
configured service plan (prepare.settings) enforces, so an address accepted at
first start is also accepted after setup. Plain http is accepted only on
127.0.0.1, so a cleartext address on another host is refused at start.
"""
import importlib.util
from pathlib import Path

DEFAULT = 'http://127.0.0.1:19822'
NAME = 'ORKESTR_PUBLIC_URL'
REFUSAL = (NAME + ' must be http://127.0.0.1:<port> or https://<host>[:<port>], '
           'without a path, user name, query or fragment')


def _rule():
    # Loaded by file path: no sys.path change in the processes that import this.
    path = Path(__file__).resolve().parents[1] / 'service' / 'browser_origin.py'
    spec = importlib.util.spec_from_file_location('orkestr_browser_origin', path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


_RULE = _rule()


def public_origin(environ):
    """Return the exact browser origin, without a trailing slash; raise ValueError."""
    value = environ.get(NAME, '')
    if value == '':
        return DEFAULT
    origin = _RULE.canonical(value)
    if origin is None:
        raise ValueError(REFUSAL)
    return origin


def authority(origin):
    """The Host header value browsers send for this origin."""
    return origin.split('://', 1)[1]


def is_loopback(origin):
    return _RULE.is_loopback(origin)
