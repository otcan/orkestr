"""Needs you rides on the existing final export and uses its delivery receipt."""
import json
import re
import sys

from .intake import feature_supported
from .ledger import no_reply
from .rust_client import ClientError

FEATURE = "whatsapp_needs_you_v1"
KEY = "needsYou"
NUMBERED = re.compile(r"^[0-9]+\s+\S")
EXPLICIT_REF = re.compile(r"^[#(\[]?R-[0-9]+\b", re.I)


def prepare(worker, reply_id, text):
    """Reuse an export's footer decision, including one made by an older adapter."""
    if not text or no_reply(text) or not feature_supported(worker.client, FEATURE):
        return None
    with worker.ledger.connect() as db:
        row = db.execute("SELECT message FROM exports WHERE export_id=?", (reply_id,)).fetchone()
    if row:
        return json.loads(row[0]).get(KEY)
    try:
        value = worker.call("POST", "/ledger/whatsapp-footer", {"text": text})
    except ClientError as error:
        # Keep the existing final deliverable if the optional read is unavailable.
        if error.status not in (403, 404):
            print("orkestr-v2-wa-adapter needs_you_unavailable", file=sys.stderr, flush=True)
        return None
    footer = value.get("footer") if isinstance(value, dict) else None
    if isinstance(footer, dict) and isinstance(footer.get("text"), str) and isinstance(footer.get("items"), list):
        return footer
    return None


def append(reply, footer, *, include_work=False):
    """Keep exact questions and answer binding; routine work summaries opt in."""
    if not footer:
        return
    if not include_work:
        footer = {key: value for key, value in footer.items() if key != "work"}
    work = footer.get("work")
    if isinstance(work, str) and work:
        reply["text"] = reply["text"].rstrip() + "\n\n" + work
        # Freeze the work-only decision for retries, without an items key.
        # A quoted status update cannot authorize a numbered request.
        reply[KEY] = {"work": work}
    if footer.get("text"):
        reply["text"] = reply["text"].rstrip() + "\n\n" + footer["text"]
        reply[KEY] = footer


def post_fields(record, *, include_work=False):
    """Export a pending coordinator post through the same footer format as a final."""
    if record.get("author") != "coordinator":
        return {}
    if record.get("include_needs_you_footer") is not True:
        work = record.get("thread_work") if include_work else None
        if isinstance(work, str) and work:
            return {"text": record["text"].rstrip() + "\n\n" + work}
        return {}
    footer = record.get("needs_you_footer")
    if not (isinstance(footer, dict) and isinstance(footer.get("text"), str)
            and isinstance(footer.get("items"), list)):
        return {}
    reply = {"text": record["text"]}
    append(reply, footer, include_work=include_work)
    return reply


def _owner_words(text):
    """Past the scoped relay's header and its optional own quote marker."""
    while True:
        marker, sep, remainder = text.partition("\n\n")
        if not (sep and marker.startswith(("[WhatsApp: ", "[Replying to ")) and marker.endswith("]")
                and "\n" not in marker):
            return text.strip()
        text = remainder


def capture(db, data):
    """Freeze the delivered footer visible to this owner input, inside enqueue."""
    if (data.get("author") or {}).get("role") != "owner":
        return
    words = _owner_words(data["text"])
    numbered = NUMBERED.match(words)
    quote = data.get("reply_to")
    quoted_id = (quote["message_id"] if quote and quote["is_own_reply"] and not quote["unavailable"] else None)
    if not numbered and (not quoted_id or EXPLICIT_REF.match(words)):
        return

    # Look up the actual connector message ID, never the owner's quoted text.
    # An unquoted answer uses the most recently delivered final in this chat.
    scope = (data["public_thread_id"], data["chat_id"], data["account_id"])
    exports = """FROM exports e JOIN inputs p ON p.remote_id=e.input_id
        WHERE e.kind='final'
        AND json_extract(p.data,'$.public_thread_id')=?
        AND json_extract(p.data,'$.chat_id')=? AND json_extract(p.data,'$.account_id')=?"""
    has_footer = """json_type(e.message,'$.needsYou.items')='array'
        AND coalesce(json_array_length(e.ack,'$.footerMessageIds'),1)>0"""
    delivered = (f"SELECT CASE WHEN {has_footer} THEN json_extract(e.message,'$.needsYou.items') END "
                 + exports + " AND e.outcome='delivered'")
    rows = []
    if quoted_id:
        # Before quote resolution the relay may have only the bare stanza ID.
        suffix = "_" + quoted_id if "_" not in quoted_id else None
        rows = db.execute(delivered + f""" AND {has_footer} AND EXISTS(SELECT 1 FROM json_each(
                         coalesce(json_extract(e.ack,'$.footerMessageIds'),
                                  CASE WHEN json_array_length(e.ack,'$.connectorMessageIds')=1
                                       THEN json_extract(e.ack,'$.connectorMessageIds') END))
                         WHERE value=? OR substr(value,-length(?))=?) LIMIT 2""",
                          (*scope, quoted_id, suffix, suffix)).fetchall()
    elif not quote:
        # An unconfirmed final may already have reached the chat. Wait for
        # transport evidence before using any footer as the latest.
        pending = db.execute("SELECT 1 " + exports + " AND (e.outcome IS NULL OR e.outcome='uncertain') LIMIT 1",
                             scope).fetchone()
        if not pending:
            rows = db.execute(delivered + """ ORDER BY
                coalesce(round((julianday(json_extract(e.ack,'$.deliveredAt')) - 2440587.5) * 86400000),
                         json_extract(e.ack,'$.ackedAtMs')) DESC, e.seq DESC LIMIT 1""", scope).fetchall()
    items = rows[0][0] if len(rows) == 1 else None
    if items is not None or numbered:
        # Long input still goes to the agent in full. An oversized candidate
        # cannot be truncated into a valid yes/no or option.
        data["whatsapp_ledger_reply"] = {
            "text": words if len(words.encode()) <= 4000 else "",
            "items": json.loads(items) if items is not None else [],
            "quoted": bool(quoted_id and items is not None),
        }


def add_intake(client, data, request):
    evidence = data.get("whatsapp_ledger_reply")
    if evidence is not None and feature_supported(client, FEATURE):
        request["whatsapp_ledger_reply"] = evidence
        if len(json.dumps(request, separators=(",", ":")).encode()) > 40 * 1024:
            request["whatsapp_ledger_reply"] = dict(evidence, text="")
