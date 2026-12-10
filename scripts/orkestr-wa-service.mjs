#!/usr/bin/env node
import fs from "node:fs/promises";
import { scopedNativeWorker } from "../packages/connectors/src/whatsapp-scoped-native-worker.js";
import { isScopedGroupSeenPost } from "../packages/connectors/src/whatsapp-scoped-group-seen.js";
import http from "node:http";
import { publicWhatsAppPartialDelivery } from "../packages/connectors/src/whatsapp-delivery-evidence.js";
import path from "node:path";
import { URL } from "node:url";
import {
  addLocalWhatsAppGroupParticipants,
  completeLocalWhatsAppGroupSetup,
  createLocalWhatsAppChat,
  createLocalWhatsAppScopedGroup,
  demoteLocalWhatsAppGroupParticipants,
  generateLocalWhatsAppChatPicture,
  markLocalWhatsAppScopedGroupSeen,
  getLocalWhatsAppGroupInvite,
  getLocalWhatsAppGroupPictureAudit,
  getLocalWhatsAppBridgeStatus,
  getLocalWhatsAppQrSvg,
  listLocalWhatsAppChatMessages,
  pageLocalWhatsAppChats,
  pageLocalWhatsAppChatHistory,
  listLocalWhatsAppChats,
  listLocalWhatsAppChatParticipants,
  logoutLocalWhatsAppAccount,
  localWhatsAppUnreadRecoveryIntervalMs,
  probeLocalWhatsAppStore,
  promoteLocalWhatsAppGroupParticipants,
  recoverLocalWhatsAppChatMessages,
  recoverLocalWhatsAppScopedParticipantMessage,
  recoverUnreadLocalWhatsAppMessages,
  sendLocalWhatsAppMessage,
  sendLocalWhatsAppScopedDocument,
  sendLocalWhatsAppScopedFile,
  startConfiguredLocalWhatsAppAccounts,
  startLocalWhatsAppAccount,
  startLocalWhatsAppTyping,
  stopLocalWhatsAppBridge,
  stopLocalWhatsAppTyping,
} from "../packages/connectors/src/whatsapp-local-bridge.js";
import { publicWhatsAppGroupCreateFailure } from "../packages/connectors/src/whatsapp-group-create-evidence.js";
import { publicHistoryReadHealth } from "../packages/connectors/src/whatsapp-history-health.js";
import {
  publicAccessPolicy,
  requireWaServicePolicy,
} from "./orkestr-wa-policy.mjs";

function clean(value = "") {
  return String(value || "").trim();
}

function listenHost(env = process.env) {
  return clean(env.ORKESTR_WA_SERVICE_HOST || env.WA_HTTP_HOST || "127.0.0.1");
}

function listenPort(env = process.env) {
  const parsed = Number(env.ORKESTR_WA_SERVICE_PORT || env.WA_HTTP_PORT || 18914);
  return Number.isFinite(parsed) && parsed > 0 ? Math.floor(parsed) : 18914;
}

export function waWorkerSocketPath(env = process.env) {
  return clean(env.ORKESTR_WA_WORKER_SOCKET);
}

function authToken(env = process.env) {
  return clean(
    env.ORKESTR_WA_WORKER_TOKEN ||
    env.ORKESTR_WA_SERVICE_TOKEN ||
    env.WHATSAPP_BRIDGE_TOKEN ||
    env.WA_HTTP_TOKEN ||
    env.ORKESTR_WHATSAPP_BRIDGE_TOKEN,
  );
}

function authDisabled(env = process.env) {
  return ["1", "true", "yes", "on"].includes(clean(env.ORKESTR_WA_SERVICE_AUTH_DISABLED).toLowerCase());
}

function privateWorkerPolicyBypass(env = process.env) {
  const enabled = clean(env.ORKESTR_WA_WORKER_TRUST_PRIVATE_SOCKET || "1").toLowerCase();
  return Boolean(waWorkerSocketPath(env) && !["0", "false", "no", "off"].includes(enabled));
}

function requireServicePolicy(req, url, env, body = {}, checks = {}) {
  if (privateWorkerPolicyBypass(env)) return { clientId: "connector-mcp-gateway", enforced: true };
  return requireWaServicePolicy(req, url, env, body, checks);
}

function firstConfigured(env = process.env, keys = [], fallback = "") {
  for (const key of keys) {
    const value = clean(env[key]);
    if (value) return value;
  }
  return fallback;
}

