"""Actual cookie/CSRF HTTP controls against a trusted, synthetic bound server."""
import hashlib
import json
import sys
import urllib.error
import urllib.request
import uuid

origin, conversation, run, revision, outcome, stop_origin = sys.argv[1:]
revision = int(revision)
token = "ad" * 32
csrf = hashlib.sha256(("orkestr-v2-browser-csrf-v1:" + token).encode()).hexdigest()
path = f"/api/v2/conversations/{conversation}/stop"
body = {"run_id": run, "expected_revision": revision, "request_key": "stop:1"}
if stop_origin == "release_train":
    body["stop_origin"] = stop_origin


def request(payload, changes=None, target=path):
    headers = {"Content-Type": "application/json", "Origin": origin,
               "Cookie": "orkestr_v2_session=" + token, "x-orkestr-csrf": csrf}
    for key, value in (changes or {}).items():
        if value is None:
            headers.pop(key, None)
        else:
            headers[key] = value
    req = urllib.request.Request(origin + target, method="POST", headers=headers,
                                 data=json.dumps(payload).encode())
    try:
        reply = urllib.request.urlopen(req, timeout=5)
    except urllib.error.HTTPError as error:
        reply = error
    with reply:
        return reply.status, json.loads(reply.read()), reply.headers


for headers, status in [({"x-orkestr-csrf": None}, 403),
                        ({"Origin": "https://foreign.test"}, 403),
                        ({"Host": "foreign.test"}, 403),
                        ({"Authorization": "Bearer " + token}, 401),
                        ({"Cookie": None}, 401)]:
    actual = request(body, headers)
    assert actual[0] == status, (list(headers), actual[0], status, actual[1])
for mutation in [{"expected_revision": -1}, {"request_key": ""},
                 {"run_id": None}, {"extra": "refused"},
                 {"stop_origin": "internal"}, {"stop_origin": None}]:
    assert request(dict(body, **mutation))[0] == 400
assert request(dict(body, expected_revision=revision - 1))[0] == 409
assert request(body, target=f"/api/v2/conversations/{uuid.uuid4()}/stop")[0] == 404
service_headers = None
if stop_origin == "release_train":
    code, session, response = request(
        {"service_token": "bc" * 32}, {"Cookie": None, "Origin": None, "x-orkestr-csrf": None},
        target="/api/v2/machine/service-session",
    )
    assert code == 200, (code, session)
    service_headers = {"Cookie": response["Set-Cookie"].split(";")[0],
                       "x-orkestr-csrf": session["csrf_token"]}
    # This cookie passes ordinary Stop authentication and CSRF.
    assert request(dict(body, stop_origin="owner", expected_revision=revision - 1),
                   service_headers)[0] == 409
    assert request(body, service_headers)[0] == 401
status, receipt, headers = request(body)
assert status == 200, (status, receipt)
assert headers["Cache-Control"] == "no-store"
assert receipt == {"schema_version": 1, "conversation_id": conversation,
                   "run_id": run, "request_key": "stop:1",
                   "requested_revision": revision, "revision": receipt["revision"],
                   "outcome": outcome}
assert receipt["revision"] > revision
assert request(body)[:2] == (200, receipt)
if service_headers is not None:
    assert request(body, service_headers)[0] == 401
other_origin = "owner" if stop_origin == "release_train" else "release_train"
assert request(dict(body, stop_origin=other_origin))[:2] == (200, receipt)
assert request(dict(body, expected_revision=receipt["revision"]))[0] == 409
assert request(body)[:2] == (200, receipt)
print("Stop HTTP auth/refusal/replay matrix PASS", outcome)
