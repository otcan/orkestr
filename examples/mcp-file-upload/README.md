# Upload files to a thread over MCP

`upload-thread-file.mjs` sends one file (up to 10 MiB) with a message to an
Orkestr thread's agent through the thread bridge's MCP tools:
`begin_file_upload`, `put_file_chunk` (48 KiB chunks) and `finish_file_upload`.
The server checks every chunk and hashes the whole file before it is
attached. The message is dispatched once, through the same path `send_file`
uses. `e2e-upload-synthetic.mjs` runs the whole path locally with synthetic
data.

## Try it end to end (synthetic, local)

```sh
git clone https://github.com/otcan/orkestr.git orkestr-e2e && cd orkestr-e2e
git checkout <commit to test>
npm ci --ignore-scripts
npm run build:server
node examples/mcp-file-upload/e2e-upload-synthetic.mjs
```

It starts a throwaway server on 127.0.0.1 with a fresh home and connects like
an assistant: OAuth registration, consent with file access ticked, PKCE, and
the message scope. Then it runs these checks:

- uploads a 2 MiB synthetic PDF, interrupted after five chunks and resumed with the command line;
- checks that the thread got exactly one input message with the file attached byte for byte;
- repeats `finish_file_upload` and checks that no second message appears;
- downloads the file back with `../mcp-file-download`;
- checks that another thread cannot use the upload;
- checks that the owner's encryption policy refuses a new upload;
- checks that a revoked connection uploads nothing.

It prints one JSON line (never the token) and exits 1 if any check failed.
`--size-bytes <n>` picks another size, up to 10485760.

## Threads run by Orkestr V2 (delegated)

When the thread's backend takes attachment uploads, the finished file is
forwarded by the existing delegated input path. The adapter's protocol sends
each file as one bounded JSON request (base64), so the file is read into memory
once for that, at most 16 MiB per input. The adapter's receipt (upload id,
sha256, size) is checked, and the input is keyed by the message id, so a
repeated finish or a re-sent input adds nothing. Until it is forwarded, the
stored input is re-checked (grant, file access, encryption policy, same target,
same bytes) before any file is sent and again before the input is posted; a
change refuses it (`bridge_file_dispatch_refused:<reason>` on the message). To check this against the
adapter itself (`v2/compat/v1_runtime` on `v2/rust-rewrite`, Python 3.11+
standard library):

```sh
node examples/mcp-file-upload/e2e-delegated-adapter.mjs --adapter-root <checkout of v2/rust-rewrite>
```

## Use it against your Orkestr

Connect an assistant with file access ticked and the message scope, then:

```sh
ORKESTR_MCP_TOKEN=<access token> node examples/mcp-file-upload/upload-thread-file.mjs \
  --url https://<your-host>/mcp --thread <thread_id> --in report.pdf \
  --text "Please review the attached report." --media-type application/pdf
```

The output is one JSON line:

- on success: `{"ok":true,"upload_id":…,"message_id":…,"file_id":…,"size":…,"sha256":…,"calls":…,"duplicate":…}`, exit 0;
- on failure: `{"ok":false,"error":…,"upload_id":…,"reason":…}`, exit 1.

| `error` | Meaning | What to do |
|---|---|---|
| `upload_interrupted` | Network or HTTP problem (`reason`, e.g. `http_401`). | Run the same command with `--upload-id <upload_id>` within the hour. On `http_401`, reconnect first. If the server had already finished the upload and only its answer was lost, the resume returns that original receipt (`duplicate: true`) without sending the message again. |
| `bridge_upload_not_found` | Unknown or expired upload (uploads expire after an hour), or it belongs to another connection or thread. | Start again without `--upload-id`. |
| `bridge_file_checksum_mismatch` | The bytes received do not match the file's SHA-256 (for example, the file changed during the upload). The upload is discarded. | Start again. |
| `attachment_encryption_required` | The owner's attachment encryption applies, so no plaintext is accepted. | — |
| `bridge_files_not_granted` | The connection has no file access for this thread. | Reconnect with file access ticked. |
| `bridge_file_delegated_text_only` | The thread runs on Orkestr V2 and its backend does not take attachment uploads (the same refusal as `send_file`). | — |
| `bridge_upload_target_changed` | The thread's delegation (backend or remote thread) or the backend's upload capability changed during the upload. The upload is removed. | Start again. |
| `bridge_upload_quota_exceeded` | Too many unfinished uploads for this connection or in total. | Finish or let them expire. |
| `bridge_message_rate_limited` | The bridge's message limit (30 per hour per connection). | Retry later with `--upload-id`. |
| `bridge_upload_rate_limited` | Too many begins (30 per hour) or chunks (600 per minute) for this connection. | Retry later with `--upload-id`. |
| `bridge_file_rejected_by_scan`, `bridge_file_scan_unavailable` | The operator's optional malware scan matched the file, or could not run. The upload is removed on a match. | — |

Server limits, which the operator can change: uploads expire after 1 hour
(`ORKESTR_BRIDGE_UPLOAD_TTL_MS`). An expired upload is removed by the next
upload call (any connection), not at the moment it expires. Open uploads are limited to 3 and 20 MiB
declared per connection (`ORKESTR_BRIDGE_UPLOAD_MAX_PER_GRANT`,
`ORKESTR_BRIDGE_UPLOAD_MAX_BYTES_PER_GRANT`), and to 16 and 64 MiB in total
(`ORKESTR_BRIDGE_UPLOAD_MAX_TOTAL`, `ORKESTR_BRIDGE_UPLOAD_MAX_BYTES_TOTAL`).