export function waServiceRoutingPolicy(env = process.env) {
  const senderAccountId = firstConfigured(env, [
    "ORKESTR_WA_INBOUND_ACCOUNT_ID",
    "ORKESTR_WHATSAPP_INBOUND_ACCOUNT_ID",
    "WHATSAPP_INBOUND_ACCOUNT_ID",
    "ORKESTR_WHATSAPP_SENDER_ACCOUNT_ID",
    "WHATSAPP_SENDER_ACCOUNT_ID",
    "ORKESTR_WHATSAPP_SENDER_ROLE",
    "WHATSAPP_SENDER_ROLE",
  ], "sender");
  const responderAccountId = firstConfigured(env, [
    "ORKESTR_WA_OUTBOUND_ACCOUNT_ID",
    "ORKESTR_WHATSAPP_RESPONDER_ACCOUNT_ID",
    "WHATSAPP_RESPONDER_ACCOUNT_ID",
    "ORKESTR_WHATSAPP_RESPONDER_ROLE",
    "WHATSAPP_RESPONDER_ROLE",
  ], "responder");
  return {
    name: "sender-queues-responder-tools",
    inboundQueueAccountId: senderAccountId,
    outboundAccountId: responderAccountId,
    toolAccountId: responderAccountId,
    injectedInboundAccountId: responderAccountId,
    injectedRouteAccountId: senderAccountId,
    responderQueuesInbound: false,
  };
}

function json(res, status, payload) {
  res.writeHead(status, {
    "content-type": "application/json; charset=utf-8",
    "cache-control": "no-store",
  });
  res.end(JSON.stringify(payload));
}

function healthStatusCode(payload = {}) {
  return payload.ok === false ? 503 : 200;
}

function sendText(res, status, text, contentType = "text/plain; charset=utf-8") {
  res.writeHead(status, { "content-type": contentType, "cache-control": "no-store" });
  res.end(text);
}

async function readJsonBody(req, maxBytes = Infinity) {
  const chunks = [];
  let size = 0;
  for await (const chunk of req) {
    size += chunk.length;
    if (size > maxBytes) throw Object.assign(new Error("wa_request_body_too_large"), {statusCode:413});
    chunks.push(chunk);
  }
  const raw = Buffer.concat(chunks).toString("utf8").trim();
  if (!raw) return {};
  try {
    return JSON.parse(raw);
  } catch {
    const error = new Error("invalid_json_body");
    error.statusCode = 400;
    throw error;
  }
}

function requireAuth(req, env) {
  if (authDisabled(env)) return true;
  const token = authToken(env);
  if (!token) {
    const error = new Error("wa_service_token_required");
    error.statusCode = 503;
    throw error;
  }
  if (clean(req.headers.authorization) !== `Bearer ${token}`) {
    const error = new Error("unauthorized");
    error.statusCode = 401;
    throw error;
  }
  return true;
}

function publicAccount(account = {}) {
  const ready = account.ready === true;
  const runtimeUsable = account.runtimeUsable !== false && ready;
  const chatOpsReady = account.chatOpsReady !== false && runtimeUsable;
  const sendReady = typeof account.sendReady === "boolean"
    ? account.sendReady && runtimeUsable
    : runtimeUsable;
  const inboundReady = typeof account.inboundReady === "boolean"
    ? account.inboundReady && chatOpsReady
    : sendReady && chatOpsReady;
  return {
    id: clean(account.id || account.accountId),
    accountId: clean(account.accountId || account.id),
    label: clean(account.label || account.name || account.accountId || account.id),
    state: clean(account.state || account.status),
    ready,
    authenticated: account.authenticated === true,
    started: account.started === true,
    qrAvailable: account.qrAvailable === true,
    qrUrl: clean(account.qrUrl),
    pairingCode: clean(account.pairingCode),
    pairingCodeUpdatedAt: clean(account.pairingCodeUpdatedAt),
    pairingPhoneNumber: clean(account.pairingPhoneNumber),
    phoneNumber: clean(account.phoneNumber),
    contactId: clean(account.contactId),
    pushName: clean(account.pushName),
    loadingPercent: account.loadingPercent ?? null,
    loadingMessage: clean(account.loadingMessage),
    error: clean(account.error),
    chatOpsReady,
    runtimeUsable,
    sendReady,
    inboundReady,
    updatedAt: clean(account.updatedAt),
    runtimeAccountId: clean(account.runtimeAccountId || account.accountId || account.id),
    legacyRoleAliases: Array.isArray(account.legacyRoleAliases) ? account.legacyRoleAliases.map(clean).filter(Boolean) : [],
    ...(account.groupCreateProtocol ? { groupCreateProtocol: {
      adapter: ["sdk", "group_create_v1"].includes(account.groupCreateProtocol.adapter) ? account.groupCreateProtocol.adapter : "unknown",
      available: account.groupCreateProtocol.available === true,
      version: /^\d+(?:\.\d+){1,5}$/.test(account.groupCreateProtocol.version || "") ? account.groupCreateProtocol.version : "",
      createArity: Number.isInteger(account.groupCreateProtocol.createArity) ? account.groupCreateProtocol.createArity : null,
      bundleLoadable: account.groupCreateProtocol.bundleLoadable === true,
    } } : {}),
    capabilities: account.capabilities && typeof account.capabilities === "object" && !Array.isArray(account.capabilities)
      ? {
          auth: clean(account.capabilities.auth),
          read: clean(account.capabilities.read),
          send: clean(account.capabilities.send),
          inbound: clean(account.capabilities.inbound),
          groupCreate: clean(account.capabilities.groupCreate),
        }
      : {},
    ...publicHistoryReadFields(account),
    provenance: account.provenance && typeof account.provenance === "object" && !Array.isArray(account.provenance)
      ? {
          accountId: clean(account.provenance.accountId),
          ownership: clean(account.provenance.ownership),
          source: clean(account.provenance.source),
          observedAt: clean(account.provenance.observedAt),
          runtimeGeneration: Number(account.provenance.runtimeGeneration || 0) || null,
          workerId: clean(account.provenance.workerId),
          browserId: clean(account.provenance.browserId),
          pageId: clean(account.provenance.pageId),
        }
      : null,
  };
}

