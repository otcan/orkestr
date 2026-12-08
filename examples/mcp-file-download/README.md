# Download thread files over MCP

`download-thread-file.mjs` downloads one file of an Orkestr thread through the
thread bridge's MCP tools (`read_thread_file` in ranges of at most 48 KiB, files
up to 10 MiB). It resumes after an interruption and only writes the
destination after the whole file has been checked against its SHA-256.
`e2e-synthetic.mjs` runs the whole path end to end on your machine with
synthetic data only.

## Try it end to end (synthetic, local, about a minute)

Needs Node 22 and git. Nothing outside two temporary directories is touched,
and no account, provider or network service other than the npm registry is
used.

```sh
git clone https://github.com/otcan/orkestr.git orkestr-e2e && cd orkestr-e2e
git checkout <commit to test>
npm ci --ignore-scripts
npm run build:server
node examples/mcp-file-download/e2e-synthetic.mjs
```

The script:

1. starts a throwaway Orkestr server on 127.0.0.1 with a fresh home;
2. creates a thread whose agent "returned" a 10 MiB synthetic PDF and a small CSV;
3. connects the way an assistant does: OAuth client registration, the consent page with file access ticked, PKCE code exchange;
4. downloads the PDF with the command-line client over the real `/mcp` route;
5. interrupts a second download after three ranges and resumes it;
6. downloads the CSV in one call and checks the old whole-file read;
7. revokes the connection and checks that nothing more can be read.

It prints one JSON line: `"ok": true`, the number of calls and milliseconds,
the SHA-256, and each check. It exits 1 if any check failed. The access token
is never printed. `--size-bytes <n>` (1024 to 10485760) picks another size.

## A delegated thread's reply file, through the delegated adapter

```sh
node examples/mcp-file-download/e2e-delegated-reply.mjs [--size-bytes 2097152]
```

This needs python3. It starts the delegated adapter of this repository
(`v2/compat/v1_runtime`: its HTTP server, ledger, worker, `reply_files` export
and thread-scoped download route) with a **synthetic Core**: the adapter's own
test peer, agent-attachment manifests and a delivery copy. Nothing is run by a
provider. It also starts a throwaway Orkestr server. The agent's reply attaches
the file; V1 imports the reply and keeps the file before it acknowledges, then
the file is downloaded over `/mcp` from the kept copy.

It also checks these cases:

- a re-import fetches nothing;
- another binding's route serves nothing;
- the route serves nothing once every export carrying the file is acknowledged
  (the WhatsApp relay's acknowledgement of the group copy is simulated);
- an attachment Core does not confirm becomes text only;
- a plain-text reply is unchanged;
- a delivery copy that no longer matches is not kept (`http_status`);
- a file over 10 MiB is not fetched (`too_large`);
- a revoked binding serves nothing (410).

## Use it against your Orkestr

Connect an assistant with file access ticked on the consent page, then use its
access token:

```sh
ORKESTR_MCP_TOKEN=<access token> node examples/mcp-file-download/download-thread-file.mjs \
  --url https://<your-host>/mcp --thread <thread_id> --file <file_id> --out report.pdf
```

`file_id` comes from `list_thread_files`. Files over 48 KiB show
`"ranged": true` there. The output is one JSON line:

- on success: `{"ok":true,"path":…,"size":…,"sha256":…,"calls":…,"resumedFrom":…,"ms":…}`, exit 0;
- on failure: `{"ok":false,"error":…,"offset":…,"reason":…}`, exit 1.

| `error` | Meaning | What to do |
|---|---|---|
| `download_interrupted` | Network or HTTP problem, or a refused redirect or oversized answer (`reason`, e.g. `http_401`, `redirect_refused`, `response_too_large`). `<out>.part` and `<out>.part.json` are kept. | Run the same command again to resume. On `http_401`, reconnect first. |
| `download_source_changed` | The file changed on the server. Partial files are removed. | Start again. |
| `attachment_encryption_required`, `bridge_files_not_granted`, `bridge_file_not_found`, `bridge_file_too_large` | The server refused. Partial files are removed. | Check the owner's encryption setting and the connection's file access. |
| `download_protocol_error`, `download_verification_failed` | The server's answer broke the rules, or the result did not match its SHA-256. Nothing is kept. | Report it. |
| `download_destination_exists` | `--out` exists. | Choose another path or pass `--overwrite yes`. |
| `download_state_mismatch` | A `.part` file that is not this download's. Nothing is changed. | Move it away. |
| `endpoint_not_https`, `endpoint_invalid` | The URL is not https (plain http only for 127.0.0.1, ::1 or localhost, with `--allow-loopback-http yes`), or it contains a user name or password. | Use the https address. |

Other options: `--length <bytes>` (range size, at most 49152) and
`--sha256 <hex>` (refuse unless the file has this checksum).

As a library, `downloadThreadFile({ callTool, threadId, fileId, destination })`
takes any `callTool(name, args)` that returns `{ value }` or `{ error }`, and
`httpToolCaller({ url, token })` provides one over HTTP.
