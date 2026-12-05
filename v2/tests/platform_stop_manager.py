"""Acknowledge Core's join and successor against a disposable manager ledger."""
import json
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "provider-broker"))
from codex_service.ledger import Ledger


path, requests = sys.argv[1:]
opening, joined = json.loads(requests)
scope = {k: opening[k] for k in ("owner_id", "conversation_id", "window_id", "generation")}
ledger = Ledger(path, opening["owner_id"], opening["conversation_id"])
try:
    opened, fresh = ledger.admit(opening)
    assert fresh and opened["state"] == "active"
    assert ledger.admit(joined) == (opened, False)
    print("joined", flush=True)
    successor, run, terminal_event, *outcome = json.loads(sys.stdin.readline())
    retired = ledger.retire(dict(scope, outcome=outcome[0] if outcome else "stopped",
                                 run_id=run, terminal_event_id=terminal_event))
    assert retired["state"] == "retired"
    assert ledger.admit(joined) == (retired, False)
    admitted, fresh = ledger.admit(successor)
    assert fresh and admitted["generation"] == opening["generation"] + 1
    assert ledger.admit(successor) == (admitted, False)
finally:
    ledger.close()