function publicHistoryReadFields(account = {}) {
  const historyRead = publicHistoryReadHealth(account.historyRead);
  const warnings = (Array.isArray(account.warnings) ? account.warnings : [])
    .map((warning) => clean(warning).replace(/[^a-z0-9_]/gi, "_").slice(0, 60))
    .filter(Boolean);
  return {
    ...(historyRead ? { historyRead } : {}),
    ...(warnings.length ? { warnings } : {}),
  };
}

function publicHealth(status = {}, env = process.env) {
  const accounts = Array.isArray(status.accounts) ? status.accounts.map(publicAccount) : [];
  return {
    ok: status.ok !== false,
    mode: "local",
    state: clean(status.state || status.status),
    ready: status.ready === true,
    clientReady: status.clientReady === true,
    authenticated: status.authenticated === true,
    qrAvailable: status.qrAvailable === true,
    qrUrl: clean(status.qrUrl),
    maxAccounts: Number.isFinite(Number(status.maxAccounts)) ? Number(status.maxAccounts) : accounts.length,
    accounts,
    routingPolicy: waServiceRoutingPolicy(env),
    accessPolicy: publicAccessPolicy(env),
    activeTypingCount: Number.isFinite(Number(status.activeTypingCount)) ? Number(status.activeTypingCount) : 0,
    activeTyping: Array.isArray(status.activeTyping) ? status.activeTyping : [],
    updatedAt: new Date().toISOString(),
  };
}

function publicDiagnosticHealth(status = {}, env = process.env) {
  const health = publicHealth(status, env);
  return {
    ok: health.ok,
    mode: health.mode,
    state: health.state,
    ready: health.ready,
    clientReady: health.clientReady,
    authenticated: health.authenticated,
    chatOpsReady: health.chatOpsReady,
    runtimeUsable: health.runtimeUsable,
    qrAvailable: health.qrAvailable,
    qrUrl: health.qrUrl,
    observedAt: new Date().toISOString(),
    readOnly: true,
    accounts: (health.accounts || []).map((account) => ({
      id: clean(account.id || account.accountId),
      label: clean(account.label),
      state: clean(account.state),
      ready: account.ready,
      authenticated: account.authenticated,
      started: account.started,
      qrAvailable: account.qrAvailable,
      qrUrl: account.qrUrl,
      runtimeUsable: account.runtimeUsable,
      chatOpsReady: account.chatOpsReady,
      sendReady: account.sendReady,
      inboundReady: account.inboundReady,
      runtimeAccountId: account.runtimeAccountId,
      legacyRoleAliases: account.legacyRoleAliases,
      capabilities: account.capabilities && typeof account.capabilities === "object" ? account.capabilities : {},
      provenance: account.provenance && typeof account.provenance === "object" ? account.provenance : null,
      ...publicHistoryReadFields(account),
      ...(account.groupCreateProtocol ? { groupCreateProtocol: account.groupCreateProtocol } : {}),
      error: clean(account.error).replace(/[^a-z0-9_:-]/gi, "_").slice(0, 120),
    })),
  };
}

function maybeAccountId(url, fallback = "") {
  return clean(url.searchParams.get("accountId") || fallback);
}

function routeMatch(pathname, pattern) {
  const left = pathname.split("/").filter(Boolean);
  const right = pattern.split("/").filter(Boolean);
  if (left.length !== right.length) return null;
  const params = {};
  for (let index = 0; index < right.length; index += 1) {
    const expected = right[index];
    const actual = left[index];
    if (expected.startsWith(":")) {
      params[expected.slice(1)] = decodeURIComponent(actual);
    } else if (expected !== actual) {
      return null;
    }
  }
  return params;
}

