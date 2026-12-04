# Isolated V2-native WhatsApp canary

`native_canary.py` is a separate, opt-in composition. The existing adapter
does not import or register it. The ingress listens only on loopback and
exposes one authenticated text-event endpoint. It requires independently
selected conversation, thread, account, chat and owner pins matching the
single dedicated binding and its ledger. Use an account-scoped ingress
credential and a trusted connector that verifies the provider event and
authenticates the sender before forwarding; caller claims alone are not proof.
No legacy local inputs, file intake, binding edits or arbitrary destinations
are exposed.

Only the ordinary inbound and timer finals from that binding are eligible for
the native sender. It records an uncertain delivery intent before the first
provider call, then settles with the provider's recorded message ID. After
response loss or restart it looks up the same operation key without resending.
A missing provider receipt blocks settlement and handback until reconciled.

Before a live one-chat probe, bind the exact dedicated owner-controlled test
destination and one timer, supply the existing authorized connector credential
restricted to that destination, and verify that the connector offers durable
delivery lookup by operation key. Record the current legacy route for this
destination and arrange exclusive ownership of input and output in the test
window. Confirm the plan and exact destination are covered by the owner's
live-probe approval. The existing routes and their configurations remain in
place for every other binding.

For handback, stop the test input source and timer, reconcile all canary
exports, and close the native route before enabling the saved legacy route
for that destination. A pending send or unknown outcome blocks automatic
handback. Verify the input, V2 run, timer claim, final provider receipts and
same-key retry before drawing any conclusion about V1 retirement.

Run the loopback fixtures with
`python3 -B -m unittest v2.compat.v1_runtime.tests.test_native_canary`.
They use synthetic identities, a disposable ledger, a simulated Core peer
and a synthetic sender. There is no live WhatsApp connector in these fixtures.
