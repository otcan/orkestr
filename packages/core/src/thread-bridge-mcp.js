// MCP tools over the thread bridge (thread-bridge.js). Every call goes through
// the bridge's grant checks with the delegated principal from the OAuth token
// (mcp-oauth.js); this module only adapts arguments and results.
import { randomUUID } from "node:crypto";
import { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import { MCP_MAX_TOOL_INPUT_ELEMENTS } from "../../shared/src/mcp-limits.js";
import * as z from "zod/v4";
import { listBridgeThreads, readBridgeChanges, readBridgeHistory, replyToBridgeThread } from "./thread-bridge.js";
import { getThread } from "./threads.js";
import { bridgeThreadStatus, sendBridgeMessage, waitForBridgeReply } from "./thread-bridge-messaging.js";
import { bridgeProviderQuotas } from "./thread-bridge-quota.js";
import { bridgeWhatsAppIncoming, WHATSAPP_MAX_LIMIT } from "./thread-bridge-whatsapp.js";
import { BRIDGE_UPLOAD_CHUNK_BYTES, BRIDGE_UPLOAD_MAX_BYTES, beginBridgeUpload, finishBridgeUpload, putBridgeUploadChunk } from "./thread-bridge-uploads.js";
import { BRIDGE_FILE_MAX_BASE64, BRIDGE_FILE_MAX_BYTES, BRIDGE_FILE_RANGE_MAX_LENGTH, BRIDGE_FILE_RANGE_MAX_SOURCE_BYTES, listBridgeFiles, readBridgeFile, sendBridgeFile } from "./thread-bridge-files.js";

function result(value) {
  return { content: [{ type: "text", text: JSON.stringify(value) }], structuredContent: value };
}

function failure(error) {
  const code = String(error?.message || "bridge_error");
  return { isError: true, content: [{ type: "text", text: JSON.stringify({ error: code }) }] };
}

function requireScope(principal, scope) {
  if (!(principal.scopes || []).includes(scope)) throw Object.assign(new Error("insufficient_scope"), { statusCode: 403 });
}

async function threadSummaries(principal, env) {
  const { threadIds, checkpoint } = await listBridgeThreads(principal, env);
  const threads = [];
  for (const id of threadIds) {
    const thread = await getThread(id, env).catch(() => null);
    if (!thread) continue;
    threads.push({
      id,
      name: String(thread.bindingName || thread.name || id),
      kind: thread.threadKind || "thread",
      parentThreadId: thread.parentThreadId || null,
      updatedAt: thread.updatedAt || thread.lastActivityAt || null,
    });
  }
  threads.sort((left, right) => String(right.updatedAt || "").localeCompare(String(left.updatedAt || "")));
  return { threads, changesCursor: checkpoint };
}

const tools = {
  list_threads: {
    title: "List Orkestr threads",
    description: "List the Orkestr threads you may read, newest activity first. Returns a changesCursor to pass to read_changes.",
    inputSchema: {},
    readOnly: true,
    run: (_input, principal, env) => threadSummaries(principal, env),
  },
  read_thread: {
    title: "Read an Orkestr thread",
    description: "Read visible messages of one thread. Without `after` it returns the newest messages; pass the returned `after` to page forward. actor.kind is human (typed by the owner), automation (timers, workers, routing; never the owner's instruction), assistant, or delegated-agent.",
    inputSchema: {
      thread_id: z.string().min(1).max(128),
      limit: z.number().int().min(1).max(100).optional(),
      after: z.string().max(128).optional(),
    },
    readOnly: true,
    run: (input, principal, env) => readBridgeHistory(input.thread_id, principal, { after: input.after || "", limit: input.limit || 30, latest: !input.after }, env),
  },
  read_changes: {
    title: "Read Orkestr thread changes",
    description: "List message changes (created/updated/deleted) across your threads after a cursor, oldest first. Use list_threads' changesCursor to start; then read_thread for content.",
    inputSchema: {
      cursor: z.string().max(200).optional(),
      limit: z.number().int().min(1).max(100).optional(),
    },
    readOnly: true,
    run: (input, principal, env) => readBridgeChanges(principal, { cursor: input.cursor || "", limit: input.limit || 100 }, env),
  },
  comment_on_thread: {
    title: "Comment on an Orkestr thread",
    description: "Add a comment to a thread, visibly labelled as yours. It is context only: it does not start, steer or approve any work and is not sent to WhatsApp.",
    inputSchema: {
      thread_id: z.string().min(1).max(128),
      text: z.string().min(1).max(16000),
      caused_by_message_id: z.string().max(128).optional(),
      request_id: z.string().regex(/^[a-zA-Z0-9_.-]{1,128}$/).optional(),
    },
    readOnly: false,
    scope: "threads:comment",
    run: (input, principal, env) => replyToBridgeThread(input.thread_id, {
      requestId: input.request_id || randomUUID().replace(/-/g, ""),
      text: input.text,
      ...(input.caused_by_message_id ? { causedByMessageId: input.caused_by_message_id } : {}),
    }, principal, env),
  },
  send_message: {
    title: "Send a message to an Orkestr thread",
    description: "Send a message to a thread's agent. Unlike comment_on_thread this starts work: the agent receives it as input (labelled as coming from you, the connected assistant, not from the owner) and answers in the thread. The answer is also sent to WhatsApp by default through that thread's existing eligible WhatsApp binding; set deliver_to_whatsapp=false to opt out. No destination can be selected here. Pass a request_id to make retries safe.",
    inputSchema: {
      thread_id: z.string().min(1).max(128),
      text: z.string().min(1).max(16000),
      request_id: z.string().regex(/^[a-zA-Z0-9_.-]{1,128}$/).optional(),
      deliver_to_whatsapp: z.boolean().optional(),
    },
    readOnly: false,
    scope: "threads:message",
    run: (input, principal, env) => sendBridgeMessage(input.thread_id, {
      text: input.text,
      requestId: input.request_id || randomUUID().replace(/-/g, ""),
      deliverToWhatsApp: input.deliver_to_whatsapp,
    }, principal, env),
  },
  get_thread_status: {
    title: "Get an Orkestr thread's status",
    description: "Whether a thread's agent is working, has queued messages, or is idle, plus its runtime/model and the start of its last answer. For a thread delegated to Orkestr V2 the state comes from the native execution (`execution`): it is unknown, never idle, when that cannot be read, and taskOutcome stays unknown because a finished run is not proof the task succeeded.",
    inputSchema: { thread_id: z.string().min(1).max(128) },
    readOnly: true,
    run: (input, principal, env) => bridgeThreadStatus(input.thread_id, principal, env),
  },
  wait_for_reply: {
    title: "Wait for a thread's reply",
    description: "Wait up to timeout_seconds (max 45) for the agent's answer to the message you sent with send_message (matched to that message exactly, not to other activity in the thread). Returns status answered (with the reply), failed, completed_without_reply, or still_working (call again later).",
    inputSchema: {
      thread_id: z.string().min(1).max(128),
      message_id: z.string().min(1).max(128),
      timeout_seconds: z.number().int().min(1).max(45).optional(),
    },
    readOnly: true,
    longRunning: true,
    run: (input, principal, env, context = {}) => waitForBridgeReply(input.thread_id, input.message_id, principal, { timeoutSeconds: input.timeout_seconds || 30, signal: context.signal || null }, env),
  },
  send_file: {
    title: "Send a file to an Orkestr thread",
    description: `Send one small file with a message to a thread's agent (like send_message: it starts work, labelled as coming from you, and needs the message grant). file_name is a plain name (letters, digits, space, _ . -; no path), media_type a MIME type (default application/octet-stream), content_base64 the file in standard padded base64, at most ${BRIDGE_FILE_MAX_BYTES} bytes decoded. Optional sha256 (hex) is checked against the decoded bytes. Returns messageId and file {file_id, name, media_type, size, sha256}. Pass a request_id to make retries safe.`,
    inputSchema: {
      thread_id: z.string().min(1).max(128),
      text: z.string().min(1).max(16000),
      file_name: z.string().min(1).max(128),
      media_type: z.string().max(128).optional(),
      content_base64: z.string().min(1).max(BRIDGE_FILE_MAX_BASE64 + 4),
      sha256: z.string().regex(/^[0-9a-f]{64}$/).optional(),
      request_id: z.string().regex(/^[a-zA-Z0-9_.-]{1,128}$/).optional(),
      deliver_to_whatsapp: z.boolean().optional(),
    },
    readOnly: false,
    scope: "threads:message",
    run: (input, principal, env) => sendBridgeFile(input.thread_id, {
      text: input.text,
      name: input.file_name,
      mediaType: input.media_type,
      contentBase64: input.content_base64,
      sha256: input.sha256,
      requestId: input.request_id || randomUUID().replace(/-/g, ""),
      deliverToWhatsApp: input.deliver_to_whatsapp,
    }, principal, env),
  },
  begin_file_upload: {
    title: "Start a file upload to an Orkestr thread",
    description: `Start sending one file of up to ${BRIDGE_UPLOAD_MAX_BYTES} bytes to a thread's agent in chunks (send_file takes at most ${BRIDGE_FILE_MAX_BYTES} bytes in one call). Needs the message grant and file access for the thread. file_name is a plain name, media_type a MIME type, size the exact byte count and sha256 the whole file's checksum (hex). Returns upload_id, chunk_size, chunks and expires_at. Then send every chunk with put_file_chunk (index 0..chunks-1; any order; repeating a chunk is safe) and call finish_file_upload. Threads run by Orkestr V2 need a backend that takes attachment uploads (as for send_file); the file is then forwarded to it after finish. Errors: bridge_files_not_granted, attachment_encryption_required, bridge_file_delegated_text_only, bridge_upload_target_changed, bridge_upload_quota_exceeded, bridge_file_too_large.`,
    inputSchema: {
      thread_id: z.string().min(1).max(128),
      file_name: z.string().min(1).max(128),
      media_type: z.string().max(128).optional(),
      size: z.number().int().min(1).max(BRIDGE_UPLOAD_MAX_BYTES),
      sha256: z.string().regex(/^[0-9a-f]{64}$/),
    },
    readOnly: false,
    scope: "threads:message",
    run: (input, principal, env) => beginBridgeUpload(input.thread_id, { name: input.file_name, mediaType: input.media_type, size: input.size, sha256: input.sha256 }, principal, env),
  },
  put_file_chunk: {
    title: "Send one chunk of a file upload",
    description: `One chunk of an upload started with begin_file_upload: index (0-based) and content_base64 (standard padded base64 of exactly chunk_size bytes, ${BRIDGE_UPLOAD_CHUNK_BYTES}, the last chunk the remainder). Optional sha256 of the chunk. Sending the same chunk again is safe (duplicate: true); different bytes for a chunk already received give bridge_upload_chunk_conflict. Returns received, chunks and complete.`,
    inputSchema: {
      thread_id: z.string().min(1).max(128),
      upload_id: z.string().regex(/^upl_[0-9a-f]{32}$/),
      index: z.number().int().min(0).max(Math.ceil(BRIDGE_UPLOAD_MAX_BYTES / BRIDGE_UPLOAD_CHUNK_BYTES) - 1),
      content_base64: z.string().min(1).max(BRIDGE_FILE_MAX_BASE64 + 4),
      sha256: z.string().regex(/^[0-9a-f]{64}$/).optional(),
    },
    readOnly: false,
    scope: "threads:message",
    run: (input, principal, env) => putBridgeUploadChunk(input.thread_id, { uploadId: input.upload_id, index: input.index, contentBase64: input.content_base64, sha256: input.sha256 }, principal, env),
  },
  finish_file_upload: {
    title: "Finish a file upload and send it",
    description: "Check the uploaded file against the size and sha256 given at begin_file_upload and send it with text to the thread's agent, like send_file (labelled as coming from you; starts work). Calling it again with the same text returns the same message (duplicate: true) and sends nothing more. Returns messageId and file {file_id, name, media_type, size, sha256}. Errors: bridge_upload_incomplete, bridge_file_checksum_mismatch (the upload is discarded), bridge_upload_not_found (unknown or expired), attachment_encryption_required, bridge_request_conflict.",
    inputSchema: {
      thread_id: z.string().min(1).max(128),
      upload_id: z.string().regex(/^upl_[0-9a-f]{32}$/),
      text: z.string().min(1).max(16000),
      deliver_to_whatsapp: z.boolean().optional(),
    },
    readOnly: false,
    scope: "threads:message",
    run: (input, principal, env) => finishBridgeUpload(input.thread_id, { uploadId: input.upload_id, text: input.text, deliverToWhatsApp: input.deliver_to_whatsapp }, principal, env),
  },
  list_thread_files: {
    title: "List an Orkestr thread's files",
    description: `Files attached to one thread's visible messages, newest first: files you or the owner sent and files the thread's agent returned. Each has file_id, message_id, role, name, media_type, size, sha256 and readable (false when the owner's attachment encryption keeps the content from you, or it is larger than ${BRIDGE_FILE_RANGE_MAX_SOURCE_BYTES} bytes). Files over ${BRIDGE_FILE_MAX_BYTES} bytes have ranged: true and sha256 null (read_thread_file with offset/length returns it). A file a delegated thread's agent returned that could not be kept is listed with readable false, reason not_kept and not_kept_reason; it will not become readable. Use read_thread_file for the content.`,
    inputSchema: { thread_id: z.string().min(1).max(128) },
    readOnly: true,
    run: (input, principal, env) => listBridgeFiles(input.thread_id, principal, env),
  },
  read_thread_file: {
    title: "Read a file of an Orkestr thread",
    description: `The exact bytes of one file of this thread (content_base64) with its name, media_type, size, sha256, offset, length and eof. Without offset/length: the whole file, at most ${BRIDGE_FILE_MAX_BYTES} bytes, also as an embedded resource. With offset and/or length: one range of at most ${BRIDGE_FILE_RANGE_MAX_LENGTH} bytes (default) of a file of at most ${BRIDGE_FILE_RANGE_MAX_SOURCE_BYTES} bytes; sha256 is always the whole file's. To download a larger file, read from offset 0 and continue at offset + length until eof, passing the first answer's sha256 as expected_sha256 so a file that changed between ranges is refused instead of mixed; check the assembled bytes against that sha256. A file id of another thread is not found here. Errors: bridge_file_not_found, bridge_file_too_large, bridge_file_range_invalid, bridge_file_changed, attachment_encryption_required.`,
    inputSchema: {
      thread_id: z.string().min(1).max(128),
      file_id: z.string().min(1).max(160),
      offset: z.number().int().min(0).max(BRIDGE_FILE_RANGE_MAX_SOURCE_BYTES - 1).optional(),
      length: z.number().int().min(1).max(BRIDGE_FILE_RANGE_MAX_LENGTH).optional(),
      expected_sha256: z.string().regex(/^[0-9a-f]{64}$/).optional(),
    },
    readOnly: true,
    run: (input, principal, env) => readBridgeFile(input.thread_id, input.file_id, principal, env,
      { offset: input.offset, length: input.length, expectedSha256: input.expected_sha256 }),
    // The bytes also as an MCP embedded resource (blob) when the answer is the
    // whole file (never a partial range); the uri only names the file inside
    // this connection and is not a link anyone can open.
    resource: (value) => (value.offset !== 0 || value.eof !== true ? null : {
      type: "resource",
      resource: { uri: `orkestr-thread-file:${encodeURIComponent(value.threadId)}/${encodeURIComponent(value.file_id)}`, mimeType: value.media_type, blob: value.content_base64 },
    }),
  },
  get_provider_quotas: {
    title: "Get Codex and Claude quota readings",
    description: "Remaining subscription quota of the owner's OpenAI/Codex and Claude accounts, from the same passive readings as the WhatsApp footer and web quota display. Per usage window (five_hour, weekly): state current, stale, expired, not_reported or unavailable; used and remaining percent of the window's allowance only when current (older values are under lastObserved); reset time (UTC and owner timezone); observation time, age and source; plus warnings and blockers. Model-specific windows and API-credit balances are not collected and say so. Never contacts a provider; nothing is inferred from active runs. Optional provider filter.",
    inputSchema: { provider: z.enum(["codex", "claude"]).optional() },
    readOnly: true,
    run: (input, principal, env) => bridgeProviderQuotas(principal, { provider: input.provider || "" }, env),
  },
  list_incoming_whatsapp_messages: {
    title: "List recent incoming WhatsApp messages",
    description: "Recent WhatsApp messages other people sent to one of the owner's connected accounts, newest first. Read-only: never sends, reacts, or marks anything read. account: orkestr (the Orkestr assistant number: messages from listed participants in groups bound to the owner's threads) or german (the owner's German personal account, read live). Optional chat (a chat.id from an earlier answer) narrows to one chat; since (ISO 8601 with offset, default 7 days ago); limit (1-50, default 20); cursor (nextCursor of the previous page, same account/chat/since; whatsapp_cursor_expired means start again without it). Each message has account, chat {id, name, kind}, sender {name, masked number, ref}, receivedAt in UTC and Europe/Berlin, type, text (media by type only) and id. The owner's own messages and Orkestr replies are left out. Also returns observedAt, coverage (what was read; complete only after completeAfter), per-account availability, and the account's limits.",
    inputSchema: {
      account: z.enum(["orkestr", "german"]),
      chat: z.string().regex(/^wa-[0-9a-f]{20}$/).optional(),
      since: z.string().max(40).optional(),
      limit: z.number().int().min(1).max(WHATSAPP_MAX_LIMIT).optional(),
      cursor: z.string().max(1024).optional(),
    },
    readOnly: true,
    run: (input, principal, env) => bridgeWhatsAppIncoming(principal, input, env),
  },
};

export const threadBridgeMcpToolNames = Object.freeze(Object.keys(tools));

function annotations(tool) {
  return { title: tool.title, readOnlyHint: tool.readOnly, destructiveHint: false, idempotentHint: tool.readOnly, openWorldHint: false };
}

// JSON Schema tool list for the stateless (2026-07-28) protocol path.
export function threadBridgeToolDefinitions() {
  return Object.entries(tools).map(([name, tool]) => {
    const { $schema, ...inputSchema } = z.toJSONSchema(z.object(tool.inputSchema));
    return { name, title: tool.title, description: tool.description, inputSchema, annotations: annotations(tool) };
  });
}

// Validates arguments and runs one tool; returns a CallToolResult.
// Tools that may hold the request for a while; the HTTP layer streams them.
export function threadBridgeToolIsLongRunning(name) {
  return Object.prototype.hasOwnProperty.call(tools, name) && tools[name].longRunning === true;
}

// `context.signal` aborts long-running tools when the client disconnects.
export async function callThreadBridgeTool(name, args, principal, env = process.env, context = {}) {
  const tool = Object.prototype.hasOwnProperty.call(tools, name) ? tools[name] : null;
  if (!tool) return null;
  const parsed = z.object(tool.inputSchema).safeParse(args || {});
  if (!parsed.success) return { isError: true, content: [{ type: "text", text: JSON.stringify({ error: "invalid_arguments", issues: parsed.error.issues.map((issue) => issue.message) }) }] };
  try {
    requireScope(principal, tool.scope || "threads:read");
    const value = await tool.run(parsed.data, principal, env, context);
    const answer = result(value);
    const resource = tool.resource ? tool.resource(value) : null;
    if (resource) answer.content.push(resource);
    return answer;
  } catch (error) {
    return failure(error);
  }
}

export function createThreadBridgeMcpServer({ principal, env = process.env }) {
  const server = new McpServer({ name: "orkestr-threads", version: "1.0.0", websiteUrl: "https://orkestr.de" },
    { maxToolInputElements: MCP_MAX_TOOL_INPUT_ELEMENTS });
  for (const [name, tool] of Object.entries(tools)) {
    server.registerTool(name, {
      title: tool.title,
      description: tool.description,
      inputSchema: tool.inputSchema,
      annotations: annotations(tool),
    }, async (input, extra) => callThreadBridgeTool(name, input, principal, env, { signal: extra?.signal || null }));
  }
  return server;
}