const defaultBridge = {
  addLocalWhatsAppGroupParticipants,
  completeLocalWhatsAppGroupSetup,
  createLocalWhatsAppChat,
  createLocalWhatsAppScopedGroup,
  demoteLocalWhatsAppGroupParticipants,
  generateLocalWhatsAppChatPicture,
  markLocalWhatsAppScopedGroupSeen,
  getLocalWhatsAppGroupInvite,
  getLocalWhatsAppGroupPictureAudit,
  getLocalWhatsAppBridgeStatus,
  getLocalWhatsAppQrSvg,
  listLocalWhatsAppChatMessages,
  pageLocalWhatsAppChats,
  pageLocalWhatsAppChatHistory,
  listLocalWhatsAppChats,
  listLocalWhatsAppChatParticipants,
  logoutLocalWhatsAppAccount,
  probeLocalWhatsAppStore,
  promoteLocalWhatsAppGroupParticipants,
  recoverLocalWhatsAppChatMessages,
  recoverLocalWhatsAppScopedParticipantMessage,
  recoverUnreadLocalWhatsAppMessages,
  sendLocalWhatsAppMessage,
  sendLocalWhatsAppScopedDocument,
  sendLocalWhatsAppScopedFile,
  startLocalWhatsAppAccount,
  startLocalWhatsAppTyping,
  stopLocalWhatsAppTyping,
};

