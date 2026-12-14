import fs from "node:fs";

export function appendAuditLine(file, record, fsImpl = fs) {
  fsImpl.appendFileSync(file, `${JSON.stringify(record)}\n`, { mode: 0o600 });
}