async function handleRequest(req, res, env, bridge, scoped = scopedNativeWorker(env)) {
  const method = clean(req.method || "GET").toUpperCase();
  const url = new URL(req.url || "/", "http://orkestr-wa.local");
  if (isScopedGroupSeenPost(method, url.pathname)) {
    if (scoped?.accountId !== "sender" || !waWorkerSocketPath(env) || req.socket.localAddress !== undefined || authDisabled(env)) {
      throw Object.assign(new Error("scoped_worker_operation_denied"), { statusCode: 403 });
    }
    requireAuth(req, env);
    const body = await readJsonBody(req, 1024);
    const consumed = req.headers["x-orkestr-consumed-wa"];
    const seenOperator = req.headers["x-orkestr-operator"];
    const {chatId} = scoped.checkRequest(method, url, body, consumed, seenOperator);
    requireServicePolicy(req, url, env, body, { accounts: [scoped.accountId], recipients: [chatId], recipientScope: "history" });
    return json(res, 200, await bridge.markLocalWhatsAppScopedGroupSeen({
      accountId: scoped.accountId, chatId, url, request: body, consumed, operator: seenOperator, env,
    }));
  }
  if (scoped && !(method === "POST" && (["/send-text", "/send-document", "/send-file", "/chats"].includes(url.pathname)
      || /^\/accounts\/[^/]+\/chats\/[^/]+\/recover-participant-message$/.test(url.pathname)))) scoped.checkRequest(method, url);
  if (method === "GET" && (url.pathname === "/" || url.pathname === "/health")) {
    requireAuth(req, env);
    const health = publicHealth(await bridge.getLocalWhatsAppBridgeStatus(env, { probeChatOps: false }), env);
    return json(res, healthStatusCode(health), health);
  }
  if (method === "GET" && (url.pathname === "/diagnostics/health" || url.pathname === "/api/diagnostics/health")) {
    requireAuth(req, env);
    const health = publicDiagnosticHealth(await bridge.getLocalWhatsAppBridgeStatus(env, {
      probeChatOps: true,
      read: true,
      force: url.searchParams.get("force") === "1",
      readOnly: url.searchParams.get("readOnly") !== "0",
    }), env);
    return json(res, healthStatusCode(health), health);
  }
  if (method === "GET" && (url.pathname === "/accounts" || url.pathname === "/api/dashboard")) {
    requireAuth(req, env);
    const health = publicHealth(await bridge.getLocalWhatsAppBridgeStatus(env, { probeChatOps: true }), env);
    return json(res, 200, { ok: true, state: health.state, accounts: health.accounts, routingPolicy: health.routingPolicy, accessPolicy: health.accessPolicy });
  }
  if (method === "GET" && url.pathname === "/qr.svg") {
    requireAuth(req, env);
    requireServicePolicy(req, url, env, {}, { accounts: [maybeAccountId(url)], pairing: true });
    const svg = await bridge.getLocalWhatsAppQrSvg(maybeAccountId(url), env);
    if (!svg) return json(res, 404, { ok: false, error: "whatsapp_qr_not_available" });
    return sendText(res, 200, svg, "image/svg+xml; charset=utf-8");
  }

  let params = routeMatch(url.pathname, "/accounts/:accountId/start") ||
    routeMatch(url.pathname, "/accounts/:accountId/start-phone") ||
    routeMatch(url.pathname, "/accounts/:accountId/pairing-session") ||
    routeMatch(url.pathname, "/accounts/:accountId/reconnect");
  if (method === "POST" && params) {
    requireAuth(req, env);
    const body = await readJsonBody(req);
    if (scoped) scoped.checkRequest(method, url, body);
    requireServicePolicy(req, url, env, body, { accounts: [params.accountId], pairing: true });
    const account = await bridge.startLocalWhatsAppAccount(params.accountId, env, {
      resetRuntime: body.resetRuntime === true || url.pathname.endsWith("/reconnect"),
      phoneNumber: clean(body.phoneNumber || body.phone),
      showNotification: body.showNotification !== false,
      intervalMs: Number(body.intervalMs || 0) || undefined,
      authReadyTimeoutMs: Number(body.authReadyTimeoutMs || body.authTimeoutMs || 0) || undefined,
    });
    return json(res, 202, { ok: true, account: publicAccount(account) });
  }

  params = routeMatch(url.pathname, "/accounts/:accountId/logout") ||
    routeMatch(url.pathname, "/accounts/:accountId/disconnect");
  if (method === "POST" && params) {
    requireAuth(req, env);
    requireServicePolicy(req, url, env, {}, { accounts: [params.accountId], manageAccounts: true });
    return json(res, 200, { ok: true, account: publicAccount(await bridge.logoutLocalWhatsAppAccount(params.accountId, env)) });
  }

  params = routeMatch(url.pathname, "/accounts/:accountId/chats");
  if (method === "GET" && params) {
    requireAuth(req, env);
    requireServicePolicy(req, url, env, {}, { accounts: [params.accountId] });
    return json(res, 200, await bridge.listLocalWhatsAppChats(params.accountId, env));
  }

  params = routeMatch(url.pathname, "/accounts/:accountId/chats/page");
  if (method === "GET" && params) {
    requireAuth(req, env);
    // Only reachable on a scoped worker for an owner-authorized read-all thread (policy checked above).
    if (!scoped) return json(res, 403, { ok: false, error: "read_all_not_configured" });
    return json(res, 200, { ...(await bridge.pageLocalWhatsAppChats({
      accountId: params.accountId,
      source: clean(url.searchParams.get("source")) || "chats",
      cursor: clean(url.searchParams.get("cursor")),
      limit: url.searchParams.get("limit") ?? undefined,
      unreadOnly: url.searchParams.get("unread") === "1",
      env,
    })), ok: true });
  }

  params = routeMatch(url.pathname, "/accounts/:accountId/chats/:chatId/history");
  if (method === "GET" && params && scoped && url.searchParams.get("page") === "1") {
    requireAuth(req, env);
    return json(res, 200, { ...(await bridge.pageLocalWhatsAppChatHistory({
      accountId: params.accountId,
      chatId: params.chatId,
      before: clean(url.searchParams.get("before")),
      limit: url.searchParams.get("limit") ?? undefined,
      env,
    })), ok: true });
  }
  if (method === "GET" && params) {
    requireAuth(req, env);
    requireServicePolicy(req, url, env, {}, { accounts: [params.accountId], recipients: [params.chatId], recipientScope: "history" });
    return json(res, 200, await bridge.listLocalWhatsAppChatMessages({
      accountId: params.accountId,
      chatId: params.chatId,
      limit: Number(url.searchParams.get("limit") || 30) || 30,
      env,
    }));
  }

  params = routeMatch(url.pathname, "/accounts/:accountId/diagnostics/store-probe");
  if (method === "GET" && params) {
    requireAuth(req, env);
    const chatId = clean(url.searchParams.get("chatId"));
    if (!chatId) return json(res, 400, { ok: false, error: "whatsapp_chat_id_required" });
    requireServicePolicy(req, url, env, {}, { accounts: [params.accountId], recipients: [chatId], recipientScope: "history" });
    if (typeof bridge.probeLocalWhatsAppStore !== "function") return json(res, 501, { ok: false, error: "whatsapp_store_probe_unavailable" });
    return json(res, 200, await bridge.probeLocalWhatsAppStore({
      accountId: params.accountId,
      chatId,
      attemptLoad: url.searchParams.get("attemptLoad") !== "0",
      env,
    }));
  }

  params = routeMatch(url.pathname, "/accounts/:accountId/chats/:chatId/participants");
  if (method === "GET" && params) {
    requireAuth(req, env);
    requireServicePolicy(req, url, env, {}, { accounts: [params.accountId], recipients: [params.chatId], recipientScope: "history" });
    return json(res, 200, await bridge.listLocalWhatsAppChatParticipants({
      accountId: params.accountId,
      chatId: params.chatId,
      env,
    }));
  }
  if (method === "POST" && params) {
    requireAuth(req, env);
    const body = await readJsonBody(req);
    const participantIds = [
      ...(Array.isArray(body.participantIds) ? body.participantIds : []),
      ...(Array.isArray(body.participants) ? body.participants : []),
    ].map(clean).filter(Boolean);
    requireServicePolicy(req, url, env, body, { accounts: [params.accountId], recipients: [params.chatId], recipientScope: "history" });
    return json(res, 200, await bridge.addLocalWhatsAppGroupParticipants({
      accountId: params.accountId,
      chatId: params.chatId,
      participantIds,
      autoSendInviteV4: body.autoSendInviteV4 !== false,
      comment: clean(body.comment),
      env,
    }));
  }

  params = routeMatch(url.pathname, "/accounts/:accountId/chats/picture-audit");
  if (method === "POST" && params) {
    requireAuth(req, env);
    const body = await readJsonBody(req);
    const chatIds = Array.isArray(body.chatIds) ? body.chatIds.map(clean).filter(Boolean) : [];
    requireServicePolicy(req, url, env, body, {
      accounts: [params.accountId],
      recipients: chatIds.length ? chatIds : ["*"],
      recipientScope: "history",
    });
    return json(res, 200, await bridge.getLocalWhatsAppGroupPictureAudit({
      accountId: params.accountId,
      chatIds,
      env,
    }));
  }

  params = routeMatch(url.pathname, "/accounts/:accountId/chats/:chatId/picture");
  if (method === "POST" && params) {
    requireAuth(req, env);
    const body = await readJsonBody(req);
    requireServicePolicy(req, url, env, body, { accounts: [params.accountId], recipients: [params.chatId], recipientScope: "history" });
    return json(res, 200, await bridge.generateLocalWhatsAppChatPicture({
      accountId: params.accountId,
      chatId: params.chatId,
      title: clean(body.title || body.name),
      env,
    }));
  }

  params = routeMatch(url.pathname, "/accounts/:accountId/chats/:chatId/invite");
  if (method === "GET" && params) {
    requireAuth(req, env);
    requireServicePolicy(req, url, env, {}, { accounts: [params.accountId], recipients: [params.chatId], recipientScope: "history" });
    return json(res, 200, await bridge.getLocalWhatsAppGroupInvite({
      accountId: params.accountId,
      chatId: params.chatId,
      env,
    }));
  }

  params = routeMatch(url.pathname, "/accounts/:accountId/chats/:chatId/admins/demote");
  if (method === "POST" && params) {
    requireAuth(req, env);
    const body = await readJsonBody(req);
    const participantIds = [
      ...(Array.isArray(body.participantIds) ? body.participantIds : []),
      ...(Array.isArray(body.participants) ? body.participants : []),
    ].map(clean).filter(Boolean);
    requireServicePolicy(req, url, env, body, { accounts: [params.accountId], recipients: [params.chatId], recipientScope: "history" });
    return json(res, 200, await bridge.demoteLocalWhatsAppGroupParticipants({
      accountId: params.accountId,
      chatId: params.chatId,
      participantIds,
      env,
    }));
  }

  params = routeMatch(url.pathname, "/accounts/:accountId/chats/:chatId/admins");
  if (method === "POST" && params) {
    requireAuth(req, env);
    const body = await readJsonBody(req);
    const participantIds = [
      ...(Array.isArray(body.participantIds) ? body.participantIds : []),
      ...(Array.isArray(body.participants) ? body.participants : []),
    ].map(clean).filter(Boolean);
    requireServicePolicy(req, url, env, body, { accounts: [params.accountId], recipients: [params.chatId], recipientScope: "history" });
    return json(res, 200, await bridge.promoteLocalWhatsAppGroupParticipants({
      accountId: params.accountId,
      chatId: params.chatId,
      participantIds,
      env,
    }));
  }

  params = routeMatch(url.pathname, "/accounts/:accountId/chats/:chatId/recover-participant-message");
  if (method === "POST" && params) {
    requireAuth(req, env);
    const body = await readJsonBody(req);
    if (!scoped) throw Object.assign(new Error("scoped_worker_required"), {statusCode:403});
    scoped.checkRequest(method, url, body);
    requireServicePolicy(req, url, env, body, {accounts:[params.accountId],recipients:[params.chatId],recipientScope:"history"});
    return json(res, 200, await bridge.recoverLocalWhatsAppScopedParticipantMessage({
      accountId:params.accountId,chatId:params.chatId,request:body,env,
    }));
  }

  params = routeMatch(url.pathname, "/accounts/:accountId/chats/:chatId/recover");
  if (method === "POST" && params) {
    requireAuth(req, env);
    const body = await readJsonBody(req);
    requireServicePolicy(req, url, env, body, { accounts: [params.accountId], recipients: [params.chatId], recipientScope: "history" });
    return json(res, 200, await bridge.recoverLocalWhatsAppChatMessages({
      accountId: params.accountId,
      chatId: params.chatId,
      limit: Number(body.limit || 20) || 20,
      unreadOnly: body.unreadOnly !== false,
      markSeen: body.markSeen !== false,
      eventIds: Array.isArray(body.eventIds) ? body.eventIds : [],
      env,
    }));
  }

  params = routeMatch(url.pathname, "/api/chats/:chatId/history");
  if (method === "GET" && params) {
    requireAuth(req, env);
    requireServicePolicy(req, url, env, {}, { accounts: [maybeAccountId(url)], recipients: [params.chatId], recipientScope: "history" });
    return json(res, 200, await bridge.listLocalWhatsAppChatMessages({
      accountId: maybeAccountId(url),
      chatId: params.chatId,
      limit: Number(url.searchParams.get("limit") || 30) || 30,
      env,
    }));
  }

  params = routeMatch(url.pathname, "/api/chats/:chatId/meta");
  if (method === "GET" && params) {
    requireAuth(req, env);
    requireServicePolicy(req, url, env, {}, { accounts: [maybeAccountId(url)], recipients: [params.chatId], recipientScope: "history" });
    const payload = await bridge.listLocalWhatsAppChatParticipants({
      accountId: maybeAccountId(url),
      chatId: params.chatId,
      env,
    });
    return json(res, 200, { ...payload, ok: true, isGroup: /@g\.us$/i.test(params.chatId) });
  }

  if (method === "POST" && (url.pathname === "/send-text" || url.pathname === "/send-media")) {
    requireAuth(req, env);
    const body = await readJsonBody(req);
    if (scoped) scoped.checkRequest(method, url, body);
    const paths = Array.isArray(body.paths)
      ? body.paths.map(clean).filter(Boolean)
      : [clean(body.path)].filter(Boolean);
    requireServicePolicy(req, url, env, body, { accounts: [body.accountId], recipients: [body.to || body.chatId], recipientScope: "send" });
    return json(res, 200, await bridge.sendLocalWhatsAppMessage({
      accountId: clean(body.accountId),
      chatId: clean(body.to || body.chatId),
      text: clean(body.text),
      mentions: Array.isArray(body.mentions) ? body.mentions.map(clean).filter(Boolean) : [],
      attachments: paths.map((filePath) => ({ path: filePath })),
      crossAccountEchoSuppression: body.crossAccountEchoSuppression !== false,
      ...(scoped ? { scopedRequest: { requestId: body.requestId, parentId: body.parentId, ...(body.notificationId ? { notificationId: body.notificationId } : {}), ...(body.quotedMessageId ? { quotedMessageId: body.quotedMessageId } : {}), ...(body.threadId ? { threadId: body.threadId } : {}), ...(body.operatorNotice === true ? { operatorNotice: true } : {}) } } : {}),
      env,
    }));
  }

  // Scoped workers only: the full text of a long group reply as one document.
  if (method === "POST" && url.pathname === "/send-document") {
    requireAuth(req, env);
    const body = await readJsonBody(req);
    if (!scoped) return json(res, 404, { ok: false, error: "not_found" });
    scoped.checkRequest(method, url, body);
    requireServicePolicy(req, url, env, body, { accounts: [body.accountId], recipients: [body.to], recipientScope: "send" });
    return json(res, 200, await bridge.sendLocalWhatsAppScopedDocument({
      accountId: clean(body.accountId),
      chatId: clean(body.to),
      document: { filename: body.filename, mimetype: body.mimetype, text: body.text },
      scopedRequest: { requestId: body.requestId, parentId: body.parentId, ...(body.notificationId ? { notificationId: body.notificationId } : {}) },
      env,
    }));
  }

  // Scoped workers only: a file the assistant attached to a group reply.
  if (method === "POST" && url.pathname === "/send-file") {
    requireAuth(req, env);
    const body = await readJsonBody(req);
    if (!scoped) return json(res, 404, { ok: false, error: "not_found" });
    scoped.checkRequest(method, url, body);
    requireServicePolicy(req, url, env, body, { accounts: [body.accountId], recipients: [body.to], recipientScope: "send" });
    return json(res, 200, await bridge.sendLocalWhatsAppScopedFile({
      accountId: clean(body.accountId),
      chatId: clean(body.to),
      file: { path: body.path, filename: body.filename, mimetype: body.mimetype, sha256: body.sha256 },
      scopedRequest: { requestId: body.requestId, parentId: body.parentId },
      env,
    }));
  }

  if (method === "POST" && url.pathname === "/typing") {
    requireAuth(req, env);
    const body = await readJsonBody(req);
    const accountId = clean(body.accountId);
    const chatId = clean(body.to || body.chatId);
    const state = clean(body.state).toLowerCase();
    if (!chatId) {
      const error = new Error("whatsapp_chat_id_required");
      error.statusCode = 400;
      throw error;
    }
    if (!["composing", "paused"].includes(state)) {
      const error = new Error("whatsapp_typing_state_invalid");
      error.statusCode = 400;
      throw error;
    }
    requireServicePolicy(req, url, env, body, { accounts: [accountId], recipients: [chatId], recipientScope: "send" });
    return json(res, 200, state === "composing"
      ? await bridge.startLocalWhatsAppTyping({ accountId, chatId, env })
      : await bridge.stopLocalWhatsAppTyping({ accountId, chatId, env }));
  }

  params = routeMatch(url.pathname, "/accounts/:accountId/chats/:chatId/setup");
  if (method === "POST" && params) {
    requireAuth(req, env);
    const body = await readJsonBody(req);
    const adminParticipantIds = Array.isArray(body.adminParticipantIds) ? body.adminParticipantIds.map(clean).filter(Boolean) : [];
    requireServicePolicy(req, url, env, body, {
      accounts: [params.accountId],
      recipients: adminParticipantIds,
      recipientScope: "createChat",
    });
    return json(res, 200, await bridge.completeLocalWhatsAppGroupSetup({
      accountId: params.accountId,
      chatId: params.chatId,
      title: clean(body.name || body.title),
      adminParticipantIds,
      generatePicture: body.generatePicture !== false,
      env,
    }));
  }

  if (method === "POST" && url.pathname === "/chats") {
    requireAuth(req, env);
    const body = await readJsonBody(req);
    if (scoped) {
      // Owner-only groups through the worker's journaled creation; anything else is denied.
      scoped.checkRequest(method, url, body);
      return json(res, 201, await bridge.createLocalWhatsAppScopedGroup({ request: body, env }));
    }
    const participants = Array.isArray(body.participantIds) ? body.participantIds.map(clean).filter(Boolean) : [];
    requireServicePolicy(req, url, env, body, {
      accounts: [body.senderAccountId || body.accountId, body.responderAccountId].filter(Boolean),
      recipients: participants,
      recipientScope: "createChat",
    });
    return json(res, 201, await bridge.createLocalWhatsAppChat({
      name: clean(body.name),
      senderAccountId: clean(body.senderAccountId || body.accountId),
      responderAccountId: clean(body.responderAccountId),
      participantIds: participants,
      adminParticipantIds: Array.isArray(body.adminParticipantIds) ? body.adminParticipantIds.map(clean).filter(Boolean) : [],
      promoteParticipantsAsAdmins: body.promoteParticipantsAsAdmins === true,
      generatePicture: body.generatePicture !== false,
      deferSetup: body.deferSetup === true,
      operationId: clean(body.operationId),
      correlationId: clean(body.correlationId),
      env,
    }));
  }

  return json(res, 404, { ok: false, error: "unsupported_wa_service_route" });
}

export function createOrkestrWaService({ env = process.env, bridge = defaultBridge, scoped } = {}) {
  return http.createServer(async (req, res) => {
    try {
      await handleRequest(req, res, env, bridge, scoped);
    } catch (error) {
      const status = Number(error?.statusCode || error?.status || 500);
      json(res, Number.isInteger(status) && status >= 400 && status < 600 ? status : 500, {
        ok: false,
        error: clean(error?.message || String(error)) || "wa_service_error",
        auditEvent: error?.auditEvent || undefined,
        partialDelivery: publicWhatsAppPartialDelivery(error?.partialDelivery) || undefined,
        groupCreateFailure: publicWhatsAppGroupCreateFailure(error) || undefined,
      });
    }
  });
}

export async function runOrkestrWaService(env = process.env) {
  const server = createOrkestrWaService({ env });
  const socketPath = waWorkerSocketPath(env);
  const recoveryTimer = setInterval(() => {
    void recoverUnreadLocalWhatsAppMessages(env).catch((error) => {
      console.error(`orkestr-wa inbound recovery failed: ${error?.message || String(error)}`);
    });
  }, localWhatsAppUnreadRecoveryIntervalMs(env));
  recoveryTimer.unref?.();
  const shutdown = async () => {
    clearInterval(recoveryTimer);
    server.close();
    await stopLocalWhatsAppBridge(env).catch(() => {});
    if (socketPath) await fs.unlink(socketPath).catch(() => {});
    process.exit(0);
  };
  process.once("SIGINT", shutdown);
  process.once("SIGTERM", shutdown);
  await startConfiguredLocalWhatsAppAccounts(env).catch((error) => {
    console.error(`orkestr-wa autostart failed: ${error?.stack || error?.message || String(error)}`);
  });
  void recoverUnreadLocalWhatsAppMessages(env, { force: true }).catch((error) => {
    console.error(`orkestr-wa startup inbound recovery failed: ${error?.message || String(error)}`);
  });
  if (socketPath) {
    await fs.mkdir(path.dirname(socketPath), { recursive: true, mode: 0o750 });
    await fs.unlink(socketPath).catch((error) => {
      if (error?.code !== "ENOENT") throw error;
    });
    server.listen(socketPath, async () => {
      await fs.chmod(socketPath, 0o660).catch(() => {});
      console.log(`orkestr-wa worker listening on ${socketPath}`);
    });
  } else {
    server.listen(listenPort(env), listenHost(env), () => {
      console.log(`orkestr-wa service listening on ${listenHost(env)}:${listenPort(env)}`);
    });
  }
}

if (import.meta.url === `file://${process.argv[1]}`) {
  runOrkestrWaService().catch((error) => {
    console.error(error?.stack || error?.message || String(error));
    process.exit(1);
  });
}
