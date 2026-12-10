import { scopedNativeWorker, createPreservingNativeAuth } from './whatsapp-scoped-native-worker.js';
import { historyPage, listAllChats } from './whatsapp-scoped-direct-chats.js';
import { authenticationFailureEvidence } from './whatsapp-auth-failure-evidence.js';
import { autoConnectHomeChat } from "./whatsapp-auto-home-chat.js";
import { chromeLockFromOtherHost, chromeLockHost, retireLoggedOutSession } from "./whatsapp-session-recovery.js";
import fs from "node:fs/promises";
import fsSync from "node:fs";
import { whatsappChromeMissingHint, whatsappChromePath } from "./whatsapp-chrome-path.js";
import { whatsappQuotedContext } from "./whatsapp-quoted-context.js";
import path from "node:path";
import { publicWhatsAppPartialDelivery, whatsappFailureEvidence, whatsappOperatorFailureDiagnostic } from "./whatsapp-delivery-evidence.js";
import { dataPaths, ensureDataDirs } from "../../storage/src/paths.js";
import { appendEvent, readJson, writeJson, writeSecretJson } from "../../storage/src/store.js";
import { withStorageFileLock } from "../../storage/src/storage-lock.js";
import { isRoutableWhatsAppConversationId } from "./whatsapp-identifiers.js";
import { issueWhatsAppRepairIntent } from "./whatsapp-repair-intent.js";
import { requestThreadInputDelivery } from "../../core/src/runtime-leases.js";
import { processApiAgentThreadInput, threadUsesApiAgent } from "../../core/src/tenant-api-agent.js";
import { listTenantWhatsAppRoutes, tenantWhatsAppInboundForwardRoute } from "../../core/src/tenant-whatsapp-routing.js";
import { attachRoutingFailure, normalizeRoutingFailure, routingFailureFromError } from "../../core/src/routing-failures.js";
import { recordRouterTraceEvent, routerTraceIdFor, turnIdFor } from "../../core/src/router-traces.js";
import { recordWatcherAlert } from "../../core/src/watcher-alerts.js";
import { exactSecurityApproveChallengeId } from "../../core/src/raw-terminal-commands.js";
import { publicHttpUrl, tenantPublicSetupUrl } from "../../core/src/tenant-public-urls.js";
import { getThread, listThreads } from "../../core/src/threads.js";
import { setGeneratedLocalWhatsAppGroupPicture } from "./whatsapp-chat-picture.js";
import { auditLocalWhatsAppGroupPictures } from "./whatsapp-group-picture-audit.js";
import { provisionWhatsAppGroupSetup } from "./whatsapp-group-setup.js";
import { createWhatsAppGroupWithClient, inspectWhatsAppGroupCreateProtocol } from "./whatsapp-group-create-client.js";
import {
  unknownWhatsAppGroupAccountError,
  publicWhatsAppGroupCreateFailure,
  adaptWhatsAppGroupCreateResult,
  whatsappGroupCreateFailureEnvelope,
} from "./whatsapp-group-create-evidence.js";
import { attestWhatsAppRuntimeProvenance } from "./whatsapp-runtime-provenance.js";
import { clearWhatsAppAccountPaired, markWhatsAppAccountPaired } from "./whatsapp-paired-accounts.js";
import { sendGmailMessage } from "./google-workspace.js";
import { enrichGmailTokenAccount, readGmailToken } from "./gmail.js";
import { listHostNativeGmailAccounts, sendHostNativeGmailMessage } from "./gmail-host-native.js";
import { connectorAuthStatus } from "./connector-auth.js";
import { listConnectorScopePaths } from "./connector-storage.js";
import { claimWhatsAppInboundFailureNotice } from "./whatsapp-inbound-notice-ledger.js";
import { createInboundMediaDiagnostics } from "./whatsapp-inbound-media-diagnostics.js";
import { augmentShortHistory, findMessageBeyondMemory } from "./whatsapp-history-read.js";
import { historyReadHealth, historyReadWarnings, resetHistoryReadHealthForTest } from "./whatsapp-history-health.js";
import { runLocalWhatsAppStoreProbe } from "./whatsapp-store-probe.js";
import { browserBlobInboundMedia, browserStoreInboundMedia, requestInboundMediaReupload } from "./whatsapp-inbound-media-browser.js";
import { inboundMediaProcessingGate, markInboundMediaDelivered } from "./whatsapp-inbound-media-state.js";
import { runDueInboundMediaRetries, settleInboundMediaDownloadFailure } from "./whatsapp-inbound-media-retry.js";
import { confirmSentMessageById } from "./whatsapp-send-confirmation.js";
import { resetTypingClearSuspension, suspendTypingClear, typingClearSuspended } from "./whatsapp-typing-clear-backoff.js";
import {
  forgetPendingOutboundAttachmentEcho,
  hasPendingOutboundAttachmentEcho,
  rememberPendingOutboundAttachmentEcho,
  resetPendingOutboundAttachmentEchoes,
  settlePendingOutboundAttachmentEcho,
  waitForPendingOutboundAttachmentEchoes,
} from "./whatsapp-pending-media-echo.js";
import {
  bindingAccountIds as whatsappBindingAccountIds,
  whatsappBindingIsRouteEligible,
} from "./whatsapp-inbound-routing.js";
import { readWhatsAppConnectorAccounts, validWhatsAppConnectorAccountId } from "./whatsapp-account-registry.js";
import {
  claimTransformedMediaEchoTerminalReplayAudit,
  filterTransformedMediaEchoAttachments,
  recordTransformedMediaEchoTerminalReplayAudit,
  rememberTransformedOutboundMediaEcho,
} from "./whatsapp-media-echo.js";

export const localWhatsAppAccountIds = ["account-1", "account-2"];
export const localWhatsAppBridgeBasePath = "/api/connectors/whatsapp/bridge";

const runtimes = new Map();
const accountStates = new Map();
const outboundMessageIds = new Set();
const outboundMessageTextKeys = new Map();
const outboundAttachmentKeys = new Map();
const outboundAttachmentSizeKeys = new Map();
const inboundFailureNoticeKeys = new Set();
const inboundForwardLedgerKeys = new Set();
const typingSessions = new Map();
const typingStartPromises = new Map();
const typingClearRetryTimers = new Map();
const localWhatsAppRuntimeRecoveryInFlight = new Map();
const localWhatsAppScheduledRecoveryTimers = new Map();
const inboundForwardHealthCache = new Map();
const localWhatsAppStartPromises = new Map();
const localWhatsAppRuntimeUnhandledRejections = new WeakSet();
const localWhatsAppPairingRequiredNotificationAttempts = new Map();
// Repair QR email cooldown is now persisted to disk to survive server restarts (ORK-513).
// Key pattern: "${accountId}:repair_qr_email". Value: lastSentMs (Unix ms timestamp).
function repairQrCooldownFilePath(env) {
  return `${dataPaths(env).secrets}/whatsapp-repair-cooldown.json`;
}

async function readRepairQrLastSentMs(key, env) {
  const data = await readJson(repairQrCooldownFilePath(env), {});
  return Number(data[key] || 0);
}

async function writeRepairQrLastSentMs(key, nowMs, env) {
  const filePath = repairQrCooldownFilePath(env);
  await withStorageFileLock(filePath, async () => {
    const data = await readJson(filePath, {});
    await writeSecretJson(filePath, { ...data, [key]: nowMs });
  });
}
let runtimeRecoveryHooksForTest = null;
let typingSessionGeneration = 0;
let localWhatsAppRuntimeGeneration = 0;

function nowIso() {
  return new Date().toISOString();
}

function rejectedWhatsAppGroupCreateFailure({ operationId = "", code = "", clientVersion = "", correlationId = "" } = {}) {
  const failure = whatsappGroupCreateFailureEnvelope({
    operationId,
    stage: "prepared",
    error: code,
    clientVersion,
    correlationId,
  });
  return {
    ...failure,
    resultKind: "not_dispatched",
    externalOutcome: "not_created",
    retryable: true,
    nextAction: "restore_sender_capability",
  };
}

function splitAccountList(value) {
  return String(value || "")
    .split(/[\s,]+/g)
    .map((item) => item.trim())
    .filter(Boolean);
}

export function localWhatsAppAccountIdsForEnv(env = process.env) {
  const configured = splitAccountList(env.ORKESTR_WHATSAPP_ACCOUNT_IDS || env.WHATSAPP_LOCAL_ACCOUNT_IDS);
  return configured.length ? [...new Set(configured)] : localWhatsAppAccountIds;
}

function strictLocalWhatsAppAccountIds(env = process.env) {
  const raw = String(env.ORKESTR_WHATSAPP_STRICT_ACCOUNT_IDS || env.WHATSAPP_LOCAL_STRICT_ACCOUNT_IDS || "").trim().toLowerCase();
  return ["1", "true", "yes", "on"].includes(raw);
}

function uniqueAccountIds(values = []) {
  const seen = new Set();
  const result = [];
  for (const value of values) {
    const text = String(value || "").trim();
    const key = text.toLowerCase();
    if (!text || seen.has(key)) continue;
    seen.add(key);
    result.push(text);
  }
  return result;
}

async function persistentLocalWhatsAppAccountIds(env = process.env) {
  const accounts = await readWhatsAppConnectorAccounts(env).catch(() => []);
  return uniqueAccountIds(accounts
    .map((account) => String(account.accountId || account.id || "").trim())
    .filter((accountId) => validWhatsAppConnectorAccountId(accountId)));
}

async function managedLocalWhatsAppAccountIds(env = process.env) {
  const configured = localWhatsAppAccountIdsForEnv(env);
  if (strictLocalWhatsAppAccountIds(env)) return configured;
  return uniqueAccountIds([
    ...configured,
    ...(await persistentLocalWhatsAppAccountIds(env)),
  ]);
}

function accountClientIdMap(env = process.env) {
  const pairs = splitAccountList(env.ORKESTR_WHATSAPP_ACCOUNT_CLIENT_IDS || env.WHATSAPP_LOCAL_ACCOUNT_CLIENT_IDS);
  return new Map(pairs.map((pair) => {
    const [accountId, ...clientIdParts] = pair.split(":");
    return [String(accountId || "").trim(), clientIdParts.join(":").trim()];
  }).filter(([accountId, clientId]) => accountId && clientId));
}

function clientIdForAccount(accountId, env = process.env) {
  return accountClientIdMap(env).get(accountId) || accountId;
}

function accountSessionRootMap(env = process.env) {
  const pairs = splitAccountList(env.ORKESTR_WHATSAPP_ACCOUNT_SESSION_ROOTS || env.WHATSAPP_LOCAL_ACCOUNT_SESSION_ROOTS);
  return new Map(pairs.map((pair) => {
    const [accountId, ...rootParts] = pair.split(":");
    return [String(accountId || "").trim(), rootParts.join(":").trim()];
  }).filter(([accountId, root]) => accountId && root));
}

function sessionRootForAccount(accountId, env = process.env) {
  return accountSessionRootMap(env).get(accountId) || sessionRoot(env);
}

function localAuthSessionDirForAccount(accountId, env = process.env) {
  const clientId = clientIdForAccount(accountId, env);
  return path.join(sessionRootForAccount(accountId, env), `session-${clientId}`);
}

function sessionRootAlreadyIncludesClient(accountId, env = process.env) {
  const root = sessionRootForAccount(accountId, env);
  const clientId = clientIdForAccount(accountId, env);
  return path.basename(root) === `session-${clientId}`;
}

function sameOrInsidePath(parent, child) {
  const base = path.resolve(String(parent || ""));
  const candidate = path.resolve(String(child || ""));
  if (!base || !candidate) return false;
  if (candidate === base) return true;
  const relative = path.relative(base, candidate);
  return Boolean(relative) && !relative.startsWith("..") && !path.isAbsolute(relative);
}

function localWhatsAppChromeProfileDirsForAccount(accountId, env = process.env) {
  const dirs = [localAuthSessionDirForAccount(accountId, env)];
  if (sessionRootAlreadyIncludesClient(accountId, env)) dirs.push(sessionRootForAccount(accountId, env));
  return [...new Set(dirs.map((dir) => path.resolve(dir)))];
}

function legacyResponderRole(env = process.env) {
  return String(env.ORKESTR_WHATSAPP_RESPONDER_ROLE || env.WHATSAPP_RESPONDER_ROLE || "responder").trim();
}

function resolveLocalAccountAlias(accountId = "", env = process.env, ids = localWhatsAppAccountIdsForEnv(env)) {
  const requested = String(accountId || "").trim();
  if (!requested) return "";
  if (requested === legacyResponderRole(env)) {
    const fallback = defaultResponderAccountId(env);
    if (fallback && fallback !== requested && ids.includes(fallback)) return fallback;
  }
  if (ids.includes(requested)) return requested;
  return requested === legacyResponderRole(env)
    ? (defaultResponderAccountId(env) || requested)
    : requested;
}

function normalizeAccountId(accountId = "", env = process.env) {
  const ids = localWhatsAppAccountIdsForEnv(env);
  const normalized = resolveLocalAccountAlias(accountId || ids[0] || "account-1", env);
  if (!ids.includes(normalized)) {
    const error = new Error("unknown_whatsapp_account");
    error.statusCode = 404;
    throw error;
  }
  return normalized;
}

/** Canonical managed account id (resolves legacy aliases); throws for unknown accounts. */
export async function resolveManagedLocalWhatsAppAccountId(accountId = "", env = process.env) {
  return normalizeManagedAccountId(accountId, env);
}

async function normalizeManagedAccountId(accountId = "", env = process.env) {
  const ids = await managedLocalWhatsAppAccountIds(env);
  const normalized = resolveLocalAccountAlias(accountId || ids[0] || "account-1", env, ids);
  if (!ids.includes(normalized)) {
    const error = new Error("unknown_whatsapp_account");
    error.statusCode = 404;
    throw error;
  }
  return normalized;
}

function defaultResponderAccountId(env = process.env) {
  const explicit = String(env.ORKESTR_WHATSAPP_DEFAULT_RESPONDER_ACCOUNT_ID || env.WHATSAPP_LOCAL_DEFAULT_RESPONDER_ACCOUNT_ID || "").trim();
  if (explicit) return explicit;
  const autostart = splitAccountList(env.ORKESTR_WHATSAPP_AUTOSTART_ACCOUNT_IDS || env.WHATSAPP_LOCAL_AUTOSTART_ACCOUNT_IDS);
  return autostart[0] || localWhatsAppAccountIdsForEnv(env)[0] || "";
}

function accountLabel(accountId) {
  if (!localWhatsAppAccountIds.includes(accountId)) return accountId;
  return accountId === "account-2" ? "WhatsApp 2" : "WhatsApp 1";
}

function localWhatsAppRepairNotifyRecipientEnv(env = process.env) {
  return splitAccountList(
    env.ORKESTR_WHATSAPP_REPAIR_NOTIFY_EMAILS ||
      env.ORKESTR_WHATSAPP_REPAIR_NOTIFY_EMAIL ||
      env.ORKESTR_ADMIN_EMAIL ||
      "",
  );
}

function normalizeEmailRecipient(value = "") {
  const text = String(value || "").trim();
  return /^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(text) ? text : "";
}

function localWhatsAppRepairNotifyTarget(email = "", userId = "", sendMode = "google_workspace", senderAccount = "") {
  const normalized = normalizeEmailRecipient(email);
  return normalized ? {
    email: normalized,
    userId: String(userId || "").trim(),
    sendMode: String(sendMode || "google_workspace").trim() || "google_workspace",
    senderAccount: normalizeEmailRecipient(senderAccount),
  } : null;
}

function uniqueLocalWhatsAppRepairNotifyTargets(targets = []) {
  const seen = new Set();
  const result = [];
  for (const target of targets) {
    const normalized = localWhatsAppRepairNotifyTarget(target?.email, target?.userId, target?.sendMode, target?.senderAccount);
    if (!normalized) continue;
    const key = `${normalized.sendMode}\u0000${normalized.userId}\u0000${normalized.senderAccount}\u0000${normalized.email}`;
    if (seen.has(key)) continue;
    seen.add(key);
    result.push(normalized);
  }
  return result;
}

async function localWhatsAppGmailRepairNotifyTargets(env = process.env, options = {}) {
  const listScopes = options.listConnectorScopePaths || listConnectorScopePaths;
  const status = options.connectorAuthStatus || connectorAuthStatus;
  const scopes = await listScopes(env).catch(() => []);
  const targets = [];
  for (const scope of scopes) {
    const userId = String(scope?.userId || "").trim();
    const gmail = await status("gmail", env, {
      ...(options.gmailStatusOptions || {}),
      userId,
      fetchImpl: options.fetchImpl || fetch,
    }).catch(() => null);
    if (!gmail?.connected) continue;
    const capabilities = Array.isArray(gmail.capabilities) ? gmail.capabilities : [];
    if (!capabilities.includes("gmail_send")) continue;
    const target = localWhatsAppRepairNotifyTarget(gmail.account || gmail.email || gmail.emailAddress, userId);
    if (target) targets.push(target);
  }
  return uniqueLocalWhatsAppRepairNotifyTargets(targets);
}

async function localWhatsAppHostNativeGmailRepairNotifyTargets(env = process.env, options = {}) {
  const lister = options.listHostNativeGmailAccounts || listHostNativeGmailAccounts;
  const accounts = await lister(env, options).catch(() => []);
  const primary = accounts.find((account) => account?.primary && normalizeEmailRecipient(account.account)) ||
    accounts.find((account) => normalizeEmailRecipient(account?.account));
  const account = normalizeEmailRecipient(primary?.account || "");
  return account ? [localWhatsAppRepairNotifyTarget(account, "", "host_native_gog", account)] : [];
}

const RESERVED_EMAIL_DOMAINS = new Set(["example.com", "example.org", "example.net"]);
const RESERVED_EMAIL_TLDS = new Set(["test", "example", "invalid", "localhost"]);

// RFC 2606 reserved names can never be a real mailbox, so mail to them is a
// test fixture or a typo and must never leave through the host's real account.
export function isReservedEmailRecipient(value = "") {
  const email = normalizeEmailRecipient(value);
  const domain = email.includes("@") ? email.slice(email.lastIndexOf("@") + 1).toLowerCase() : "";
  if (!domain) return false;
  const labels = domain.split(".");
  return RESERVED_EMAIL_TLDS.has(labels[labels.length - 1]) ||
    [...RESERVED_EMAIL_DOMAINS].some((reserved) => domain === reserved || domain.endsWith(`.${reserved}`));
}

// True when a real host-native (gog) sender could be used. Injected listers and
// senders are test doubles and are always allowed.
function realHostNativeAllowed(recipients = [], env = process.env, options = {}) {
  if (options.listHostNativeGmailAccounts || options.sendHostNativeGmailMessage) return true;
  if (String(env?.NODE_ENV || process.env.NODE_ENV || "").trim() === "test") return false;
  return !recipients.some(isReservedEmailRecipient);
}

async function localWhatsAppRepairNotifyTargets(env = process.env, options = {}) {
  const configured = localWhatsAppRepairNotifyRecipientEnv(env).map(normalizeEmailRecipient).filter(Boolean);
  const gmailTargets = await localWhatsAppGmailRepairNotifyTargets(env, options);
  const hostNativeTargets = realHostNativeAllowed(configured, env, options)
    ? await localWhatsAppHostNativeGmailRepairNotifyTargets(env, options)
    : [];
  if (configured.length) {
    const sender = gmailTargets[0] || hostNativeTargets[0] || { userId: String(options.gmailUserId || "").trim() };
    return uniqueLocalWhatsAppRepairNotifyTargets([...new Set(configured)].map((email) => ({
      email,
      userId: sender.userId || "",
      sendMode: sender.sendMode || "google_workspace",
      senderAccount: sender.senderAccount || "",
    })));
  }
  if (gmailTargets.length) return gmailTargets;
  if (hostNativeTargets.length) return hostNativeTargets;
  const reader = options.readGmailToken || readGmailToken;
  const token = await reader(env).catch(() => ({}));
  const gmailAccount = normalizeEmailRecipient(token?.account || token?.email || token?.emailAddress || "");
  if (gmailAccount) return [{ email: gmailAccount, userId: "" }];
  const enricher = options.enrichGmailTokenAccount || enrichGmailTokenAccount;
  const resolved = await enricher(env, options.fetchImpl || fetch, options).catch(() => null);
  const resolvedAccount = normalizeEmailRecipient(resolved?.account || resolved?.token?.account || resolved?.token?.email || "");
  return resolvedAccount ? [{ email: resolvedAccount, userId: "" }] : [];
}

function localWhatsAppRepairNotifyRecipients(targets = []) {
  return [...new Set(targets.map((target) => normalizeEmailRecipient(target?.email)).filter(Boolean))];
}

function localWhatsAppRepairNotifySendGroups(targets = []) {
  const groups = new Map();
  for (const target of uniqueLocalWhatsAppRepairNotifyTargets(targets)) {
    const key = `${target.sendMode}\u0000${target.userId}\u0000${target.senderAccount}`;
    if (!groups.has(key)) groups.set(key, {
      sendMode: target.sendMode,
      userId: target.userId,
      senderAccount: target.senderAccount,
      recipients: [],
    });
    groups.get(key).recipients.push(target.email);
  }
  return [...groups.values()];
}

function localWhatsAppRepairNotificationCooldownMs(env = process.env) {
  const parsed = Number(env.ORKESTR_WHATSAPP_REPAIR_NOTIFY_COOLDOWN_MS || 30 * 60_000);
  return Number.isFinite(parsed) ? Math.max(60_000, parsed) : 30 * 60_000;
}

function localWhatsAppRepairQrEmailCooldownMs(env = process.env) {
  const parsed = Number(env.ORKESTR_WHATSAPP_REPAIR_QR_EMAIL_COOLDOWN_MS || 2 * 60_000);
  return Number.isFinite(parsed) ? Math.max(30_000, parsed) : 2 * 60_000;
}

function localWhatsAppRepairPagePath(accountId = "") {
  return `${localWhatsAppBridgeBasePath}/repair?accountId=${encodeURIComponent(accountId)}`;
}

function localWhatsAppRepairLink(accountId = "", env = process.env) {
  const path = localWhatsAppRepairPagePath(accountId);
  const setupUrl = tenantPublicSetupUrl({}, env);
  if (setupUrl) {
    try {
      const url = new URL(path, setupUrl);
      return url.toString();
    } catch {
      return path;
    }
  }
  const base = publicHttpUrl(env.ORKESTR_PUBLIC_APP_URL || env.ORKESTR_PUBLIC_URL || env.ORKESTR_CONNECT_PUBLIC_URL || "");
  if (!base) return path;
  try {
    const url = new URL(path, base);
    return url.toString();
  } catch {
    return `${base.replace(/\/+$/, "")}${path}`;
  }
}

export async function notifyLocalWhatsAppPairingRequired(input = {}, env = process.env, options = {}) {
  if (scopedNativeWorker(env)) return { skipped: "scoped_worker_operator_recovery_required" };
  const accountId = normalizeAccountId(input.accountId || "", env);
  const targets = await localWhatsAppRepairNotifyTargets(env, options);
  const recipients = localWhatsAppRepairNotifyRecipients(targets);
  const nowMs = Number(options.nowMs || Date.now());
  const key = `${accountId}:pairing_required`;
  const cooldownMs = localWhatsAppRepairNotificationCooldownMs(env);
  const lastSentMs = Number(localWhatsAppPairingRequiredNotificationAttempts.get(key) || 0);
  if (!recipients.length) {
    await appendEvent({
      type: "whatsapp_local_pairing_required_email_skipped",
      accountId,
      reason: "recipient_missing",
    }, env).catch(() => {});
    return { ok: false, configured: false, skippedReason: "recipient_missing" };
  }
  if (lastSentMs && nowMs - lastSentMs < cooldownMs) {
    await appendEvent({
      type: "whatsapp_local_pairing_required_email_skipped",
      accountId,
      reason: "cooldown",
      cooldownMs,
    }, env).catch(() => {});
    return { ok: true, skipped: true, skippedReason: "cooldown", recipients };
  }
  const reason = String(input.reason || "pairing_required").trim();
  const label = accountLabel(accountId);
  const baseLink = String(input.repairUrl || localWhatsAppRepairLink(accountId, env));
  // The notification is the trusted issuer of the one-time repair intent. It
  // travels in the URL fragment so it never reaches access logs or previews.
  const repairIntent = await issueWhatsAppRepairIntent({ accountId, link: baseLink }, env).catch(() => null);
  const link = repairIntent ? `${baseLink.replace(/#.*$/, "")}#repair=${encodeURIComponent(repairIntent.token)}` : baseLink;
  const lines = [
    "Orkestr WhatsApp is disconnected and needs to be paired again.",
    "",
    `Account: ${label}`,
    `Reason: ${reason}`,
    `Detected: ${nowIso()}`,
    "",
    `Open repair page: ${link}`,
    "",
    "Until this is repaired, WhatsApp inbound and outbound delivery for this account is offline.",
  ];
  try {
    const sent = [];
    for (const group of localWhatsAppRepairNotifySendGroups(targets)) {
      const message = {
        to: group.recipients.join(", "),
        subject: `Orkestr WhatsApp disconnected: ${label} needs pairing`,
        body: lines.join("\n"),
        text: lines.join("\n"),
      };
      if (group.sendMode === "host_native_gog") {
        if (!realHostNativeAllowed(group.recipients, env, options)) throw new Error("host_native_send_refused_reserved_recipient");
        const sendHostNative = options.sendHostNativeGmailMessage || sendHostNativeGmailMessage;
        sent.push(await sendHostNative({
          ...message,
          account: group.senderAccount,
        }, env, {
          ...(options.gmailOptions || {}),
          ...(group.senderAccount ? { account: group.senderAccount } : {}),
        }));
      } else {
        const send = options.sendGmailMessage || sendGmailMessage;
        sent.push(await send(message, env, options.fetchImpl || fetch, {
          ...(options.gmailOptions || {}),
          ...(group.userId ? { userId: group.userId } : {}),
        }));
      }
    }
    localWhatsAppPairingRequiredNotificationAttempts.set(key, nowMs);
    await appendEvent({
      type: "whatsapp_local_pairing_required_email_sent",
      accountId,
      recipients,
      reason,
    }, env).catch(() => {});
    return { ok: true, configured: true, recipients, sent };
  } catch (error) {
    await appendEvent({
      type: "whatsapp_local_pairing_required_email_failed",
      accountId,
      recipients,
      reason,
      error: error?.message || String(error),
    }, env).catch(() => {});
    return { ok: false, configured: true, recipients, error: error?.message || String(error) };
  }
}

async function waitForLocalWhatsAppQrAttachmentPath(accountId = "", env = process.env, options = {}) {
  const deadlineMs = Date.now() + Math.max(1_000, Number(options.timeoutMs || 45_000) || 45_000);
  const intervalMs = Math.max(100, Number(options.intervalMs || 500) || 500);
  while (Date.now() <= deadlineMs) {
    const filePath = await getLocalWhatsAppQrPngPath(accountId, env);
    if (filePath) return filePath;
    await new Promise((resolve) => setTimeout(resolve, intervalMs));
  }
  return "";
}

function localWhatsAppQrAttachmentFilename(accountId = "") {
  return `${safeFilePart(accountId, "whatsapp")}-qr.png`;
}

export async function sendLocalWhatsAppRepairQrEmail(input = {}, env = process.env, options = {}) {
  const accountId = await normalizeManagedAccountId(input.accountId || "", env);
  const targets = await localWhatsAppRepairNotifyTargets(env, options);
  const recipients = localWhatsAppRepairNotifyRecipients(targets);
  const nowMs = Number(options.nowMs || Date.now());
  const key = `${accountId}:repair_qr_email`;
  const cooldownMs = localWhatsAppRepairQrEmailCooldownMs(env);
  const lastSentMs = await readRepairQrLastSentMs(key, env);
  if (!recipients.length) {
    await appendEvent({
      type: "whatsapp_local_repair_qr_email_skipped",
      accountId,
      reason: "recipient_missing",
    }, env).catch(() => {});
    return { ok: false, configured: false, skippedReason: "recipient_missing", statusCode: 409 };
  }
  if (lastSentMs && nowMs - lastSentMs < cooldownMs) {
    await appendEvent({
      type: "whatsapp_local_repair_qr_email_skipped",
      accountId,
      reason: "cooldown",
      cooldownMs,
    }, env).catch(() => {});
    return { ok: true, skipped: true, skippedReason: "cooldown", recipients };
  }
  const statusReader = options.getLocalWhatsAppBridgeStatus || getLocalWhatsAppBridgeStatus;
  const currentStatus = await statusReader(env).catch(() => null);
  if (!Array.isArray(currentStatus?.accounts)) {
    // Readiness is unknown: fail closed rather than resetting a runtime that
    // may be healthy (ORK-513).
    await appendEvent({
      type: "whatsapp_local_repair_qr_email_skipped",
      accountId,
      reason: "status_unavailable",
    }, env).catch(() => {});
    return { ok: false, configured: true, error: "whatsapp_status_unavailable", statusCode: 503, recipients };
  }
  const currentAccount = currentStatus.accounts.find((account) => account.accountId === accountId || account.id === accountId) || null;
  if (currentAccount?.ready) {
    await appendEvent({
      type: "whatsapp_local_repair_qr_email_skipped",
      accountId,
      reason: "already_ready",
    }, env).catch(() => {});
    return { ok: true, skipped: true, skippedReason: "already_ready", recipients };
  }

  const getAttachmentPath = options.getQrAttachmentPath || ((id, runtimeEnv) => getLocalWhatsAppQrPngPath(id, runtimeEnv));
  let attachmentPath = await getAttachmentPath(accountId, env);
  if (!attachmentPath) {
    const starter = options.startLocalWhatsAppAccount || startLocalWhatsAppAccount;
    const resetRuntime = input.force !== false;
    await appendEvent({
      type: resetRuntime ? "whatsapp_local_repair_runtime_reset" : "whatsapp_local_repair_runtime_start",
      accountId,
      reason: String(input.reason || "manual_repair_page").trim(),
    }, env).catch(() => {});
    await starter(accountId, env, {
      ...(options.startOptions || {}),
      resetRuntime,
      repairNotification: false,
    });
    attachmentPath = options.getQrAttachmentPath
      ? await getAttachmentPath(accountId, env)
      : await waitForLocalWhatsAppQrAttachmentPath(accountId, env, {
          timeoutMs: options.waitTimeoutMs,
          intervalMs: options.waitIntervalMs,
        });
  }
  if (!attachmentPath) {
    await appendEvent({
      type: "whatsapp_local_repair_qr_email_failed",
      accountId,
      recipients,
      reason: "qr_unavailable",
    }, env).catch(() => {});
    return { ok: false, configured: true, recipients, error: "whatsapp_qr_not_available", statusCode: 409 };
  }

  const label = accountLabel(accountId);
  const reason = String(input.reason || "manual_repair_page").trim();
  const body = [
    "A fresh Orkestr WhatsApp pairing QR is attached.",
    "",
    `Account: ${label}`,
    `Reason: ${reason}`,
    `Generated: ${nowIso()}`,
    "",
    "Open WhatsApp on the phone, go to Linked Devices, and scan the attached QR.",
    "The QR expires quickly; generate a new one from the repair page if it is no longer valid.",
  ].join("\n");
  const message = {
    to: recipients.join(", "),
    subject: `Orkestr WhatsApp QR: ${label}`,
    body,
    text: body,
    attachments: [{
      path: attachmentPath,
      filename: localWhatsAppQrAttachmentFilename(accountId),
      mimetype: "image/png",
    }],
  };
  try {
    const sent = [];
    for (const group of localWhatsAppRepairNotifySendGroups(targets)) {
      const groupMessage = { ...message, to: group.recipients.join(", ") };
      if (group.sendMode === "host_native_gog") {
        if (!realHostNativeAllowed(group.recipients, env, options)) throw new Error("host_native_send_refused_reserved_recipient");
        const sendHostNative = options.sendHostNativeGmailMessage || sendHostNativeGmailMessage;
        sent.push(await sendHostNative({
          ...groupMessage,
          account: group.senderAccount,
        }, env, {
          ...(options.gmailOptions || {}),
          ...(group.senderAccount ? { account: group.senderAccount } : {}),
        }));
      } else {
        const send = options.sendGmailMessage || sendGmailMessage;
        sent.push(await send(groupMessage, env, options.fetchImpl || fetch, {
          ...(options.gmailOptions || {}),
          ...(group.userId ? { userId: group.userId } : {}),
        }));
      }
    }
    await writeRepairQrLastSentMs(key, nowMs, env);
    await appendEvent({
      type: "whatsapp_local_repair_qr_email_sent",
      accountId,
      recipients,
      reason,
    }, env).catch(() => {});
    return { ok: true, configured: true, accountId, recipients, sent };
  } catch (error) {
    await appendEvent({
      type: "whatsapp_local_repair_qr_email_failed",
      accountId,
      recipients,
      reason,
      error: error?.message || String(error),
    }, env).catch(() => {});
    return { ok: false, configured: true, recipients, error: error?.message || String(error), statusCode: error?.statusCode || 502 };
  }
}

function readJsonEnvMap(value) {
  const text = String(value || "").trim();
  if (!text) return {};
  try {
    const parsed = JSON.parse(text);
    return parsed && typeof parsed === "object" && !Array.isArray(parsed) ? parsed : {};
  } catch {
    return {};
  }
}

export function localWhatsAppInboundForwardTarget({ chatId = "" } = {}, env = process.env) {
  const id = String(chatId || "").trim();
  if (!id) return "";
  const targets = readJsonEnvMap(env.ORKESTR_WHATSAPP_INBOUND_FORWARD_MAP_JSON || env.WHATSAPP_INBOUND_FORWARD_MAP_JSON);
  return String(targets[id] || "").trim();
}

function localWhatsAppInboundForwardToken({ chatId = "" } = {}, env = process.env) {
  const tokens = readJsonEnvMap(env.ORKESTR_WHATSAPP_INBOUND_FORWARD_TOKEN_MAP_JSON || env.WHATSAPP_INBOUND_FORWARD_TOKEN_MAP_JSON);
  return String(tokens[String(chatId || "").trim()] || env.ORKESTR_WHATSAPP_INBOUND_FORWARD_TOKEN || env.WHATSAPP_INBOUND_FORWARD_TOKEN || "").trim();
}

function localWhatsAppWorkerEventSink(env = process.env) {
  return String(env.ORKESTR_WA_WORKER_EVENT_SINK_URL || "").trim();
}

function dedicatedLocalWhatsAppWorker(env = process.env) {
  return Boolean(String(env.ORKESTR_WA_WORKER_SOCKET || "").trim());
}

function localWhatsAppWorkerEventSinkToken(env = process.env) {
  return String(env.ORKESTR_WA_WORKER_EVENT_TOKEN || "").trim();
}

function localWhatsAppInboundForwardSetupUrl({ chatId = "" } = {}, env = process.env) {
  const urls = readJsonEnvMap(env.ORKESTR_WHATSAPP_INBOUND_FORWARD_SETUP_URL_MAP_JSON || env.WHATSAPP_INBOUND_FORWARD_SETUP_URL_MAP_JSON);
  return String(urls[String(chatId || "").trim()] || env.ORKESTR_WHATSAPP_INBOUND_FORWARD_SETUP_URL || env.WHATSAPP_INBOUND_FORWARD_SETUP_URL || "").trim();
}

function localWhatsAppSecurityApprovalForwardTarget({ chatId = "" } = {}, env = process.env) {
  const targets = readJsonEnvMap(env.ORKESTR_WHATSAPP_SECURITY_APPROVAL_FORWARD_MAP_JSON || env.WHATSAPP_SECURITY_APPROVAL_FORWARD_MAP_JSON);
  return normalizeLocalSecurityApprovalForwardTarget(
    targets[String(chatId || "").trim()] ||
      env.ORKESTR_WHATSAPP_SECURITY_APPROVAL_FORWARD_URL ||
      env.WHATSAPP_SECURITY_APPROVAL_FORWARD_URL ||
      "",
    env,
  );
}

function loopbackHostForSelfFetch(host = "") {
  const value = String(host || "").trim().toLowerCase();
  if (!value || ["0.0.0.0", "::", "[::]", "*"].includes(value)) return "127.0.0.1";
  if (value === "localhost" || value === "127.0.0.1" || value === "::1" || value === "[::1]") return "127.0.0.1";
  return value;
}

function localOrkestrInboundUrl(env = process.env) {
  const configured = String(env.ORKESTR_LOCAL_API_BASE || env.ORKESTR_API_BASE || "").trim();
  if (configured) {
    try {
      return String(new URL("/api/connectors/whatsapp/inbound", `${configured.replace(/\/+$/g, "")}/`));
    } catch {
      // Fall through to host/port derivation.
    }
  }
  const host = loopbackHostForSelfFetch(env.ORKESTR_HOST || "127.0.0.1");
  const port = String(env.ORKESTR_PORT || env.PORT || "19812").trim() || "19812";
  return `http://${host}:${port}/api/connectors/whatsapp/inbound`;
}

function localSelfForwardHost(host = "") {
  const value = String(host || "").trim().toLowerCase().replace(/^\[|\]$/g, "");
  return ["127.0.0.1", "localhost", "::1", "0.0.0.0", "::", ""].includes(value);
}

function normalizeLocalSecurityApprovalForwardTarget(target = "", env = process.env) {
  const raw = String(target || "").trim();
  if (!raw) return "";
  try {
    const parsed = new URL(raw);
    if (!localSelfForwardHost(parsed.hostname)) return raw;
    if (parsed.pathname.replace(/\/+$/g, "") !== "/api/connectors/whatsapp/inbound") return raw;
    const current = new URL(localOrkestrInboundUrl(env));
    if (!localSelfForwardHost(current.hostname)) return raw;
    if (parsed.protocol !== current.protocol || parsed.hostname !== current.hostname || parsed.port !== current.port) {
      return String(current);
    }
  } catch {
    return raw;
  }
  return raw;
}

function firstSecretValue(...values) {
  for (const value of values) {
    const token = String(value || "").split(/[\s,]+/g).map((item) => item.trim()).find(Boolean);
    if (token) return token;
  }
  return "";
}

function localSecurityApprovalTargetIsSelf(target = "", env = process.env) {
  try {
    const parsed = new URL(String(target || "").trim());
    if (!localSelfForwardHost(parsed.hostname)) return false;
    if (parsed.pathname.replace(/\/+$/g, "") !== "/api/connectors/whatsapp/inbound") return false;
    const current = new URL(localOrkestrInboundUrl(env));
    return localSelfForwardHost(current.hostname) && parsed.port === current.port && parsed.protocol === current.protocol;
  } catch {
    return false;
  }
}

function localWhatsAppSecurityApprovalForwardToken({ chatId = "", target = "" } = {}, env = process.env) {
  if (localSecurityApprovalTargetIsSelf(target, env)) {
    const inboundToken = firstSecretValue(
      env.ORKESTR_WHATSAPP_INBOUND_TOKEN,
      env.WHATSAPP_INBOUND_TOKEN,
      env.ORKESTR_WHATSAPP_INBOUND_TOKENS,
      env.WHATSAPP_INBOUND_TOKENS,
    );
    if (inboundToken) return inboundToken;
  }
  const tokens = readJsonEnvMap(env.ORKESTR_WHATSAPP_SECURITY_APPROVAL_FORWARD_TOKEN_MAP_JSON || env.WHATSAPP_SECURITY_APPROVAL_FORWARD_TOKEN_MAP_JSON);
  const tokenChatId = String(env.ORKESTR_WHATSAPP_SECURITY_APPROVAL_FORWARD_TOKEN_CHAT_ID || env.WHATSAPP_SECURITY_APPROVAL_FORWARD_TOKEN_CHAT_ID || "").trim();
  return String(
    tokens[String(chatId || "").trim()] ||
    env.ORKESTR_WHATSAPP_SECURITY_APPROVAL_FORWARD_TOKEN ||
    env.WHATSAPP_SECURITY_APPROVAL_FORWARD_TOKEN ||
    (tokenChatId ? localWhatsAppInboundForwardToken({ chatId: tokenChatId }, env) : "")
  ).trim();
}

function localWhatsAppInboundForwardChatIds(env = process.env) {
  const targets = readJsonEnvMap(env.ORKESTR_WHATSAPP_INBOUND_FORWARD_MAP_JSON || env.WHATSAPP_INBOUND_FORWARD_MAP_JSON);
  return Object.entries(targets)
    .filter(([chatId, target]) => String(chatId || "").trim() && String(target || "").trim())
    .map(([chatId]) => String(chatId || "").trim());
}

function falsey(value = "") {
  return ["0", "false", "off", "no"].includes(String(value || "").trim().toLowerCase());
}

function inboundForwardHealthTimeoutMs(env = process.env) {
  const parsed = Number(env.ORKESTR_WHATSAPP_INBOUND_FORWARD_HEALTH_TIMEOUT_MS || 5000);
  return Number.isFinite(parsed) ? Math.max(500, parsed) : 5000;
}

function inboundForwardHealthCacheMs(env = process.env) {
  const parsed = Number(env.ORKESTR_WHATSAPP_INBOUND_FORWARD_HEALTH_CACHE_MS || 10_000);
  return Number.isFinite(parsed) ? Math.max(0, parsed) : 10_000;
}

function inboundForwardHealthGateEnabled({ tenantRoute = null } = {}, env = process.env) {
  if (falsey(env.ORKESTR_WHATSAPP_INBOUND_FORWARD_HEALTH_GATE || env.WHATSAPP_INBOUND_FORWARD_HEALTH_GATE)) return false;
  return Boolean(tenantRoute) || String(env.ORKESTR_WHATSAPP_INBOUND_FORWARD_HEALTH_GATE || env.WHATSAPP_INBOUND_FORWARD_HEALTH_GATE || "").trim() !== "";
}

function healthUrlForInboundTarget(target = "") {
  try {
    return String(new URL("/api/health", target));
  } catch {
    return "";
  }
}

async function appendInboundForwardHealthEvent({ target = "", tenantRoute = null, ok = false, status = null, reason = "", cached = false } = {}, env = process.env) {
  await appendEvent({
    type: "whatsapp_local_inbound_forward_health_checked",
    target,
    tenantVmId: tenantRoute?.tenantVmId || null,
    routeMode: tenantRoute?.routeMode || "",
    targetSource: tenantRoute?.targetSource || "",
    ok,
    status,
    reason,
    cached,
  }, env).catch(() => {});
}

async function assertInboundForwardTargetHealthy(target = "", tenantRoute = null, env = process.env, fetchImpl = fetch) {
  const healthUrl = healthUrlForInboundTarget(target);
  if (!healthUrl) {
    await appendInboundForwardHealthEvent({ target, tenantRoute, ok: false, reason: "invalid_health_url" }, env);
    throw attachRoutingFailure(new Error("target_instance_unhealthy"), {
      code: "target_instance_unhealthy",
      userFacingCategory: "instance_health",
      target,
      instanceId: tenantRoute?.tenantVmId || "",
      retryable: true,
      reason: "invalid_health_url",
    });
  }
  const cacheMs = inboundForwardHealthCacheMs(env);
  const cached = inboundForwardHealthCache.get(healthUrl);
  if (cached && cacheMs > 0 && Date.now() - cached.checkedAt < cacheMs) {
    await appendInboundForwardHealthEvent({ target, tenantRoute, ok: cached.ok, status: cached.status || null, reason: cached.reason || "cached", cached: true }, env);
    if (cached.ok) return cached;
    throw attachRoutingFailure(new Error("target_instance_unhealthy"), {
      code: "target_instance_unhealthy",
      userFacingCategory: "instance_health",
      target,
      instanceId: tenantRoute?.tenantVmId || "",
      retryable: true,
      reason: cached.reason || "cached_unhealthy",
    });
  }
  try {
    const response = await fetchImpl(healthUrl, {
      method: "GET",
      headers: { accept: "application/json" },
      signal: AbortSignal.timeout(inboundForwardHealthTimeoutMs(env)),
    });
    const payload = await response.json().catch(() => ({}));
    const ok = response.ok && payload?.ok !== false;
    const result = {
      ok,
      checkedAt: Date.now(),
      status: response.status,
      reason: ok ? "ok" : `health_http_${response.status}`,
    };
    inboundForwardHealthCache.set(healthUrl, result);
    await appendInboundForwardHealthEvent({ target, tenantRoute, ok, status: response.status, reason: result.reason }, env);
    if (ok) return result;
    throw attachRoutingFailure(new Error("target_instance_unhealthy"), {
      code: "target_instance_unhealthy",
      userFacingCategory: "instance_health",
      target,
      instanceId: tenantRoute?.tenantVmId || "",
      retryable: true,
      reason: result.reason,
    });
  } catch (error) {
    if (error?.routingFailure) throw error;
    const reason = error?.name === "AbortError" ? "health_timeout" : String(error?.message || error || "health_failed");
    inboundForwardHealthCache.set(healthUrl, { ok: false, checkedAt: Date.now(), reason });
    await appendInboundForwardHealthEvent({ target, tenantRoute, ok: false, reason }, env);
    throw attachRoutingFailure(new Error("target_instance_unhealthy"), {
      code: "target_instance_unhealthy",
      userFacingCategory: "instance_health",
      target,
      instanceId: tenantRoute?.tenantVmId || "",
      retryable: true,
      reason,
    });
  }
}

function targetInboundFailureCode(payload = {}, status = 0, { targetSource = "" } = {}) {
  const raw = String(payload?.routingFailure?.code || payload?.error || "").trim();
  if ((status === 401 || status === 403) && raw === "browser_pairing_required") return "whatsapp_inbound_token_invalid";
  if (raw === "whatsapp_target_required" && targetSource !== "connector_mcp_gateway") return "target_codex_not_configured";
  return raw || `whatsapp_inbound_forward_failed_${status || "unknown"}`;
}

function connectorMcpQueuedInboundAccepted({ response, payload, targetSource = "" } = {}) {
  if (targetSource !== "connector_mcp_gateway" || !response?.ok) return false;
  const state = String(payload?.state || "").trim();
  return payload?.queued === true && Boolean(String(payload?.eventId || "").trim()) && ["pending", "failed_retryable"].includes(state);
}

function targetInboundFailureCategory(code = "", status = 0) {
  const lowered = String(code || "").toLowerCase();
  if (lowered.includes("codex")) return "codex";
  if (lowered.includes("token") || lowered.includes("auth") || status === 401 || status === 403) return "connector";
  return "instance_health";
}

function targetInboundFailureSafeMessage(code = "", status = 0) {
  const lowered = String(code || "").toLowerCase();
  if (lowered.includes("codex")) return "Target Orkestr instance has not enabled Codex for this VM yet.";
  if (lowered.includes("token_unconfigured")) return "Target instance has no WhatsApp inbound token configured.";
  if (lowered.includes("token_required")) return "Broker request reached the target without a WhatsApp inbound token.";
  if (lowered.includes("token_invalid") || status === 401 || status === 403) return "Target instance rejected the broker WhatsApp inbound token.";
  return "Target instance could not accept the brokered WhatsApp message.";
}

function localWhatsAppSystemMessageType(message = {}) {
  return String(message?.type || message?._data?.type || "").trim().toLowerCase();
}

function localWhatsAppSystemMessageSubtype(message = {}) {
  return String(
    message?.subtype ||
      message?._data?.subtype ||
      message?._data?.notificationType ||
      "",
  ).trim().toLowerCase();
}

function isLocalWhatsAppSystemMessage(message = {}) {
  const type = localWhatsAppSystemMessageType(message);
  if (["gp2", "group_notification", "notification", "e2e_notification", "protocol"].includes(type)) return true;
  const subtype = localWhatsAppSystemMessageSubtype(message);
  return Boolean(type === "chat" && subtype && /^(create|add|remove|promote|demote|subject|description|picture|invite)$/.test(subtype));
}

function targetInboundFailureSetupUrl({ payload = {}, tenantRoute = null, chatId = "", env = process.env } = {}) {
  return String(
    payload?.routingFailure?.appUrl ||
      payload?.appUrl ||
      tenantRoute?.appUrl ||
      payload?.routingFailure?.setupUrl ||
      payload?.setupUrl ||
      tenantRoute?.setupUrl ||
      localWhatsAppInboundForwardSetupUrl({ chatId }, env) ||
      "",
  ).trim();
}

function attachmentLocalPath(attachment = {}) {
  return String(
    attachment?.path ||
      attachment?.saved_path ||
      attachment?.savedPath ||
      attachment?.filePath ||
      attachment?.localPath ||
      "",
  ).trim();
}

function inboundMediaForwardTarget(target = "") {
  try {
    const url = new URL(String(target || ""));
    url.pathname = "/api/connectors/whatsapp/inbound-media";
    url.search = "";
    url.hash = "";
    return String(url);
  } catch {
    return "";
  }
}

function inboundMediaForwardMaxBytes(env = process.env) {
  const parsed = Number(env.ORKESTR_WHATSAPP_INBOUND_MEDIA_FORWARD_MAX_BYTES || env.WHATSAPP_INBOUND_MEDIA_FORWARD_MAX_BYTES || 25 * 1024 * 1024);
  return Number.isFinite(parsed) && parsed > 0 ? parsed : 25 * 1024 * 1024;
}

function forwardedMediaFileName(attachment = {}, filePath = "", index = 0) {
  return safeFilePart(
    attachment.filename ||
      attachment.name ||
      (filePath ? path.basename(filePath) : "") ||
      `attachment-${index + 1}.bin`,
    `attachment-${index + 1}.bin`,
  );
}

async function prepareInboundMediaForward({ input = {}, target = "", token = "", attachments = [], tenantRoute = null, env = process.env, fetchImpl = fetch } = {}) {
  const items = Array.isArray(attachments) ? attachments : [];
  if (!items.length) return { attachments: items, uploaded: 0 };
  const uploadTarget = inboundMediaForwardTarget(target);
  if (!uploadTarget) return { attachments: items, uploaded: 0, skipped: "upload_target_unavailable" };
  if (typeof FormData !== "function" || typeof Blob !== "function") {
    const error = new Error("whatsapp_inbound_media_upload_formdata_unavailable");
    error.statusCode = 500;
    throw error;
  }
  const maxBytes = inboundMediaForwardMaxBytes(env);
  const slots = [];
  const metadata = [];
  const form = new FormData();
  for (let index = 0; index < items.length; index += 1) {
    const attachment = items[index] || {};
    const localPath = attachmentLocalPath(attachment);
    if (!localPath) continue;
    const stat = await fs.stat(localPath).catch(() => null);
    if (!stat?.isFile()) {
      const error = new Error("whatsapp_inbound_media_source_missing");
      error.statusCode = 502;
      error.attachment = { index, path: localPath };
      throw error;
    }
    if (stat.size > maxBytes) {
      const error = new Error("whatsapp_inbound_media_source_too_large");
      error.statusCode = 413;
      error.attachment = { index, path: localPath, size: stat.size, maxBytes };
      throw error;
    }
    const buffer = await fs.readFile(localPath);
    const filename = forwardedMediaFileName(attachment, localPath, index);
    const mimetype = String(attachment.mimetype || attachment.type || "application/octet-stream").trim() || "application/octet-stream";
    form.append("files", new Blob([buffer], { type: mimetype }), filename);
    metadata.push({
      filename,
      name: String(attachment.name || filename),
      mimetype,
      type: mimetype,
      kind: String(attachment.kind || "file"),
      size: buffer.length,
      sourceEventId: String(input.eventId || input.id || input.messageId || ""),
      chatId: String(input.chatId || input.chat?.id || input.fromChatId || ""),
      accountId: String(input.accountId || ""),
    });
    slots.push(index);
  }
  if (!slots.length) return { attachments: items, uploaded: 0 };
  form.append("metadata", JSON.stringify(metadata));
  form.append("eventId", String(input.eventId || input.id || input.messageId || ""));
  form.append("chatId", String(input.chatId || input.chat?.id || input.fromChatId || ""));
  form.append("accountId", String(input.accountId || ""));
  const response = await fetchImpl(uploadTarget, {
    method: "POST",
    headers: token ? { authorization: `Bearer ${token}` } : {},
    body: form,
    signal: AbortSignal.timeout(Number(env.WHATSAPP_INBOUND_FORWARD_TIMEOUT_MS || 60_000)),
  });
  const payload = await response.json().catch(() => ({}));
  if (!response.ok || payload?.ok === false) {
    const error = new Error(payload?.error || payload?.message || `whatsapp_inbound_media_upload_http_${response.status}`);
    error.statusCode = response.status || 502;
    error.payload = payload;
    throw error;
  }
  const uploaded = Array.isArray(payload.attachments) ? payload.attachments : [];
  if (uploaded.length < slots.length) {
    const error = new Error("whatsapp_inbound_media_upload_incomplete");
    error.statusCode = 502;
    error.payload = payload;
    throw error;
  }
  let cursor = 0;
  const replaced = items.map((attachment, index) => {
    if (!slots.includes(index)) return attachment;
    return uploaded[cursor++] || attachment;
  });
  await appendEvent({
    type: "whatsapp_local_inbound_media_uploaded_to_target",
    chatId: String(input.chatId || input.chat?.id || input.fromChatId || ""),
    eventId: String(input.eventId || input.id || input.messageId || ""),
    tenantVmId: tenantRoute?.tenantVmId || null,
    target: uploadTarget,
    count: uploaded.length,
  }, env).catch(() => {});
  return { attachments: replaced, uploaded: uploaded.length, target: uploadTarget };
}

function canonicalLocalWhatsAppEventId(value = "") {
  return String(value || "").trim().replace(/^(?:true|false)_/, "");
}

function inboundForwardSourceKey({ chatId = "", eventId = "" } = {}) {
  const chat = String(chatId || "").trim();
  const canonicalEventId = canonicalLocalWhatsAppEventId(eventId);
  if (!chat || !canonicalEventId) return "";
  return `${chat}:${canonicalEventId}`;
}

function inboundForwardLedgerLimit(env = process.env) {
  const parsed = Number(env.ORKESTR_WHATSAPP_INBOUND_FORWARD_LEDGER_LIMIT || env.WHATSAPP_INBOUND_FORWARD_LEDGER_LIMIT || 1000);
  return Number.isFinite(parsed) ? Math.max(100, Math.min(5000, Math.floor(parsed))) : 1000;
}

async function readInboundForwardLedger(env = process.env) {
  const state = await readJson(dataPaths(env).whatsapp, {
    inboundEvents: [],
    outboundDeliveries: [],
    inboundForwardLedger: [],
  }).catch(() => ({}));
  return Array.isArray(state.inboundForwardLedger) ? state.inboundForwardLedger : [];
}

async function findInboundForwardLedgerEntry({ chatId = "", eventId = "" } = {}, env = process.env) {
  const key = inboundForwardSourceKey({ chatId, eventId });
  if (!key) return null;
  const ledger = await readInboundForwardLedger(env);
  const entry = ledger.find((item) => String(item?.key || "") === key) || null;
  if (entry) return entry;
  if (inboundForwardLedgerKeys.has(key)) return { key, memoryOnly: true };
  return null;
}

function inboundAttachmentCount(input = {}) {
  return Array.isArray(input.attachments) ? input.attachments.length : 0;
}

function inboundForwardIsAttachmentRecovery(input = {}, ledgerEntry = null) {
  if (!ledgerEntry || ledgerEntry.memoryOnly === true) return false;
  return inboundAttachmentCount(input) > Math.max(0, Number(ledgerEntry.attachmentCount || 0) || 0);
}

async function rememberInboundForwardLedgerEntry(input = {}, details = {}, env = process.env) {
  const chatId = String(input.chatId || input.chat?.id || input.fromChatId || "").trim();
  const eventId = String(input.eventId || input.id || input.messageId || "").trim();
  const key = inboundForwardSourceKey({ chatId, eventId });
  if (!key) return null;
  inboundForwardLedgerKeys.add(key);
  const paths = dataPaths(env);
  const state = await readJson(paths.whatsapp, {
    inboundEvents: [],
    outboundDeliveries: [],
    inboundForwardLedger: [],
  }).catch(() => ({}));
  const existing = Array.isArray(state.inboundForwardLedger) ? state.inboundForwardLedger : [];
  const nextEntry = {
    key,
    eventId,
    canonicalEventId: canonicalLocalWhatsAppEventId(eventId),
    chatId,
    accountId: String(input.accountId || "").trim(),
    target: String(details.target || "").trim(),
    tenantVmId: details.tenantVmId || null,
    threadId: details.threadId || null,
    messageId: details.messageId || null,
    duplicate: details.duplicate === true,
    attachmentCount: inboundAttachmentCount(input),
    forwardedAt: nowIso(),
  };
  const merged = new Map(existing.map((entry) => [String(entry?.key || ""), entry]).filter(([entryKey]) => entryKey));
  merged.set(key, nextEntry);
  const limit = inboundForwardLedgerLimit(env);
  const inboundForwardLedger = [...merged.values()].slice(-limit);
  await writeJson(paths.whatsapp, {
    ...state,
    inboundForwardLedger,
    updatedAt: nowIso(),
  });
  while (inboundForwardLedgerKeys.size > limit) {
    const [oldest] = inboundForwardLedgerKeys;
    inboundForwardLedgerKeys.delete(oldest);
  }
  return nextEntry;
}

async function managedTenantRouteAccountMismatch(input = {}, chatId = "", env = process.env) {
  const accountId = String(input.accountId || "").trim();
  if (!chatId || !accountId) return null;
  const routes = await listTenantWhatsAppRoutes(env).catch(() => []);
  return (Array.isArray(routes) ? routes : []).find((route) =>
    route?.enabled === true &&
    String(route.chatId || "").trim() === chatId &&
    String(route.accountId || "").trim() &&
    String(route.accountId || "").trim() !== accountId
  ) || null;
}

function inboundForwardTraceContext(input = {}, chatId = "") {
  const eventId = String(input.eventId || input.id || input.messageId || "").trim();
  const accountId = String(input.accountId || "").trim();
  const routerTraceId = routerTraceIdFor({
    connector: "whatsapp",
    accountId,
    chatId,
    eventId: eventId || "missing_event_id",
    fallbackId: `${accountId}:${chatId}:missing_event_id`,
  });
  return {
    eventId,
    accountId,
    routerTraceId,
    turnId: routerTraceId ? turnIdFor({ routerTraceId }) : "",
  };
}

export async function forwardLocalWhatsAppInbound(input = {}, env = process.env, fetchImpl = fetch) {
  const chatId = String(input.chatId || input.chat?.id || input.fromChatId || "").trim();
  const trace = inboundForwardTraceContext(input, chatId);
  let tenantRoute = null;
  let deliveryTenantRoute = null;
  let target = "";
  let targetSource = "";
  let routeMode = "";
  try {
    const ledgerEntry = await findInboundForwardLedgerEntry({
      chatId,
      eventId: String(input.eventId || input.id || input.messageId || ""),
    }, env);
    if (ledgerEntry && !inboundForwardIsAttachmentRecovery(input, ledgerEntry)) {
      await appendEvent({
        type: "whatsapp_local_inbound_forward_duplicate",
        chatId,
        eventId: String(input.eventId || input.id || input.messageId || ""),
        accountId: String(input.accountId || ""),
        previousEventId: ledgerEntry.eventId || null,
        threadId: ledgerEntry.threadId || null,
        messageId: ledgerEntry.messageId || null,
        tenantVmId: ledgerEntry.tenantVmId || null,
      }, env).catch(() => {});
      return {
        forwarded: false,
        duplicate: true,
        skipped: "duplicate_forwarded_source",
        payload: {
          duplicate: true,
          threadId: ledgerEntry.threadId || null,
          messageId: ledgerEntry.messageId || null,
          eventId: ledgerEntry.eventId || null,
        },
      };
    }
    if (ledgerEntry) {
      await appendEvent({
        type: "whatsapp_local_inbound_forward_attachment_recovery",
        chatId,
        eventId: String(input.eventId || input.id || input.messageId || ""),
        accountId: String(input.accountId || ""),
        previousAttachmentCount: Math.max(0, Number(ledgerEntry.attachmentCount || 0) || 0),
        attachmentCount: inboundAttachmentCount(input),
        tenantVmId: ledgerEntry.tenantVmId || null,
      }, env).catch(() => {});
    }
    const workerEventSink = localWhatsAppWorkerEventSink(env);
    if (!workerEventSink && dedicatedLocalWhatsAppWorker(env)) {
      throw attachRoutingFailure(new Error("whatsapp_worker_event_sink_required"), {
        code: "whatsapp_worker_event_sink_required",
        userFacingCategory: "connector",
        capability: "whatsapp",
        retryable: true,
        reason: "whatsapp_worker_event_sink_required",
        safeMessage: "The dedicated WhatsApp worker has no connector MCP event sink configured.",
      });
    }
    tenantRoute = workerEventSink ? null : await tenantWhatsAppInboundForwardRoute(input, env);
    if (!workerEventSink && !tenantRoute) {
      const mismatchRoute = await managedTenantRouteAccountMismatch(input, chatId, env);
      if (mismatchRoute) {
        await appendEvent({
          type: "whatsapp_local_inbound_forward_account_skipped",
          chatId,
          eventId: String(input.eventId || input.id || input.messageId || ""),
          accountId: String(input.accountId || ""),
          routeAccountId: mismatchRoute.accountId || "",
          tenantVmId: mismatchRoute.tenantVmId || null,
          reason: "managed_route_account_mismatch",
        }, env).catch(() => {});
        return {
          forwarded: false,
          skipped: "managed_route_account_mismatch",
          payload: { duplicate: true, reason: "managed_route_account_mismatch" },
        };
      }
    }
    const approvalChallengeId = workerEventSink ? "" : exactSecurityApproveChallengeId(input.text || input.body || input.message || "");
    const approvalTarget = approvalChallengeId ? localWhatsAppSecurityApprovalForwardTarget({ chatId }, env) : "";
    if (workerEventSink) {
      target = workerEventSink;
      targetSource = "connector_mcp_gateway";
      routeMode = "connector_mcp";
    } else if (approvalTarget) {
      target = approvalTarget;
      targetSource = "security_approval_forward";
      routeMode = "security_approval";
    } else if (approvalChallengeId) {
      await appendEvent({
        type: "whatsapp_local_security_approval_forward_unconfigured",
        chatId,
        eventId: String(input.eventId || input.id || input.messageId || ""),
        accountId: String(input.accountId || ""),
        tenantVmId: tenantRoute?.tenantVmId || null,
      }, env).catch(() => {});
      return null;
    } else {
      target = tenantRoute?.target || localWhatsAppInboundForwardTarget({ chatId }, env);
    }
    if (!target) return null;
    targetSource ||= tenantRoute ? (tenantRoute.targetSource || "tenant_route") : "legacy_env_forward_map";
    routeMode ||= tenantRoute?.routeMode || (tenantRoute ? "managed" : "legacy_env");
    deliveryTenantRoute = targetSource === "security_approval_forward" ? null : tenantRoute;
    await appendEvent({
      type: "whatsapp_local_inbound_forward_route_resolved",
      chatId,
      eventId: String(input.eventId || input.id || input.messageId || ""),
      target,
      targetSource,
      routeMode,
      tenantVmId: deliveryTenantRoute?.tenantVmId || null,
    }, env).catch(() => {});
    await recordRouterTraceEvent({
      routerTraceId: trace.routerTraceId,
      turnId: trace.turnId,
      connector: "whatsapp",
      accountId: trace.accountId,
      chatId,
      sourceEventId: trace.eventId,
      phase: "delivery_started",
      reason: "broker_forward",
      ownerProcess: deliveryTenantRoute?.tenantVmId || targetSource,
    }, env).catch(() => null);
    if (inboundForwardHealthGateEnabled({ tenantRoute: deliveryTenantRoute }, env)) {
      await assertInboundForwardTargetHealthy(target, deliveryTenantRoute, env, fetchImpl);
    }
    const headers = { "content-type": "application/json" };
    const token = targetSource === "connector_mcp_gateway"
      ? localWhatsAppWorkerEventSinkToken(env)
      : targetSource === "security_approval_forward"
      ? localWhatsAppSecurityApprovalForwardToken({ chatId, target }, env)
      : deliveryTenantRoute?.token || (
        localWhatsAppInboundForwardToken({ chatId }, env)
      );
    if (token) headers.authorization = `Bearer ${token}`;
    let body = deliveryTenantRoute?.chatName && !input.displayName && !input.chatName
      ? { ...input, displayName: deliveryTenantRoute.chatName, chatName: deliveryTenantRoute.chatName }
      : input;
    const forwardedMedia = targetSource === "security_approval_forward"
      ? { attachments: Array.isArray(body.attachments) ? body.attachments : [], uploaded: 0 }
      : await prepareInboundMediaForward({
        input: body,
        target,
        token,
        attachments: Array.isArray(body.attachments) ? body.attachments : [],
        tenantRoute: deliveryTenantRoute,
        env,
        fetchImpl,
      });
    if (forwardedMedia.uploaded) {
      const stagedForConnectorGateway = targetSource === "connector_mcp_gateway";
      body = {
        ...body,
        attachments: forwardedMedia.attachments,
        attachmentsUploadedToTarget: !stagedForConnectorGateway,
        attachmentUploadTarget: forwardedMedia.target || "",
        attachmentsStagedForConnectorGateway: stagedForConnectorGateway,
      };
    }
    const response = await fetchImpl(target, {
      method: "POST",
      headers,
      body: JSON.stringify(body),
      signal: AbortSignal.timeout(Number(env.WHATSAPP_INBOUND_FORWARD_TIMEOUT_MS || 60_000)),
    });
    const payload = await response.json().catch(() => ({}));
    if (connectorMcpQueuedInboundAccepted({ response, payload, targetSource })) {
      await appendEvent({
        type: "whatsapp_local_inbound_forward_queued",
        chatId,
        eventId: String(input.eventId || input.id || input.messageId || ""),
        target,
        targetSource,
        routeMode,
        status: response.status,
        connectorEventId: payload.eventId,
        state: payload.state,
        attemptCount: payload.attemptCount || 0,
      }, env).catch(() => {});
      await rememberInboundForwardLedgerEntry(input, {
        target,
        threadId: null,
        messageId: payload.eventId || null,
      }, env).catch(() => {});
      await recordRouterTraceEvent({
        routerTraceId: trace.routerTraceId,
        turnId: trace.turnId,
        connector: "whatsapp",
        accountId: trace.accountId,
        chatId,
        sourceEventId: trace.eventId,
        messageId: payload.eventId || "",
        phase: "queued",
        reason: "connector_mcp_retry_queued",
        ownerProcess: targetSource,
      }, env).catch(() => null);
      return { forwarded: true, queued: true, target, targetSource, routeMode, payload };
    }
    if (!response.ok || payload?.ok === false) {
      const code = targetInboundFailureCode(payload, response.status, { targetSource });
      const upstreamFailure = payload?.routingFailure && typeof payload.routingFailure === "object" && !Array.isArray(payload.routingFailure)
        ? payload.routingFailure
        : {};
      const safeMessage = String(upstreamFailure.safeMessage || "").trim() || targetInboundFailureSafeMessage(code, response.status);
      const error = new Error(code);
      error.statusCode = response.status || 502;
      error.payload = payload;
      error.routingFailure = normalizeRoutingFailure({
        ...upstreamFailure,
        code,
        safeMessage,
        setupUrl: targetInboundFailureSetupUrl({ payload, tenantRoute: deliveryTenantRoute, chatId, env }),
      }, {
        code,
        capability: "whatsapp",
        provider: "whatsapp",
        userFacingCategory: targetInboundFailureCategory(code, response.status),
        target,
        instanceId: deliveryTenantRoute?.tenantVmId || "",
        retryable: response.status >= 500,
        reason: code,
        safeMessage,
        setupUrl: targetInboundFailureSetupUrl({ payload, tenantRoute: deliveryTenantRoute, chatId, env }),
      });
      throw error;
    }
    await appendEvent({
      type: "whatsapp_local_inbound_forwarded",
      chatId,
      eventId: String(input.eventId || input.id || input.messageId || ""),
      target,
      targetSource,
      routeMode,
      tenantVmId: deliveryTenantRoute?.tenantVmId || null,
      status: response.status,
      threadId: payload.threadId || null,
      agentId: payload.agentId || null,
      messageId: payload.messageId || null,
    }, env).catch(() => {});
    await rememberInboundForwardLedgerEntry(input, {
      target,
      tenantVmId: deliveryTenantRoute?.tenantVmId || null,
      threadId: payload.threadId || null,
      messageId: payload.messageId || null,
      duplicate: payload?.duplicate === true,
    }, env).catch(() => {});
    await recordRouterTraceEvent({
      routerTraceId: trace.routerTraceId,
      turnId: trace.turnId,
      connector: "whatsapp",
      accountId: trace.accountId,
      chatId,
      sourceEventId: trace.eventId,
      threadId: payload.threadId || "",
      messageId: payload.messageId || "",
      phase: "routed",
      reason: "forwarded_to_target",
      ownerProcess: deliveryTenantRoute?.tenantVmId || targetSource,
    }, env).catch(() => null);
    return { forwarded: true, target, targetSource, routeMode, payload };
  } catch (error) {
    const wrapped = error?.routingFailure ? error : attachRoutingFailure(new Error("whatsapp_inbound_forward_failed"), {
      code: "whatsapp_inbound_forward_failed",
      userFacingCategory: "instance_health",
      capability: "whatsapp",
      target,
      instanceId: deliveryTenantRoute?.tenantVmId || "",
      retryable: true,
      reason: String(error?.message || error || "forward_failed"),
    });
    if (!wrapped.statusCode) wrapped.statusCode = error?.statusCode || 502;
    if (wrapped !== error) {
      wrapped.cause = error;
      if (error?.payload) wrapped.payload = error.payload;
    }
    const failure = routingFailureFromError(wrapped, {
      code: "whatsapp_inbound_forward_failed",
      target,
      instanceId: deliveryTenantRoute?.tenantVmId || "",
      retryable: true,
      reason: String(error?.message || error || "forward_failed"),
    });
    await appendEvent({
      type: "whatsapp_local_inbound_forward_failed",
      chatId,
      eventId: String(input.eventId || input.id || input.messageId || ""),
      target: failure.target || target,
      targetSource,
      routeMode,
      tenantVmId: deliveryTenantRoute?.tenantVmId || failure.instanceId || null,
      code: failure.code,
      reason: failure.reason,
      retryable: failure.retryable,
    }, env).catch(() => {});
    if (target) {
      await recordRouterTraceEvent({
        routerTraceId: trace.routerTraceId,
        turnId: trace.turnId,
        connector: "whatsapp",
        accountId: trace.accountId,
        chatId,
        sourceEventId: trace.eventId,
        phase: "runtime_failed",
        reason: failure.code,
        error: failure.safeMessage || failure.reason,
        retryable: failure.retryable,
        ownerProcess: deliveryTenantRoute?.tenantVmId || targetSource,
        terminal: failure.retryable === false,
      }, env).catch(() => null);
    }
    throw wrapped;
  }
}

function wait(ms) {
  return new Promise((resolve) => setTimeout(resolve, Math.max(0, Number(ms || 0))));
}

export function transientLocalWhatsAppSendError(error) {
  const message = String(error?.message || error || "");
  return /Promise was collected|Runtime\.callFunctionOn|Execution context was destroyed|Target closed|whatsapp_send_not_confirmed/i.test(message);
}

function sendOperationTimeoutMs(env = process.env, overrideMs = null) {
  const parsed = Number(overrideMs || env.ORKESTR_WHATSAPP_SEND_OPERATION_TIMEOUT_MS || env.WA_SEND_OPERATION_TIMEOUT_MS || 20_000);
  return Number.isFinite(parsed) ? Math.max(500, parsed) : 20_000;
}

function isSendOperationTimeout(error) {
  return String(error?.message || error || "").includes("whatsapp_send_") &&
    String(error?.message || error || "").includes("_timeout");
}

function withSendOperationTimeout(promise, label, env = process.env, overrideMs = null) {
  const timeoutMs = sendOperationTimeoutMs(env, overrideMs);
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      const error = new Error(`${label}_timeout`);
      error.statusCode = 504;
      reject(error);
    }, timeoutMs);
    Promise.resolve(promise)
      .then(resolve, reject)
      .finally(() => clearTimeout(timer));
  });
}

function serializedMessageId(message = {}) {
  const direct = serializedId(message?.id);
  if (direct) return direct;
  const remote = serializedId(message?.id?.remote || message?.from || message?.to);
  const local = serializedId(message?.id?.id || message?.messageId);
  const participant = serializedId(message?.id?.participant || message?.author);
  if (!remote && !local && !participant) return "";
  return [message?.fromMe === true ? "true" : "false", remote, local, participant].filter(Boolean).join("_");
}

function stableProtocolMessageId(message = {}) {
  const direct = serializedId(message?.id?._serialized || message?._serialized);
  if (direct) return direct;
  if (typeof message?.id === "string" || typeof message?.id === "number" || typeof message?.id === "bigint") {
    return serializedId(message.id);
  }
  const local = serializedId(message?.id?.id || message?.messageId);
  if (!local) return "";
  const remote = serializedId(message?.id?.remote || message?.from || message?.to);
  const participant = serializedId(message?.id?.participant || message?.author);
  return [message?.fromMe === true ? "true" : "false", remote, local, participant].filter(Boolean).join("_");
}

function injectedTerminalReplayAuditAppendFailure(env = process.env, eventId = "", auditId = "") {
  const target = serializedId(env.ORKESTR_WHATSAPP_TRANSFORMED_MEDIA_ECHO_INJECT_TERMINAL_REPLAY_AUDIT_FAILURE_ID);
  if (!target) return false;
  const scopedEventId = serializedId(eventId);
  const scopedAuditId = serializedId(auditId);
  if (target !== "*" && target !== scopedEventId && target !== scopedAuditId) return false;
  const remaining = Math.max(0, Math.floor(Number(env.ORKESTR_WHATSAPP_TRANSFORMED_MEDIA_ECHO_INJECT_TERMINAL_REPLAY_AUDIT_FAILURE_COUNT || 1)));
  if (!remaining) return false;
  env.ORKESTR_WHATSAPP_TRANSFORMED_MEDIA_ECHO_INJECT_TERMINAL_REPLAY_AUDIT_FAILURE_COUNT = String(remaining - 1);
  return true;
}

function pairingCodeRequestError(error) {
  const text = [
    error?.stack,
    error?.message,
    String(error || ""),
  ].filter(Boolean).join("\n");
  return text.includes("Client.requestPairingCode") || text.includes("requestPairingCode");
}

function sentMessageText(message = {}) {
  return String(message?.body || message?.text || message?.caption || "");
}

function disabledEnvValue(value) {
  return ["0", "false", "off", "no", "disabled"].includes(String(value || "").trim().toLowerCase());
}

function sendConfirmationRequired(env = process.env) {
  return !disabledEnvValue(env.ORKESTR_WHATSAPP_SEND_CONFIRMATION_REQUIRED || env.WA_SEND_CONFIRMATION_REQUIRED);
}

function resendUnconfirmedSends(env = process.env) {
  return ["1", "true", "yes", "on"].includes(String(env.ORKESTR_WHATSAPP_RESEND_UNCONFIRMED || "").trim().toLowerCase());
}

function sendConfirmationAttempts(env = process.env) {
  const parsed = Number(env.ORKESTR_WHATSAPP_SEND_CONFIRMATION_ATTEMPTS || env.WA_SEND_CONFIRMATION_ATTEMPTS || 4);
  return Number.isFinite(parsed) ? Math.max(1, Math.floor(parsed)) : 4;
}

function sendConfirmationDelayMs(env = process.env) {
  const parsed = Number(env.ORKESTR_WHATSAPP_SEND_CONFIRMATION_DELAY_MS || env.WA_SEND_CONFIRMATION_DELAY_MS || 750);
  return Number.isFinite(parsed) ? Math.max(0, parsed) : 750;
}

function messageTimestampMs(message = {}) {
  const seconds = Number(message?.timestamp || 0);
  return Number.isFinite(seconds) && seconds > 0 ? seconds * 1000 : 0;
}

async function recentOwnTextMessage(client, chatId, text, options = {}) {
  if (!client || !chatId || !String(text || "")) return null;
  const chat = await client.getChatById(chatId).catch(() => null);
  let messages = chat && typeof chat.fetchMessages === "function"
    ? await chat.fetchMessages({ limit: 20 }).catch(() => [])
    : [];
  if (!messages.length) {
    const cached = await readCachedLocalWhatsAppChatMessages(client, chatId, 20).catch(() => null);
    if (cached?.found) messages = cached.messages;
  }
  const sinceMs = Number(options.sinceMs || 0);
  return [...(Array.isArray(messages) ? messages : [])].reverse().find((message) =>
    Boolean(message?.fromMe) &&
    sentMessageText(message) === text &&
    (!sinceMs || !messageTimestampMs(message) || messageTimestampMs(message) >= sinceMs)
  ) || null;
}

async function confirmRecentOwnTextMessage(client, chatId, text, env = process.env, options = {}) {
  const attempts = sendConfirmationAttempts(env);
  const delayMs = sendConfirmationDelayMs(env);
  for (let attempt = 1; attempt <= attempts; attempt += 1) {
    const confirmed = await recentOwnTextMessage(client, chatId, text, options);
    if (confirmed) return confirmed;
    if (attempt < attempts && delayMs > 0) await wait(delayMs);
  }
  return null;
}

function unconfirmedSendError(chatId = "") {
  const error = new Error("whatsapp_send_not_confirmed");
  error.statusCode = 502;
  error.chatId = chatId;
  return error;
}

async function resolveWhatsAppMentionIds(client, mentions = []) {
  const normalized = Array.isArray(mentions)
    ? mentions.map((mention) => String(mention || "").trim()).filter(Boolean)
    : [String(mentions || "").trim()].filter(Boolean);
  if (!normalized.length || typeof client?.getContactLidAndPhone !== "function") return normalized;
  const resolved = await client.getContactLidAndPhone(normalized).catch(() => null);
  if (!Array.isArray(resolved) || resolved.length !== normalized.length) return normalized;
  return resolved.map((contact, index) =>
    String(contact?.pn || contact?.lid || normalized[index] || "").trim(),
  ).filter(Boolean);
}

async function resolveWhatsAppParticipantAliases(client, participantIds = []) {
  const normalized = normalizeGroupParticipantIds(participantIds);
  if (!normalized.length || typeof client?.getContactLidAndPhone !== "function") return normalized;
  const resolved = await client.getContactLidAndPhone(normalized).catch(() => null);
  if (!Array.isArray(resolved) || resolved.length !== normalized.length) return normalized;
  return normalizeGroupParticipantIds([
    ...normalized,
    ...resolved.flatMap((contact) => [contact?.pn, contact?.lid]),
  ]);
}

function renderWhatsAppMentionPlaceholders(text = "", mentions = []) {
  let rendered = String(text || "");
  for (const [index, mention] of mentions.entries()) {
    const user = String(mention || "").split("@", 1)[0].trim();
    if (!user) continue;
    rendered = rendered.replaceAll(`{{mention:${index}}}`, `@${user}`);
  }
  return rendered;
}

export async function sendWhatsAppTextWithConfirmation({
  client,
  chatId = "",
  text = "",
  mentions = [],
  maxAttempts = 2,
  retryDelayMs = 500,
  env = process.env,
  operationTimeoutMs = null,
  allowUnconfirmed = false,
  confirmationSkipReason = "",
} = {}) {
  const normalizedMentions = await resolveWhatsAppMentionIds(client, mentions);
  const sendOptions = normalizedMentions.length ? { mentions: normalizedMentions } : undefined;
  let lastError = null;
  const attempts = Math.max(1, Number(maxAttempts || 1));
  for (let attempt = 1; attempt <= attempts; attempt += 1) {
    try {
      const sentAtMs = Date.now();
      const sentMessage = await withSendOperationTimeout(
        client.sendMessage(chatId, text, sendOptions),
        "whatsapp_send_message",
        env,
        operationTimeoutMs,
      );
      if (!sendConfirmationRequired(env)) return sentMessage;
      // A server ack on the returned id is definitive and survives degraded
      // chat-history reads; only fall back to the history scan without it.
      const byId = await withSendOperationTimeout(
        // WhatsApp Web may return the sent message with only its local id;
        // the browser-store lookup finds it by that id within the chat.
        confirmSentMessageById(client, sentMessage, env, {
          lookupByLocalId: (localId) => readCachedLocalWhatsAppMessageById(client, localId, chatId),
        }),
        "whatsapp_send_confirm",
        env,
        operationTimeoutMs,
      ).catch(() => ({ unknown: true }));
      if (byId.confirmed) return byId.confirmed;
      // Our message is in WhatsApp Web's store under the returned id but the
      // server ack is late: it was handed over, so never send it a second time.
      if (byId.stored) {
        await appendEvent({
          type: "whatsapp_local_send_confirmation_pending_ack",
          chatId,
          messageId: serializedMessageId(sentMessage),
          ack: byId.ack,
        }, env).catch(() => {});
        return byId.stored;
      }
      await appendEvent({
        type: "whatsapp_local_send_confirmation_by_id_failed",
        chatId,
        messageId: serializedMessageId(sentMessage),
        reason: byId.reason || (byId.failed ? "ack_error" : "unknown"),
        ack: byId.ack ?? null,
        lookupError: byId.lookupError || "",
      }, env).catch(() => {});
      const confirmed = await withSendOperationTimeout(
        confirmRecentOwnTextMessage(client, chatId, text, env, { sinceMs: sentAtMs - 5000 }),
        "whatsapp_send_confirm",
        env,
        operationTimeoutMs,
      ).catch(() => null);
      if (confirmed) return confirmed;
      if (allowUnconfirmed) {
        await appendEvent({
          type: "whatsapp_local_send_confirmation_skipped",
          chatId,
          reason: confirmationSkipReason || "confirmation_unavailable",
          messageId: serializedMessageId(sentMessage),
        }, env).catch(() => {});
        return sentMessage;
      }
      // sendMessage returned a WhatsApp message id and WhatsApp did not report
      // an error: the text was handed to WhatsApp Web, which delivers it itself.
      // Resending on an unverifiable confirmation duplicated messages for
      // recipients, so only ORKESTR_WHATSAPP_RESEND_UNCONFIRMED=1 restores it.
      if (!byId.failed && serializedMessageId(sentMessage) && !resendUnconfirmedSends(env)) {
        await appendEvent({
          type: "whatsapp_local_send_confirmation_unverified",
          chatId,
          messageId: serializedMessageId(sentMessage),
          reason: byId.reason || "unknown",
        }, env).catch(() => {});
        return sentMessage;
      }
      throw unconfirmedSendError(chatId);
    } catch (error) {
      lastError = error;
      if (!transientLocalWhatsAppSendError(error) && !isSendOperationTimeout(error)) throw error;
      const confirmed = await withSendOperationTimeout(
        confirmRecentOwnTextMessage(client, chatId, text, env),
        "whatsapp_send_confirm",
        env,
        operationTimeoutMs,
      ).catch(() => null);
      if (confirmed) return confirmed;
      if (isSendOperationTimeout(error)) throw error;
      if (attempt >= attempts) throw error;
      await wait(retryDelayMs);
    }
  }
  throw lastError || new Error("whatsapp_send_failed");
}

function normalizePairingPhoneNumber(phoneNumber = "") {
  return String(phoneNumber || "").replace(/\D+/g, "").trim();
}

export function normalizeGroupParticipantIds(participantIds = []) {
  const values = Array.isArray(participantIds)
    ? participantIds
    : String(participantIds || "").split(/[\s,]+/g);
  const seen = new Set();
  const normalized = [];
  for (const value of values) {
    const raw = String(value || "").trim();
    const digits = raw.replace(/\D+/g, "");
    const id = raw && !raw.includes("@") && digits ? `${digits}@c.us` : raw;
    const comparable = id.toLowerCase();
    if (!id || seen.has(comparable)) continue;
    seen.add(comparable);
    normalized.push(id);
  }
  return normalized;
}

function maskPairingPhoneNumber(phoneNumber = "") {
  const normalized = normalizePairingPhoneNumber(phoneNumber);
  if (!normalized) return "";
  return `${"*".repeat(Math.max(0, normalized.length - 4))}${normalized.slice(-4)}`;
}

function bridgeRoot(env = process.env) {
  return path.join(dataPaths(env).home, "whatsapp-bridge");
}

function qrPath(accountId, env = process.env) {
  return path.join(bridgeRoot(env), "qrs", `${accountId}.svg`);
}

function qrPngPath(accountId, env = process.env) {
  return path.join(bridgeRoot(env), "qrs", `${accountId}.png`);
}

function qrRawPath(accountId, env = process.env) {
  return path.join(bridgeRoot(env), "qrs", `${accountId}.txt`);
}

function sessionRoot(env = process.env) {
  return path.join(bridgeRoot(env), "sessions");
}

function inboundMediaRoot(env = process.env) {
  return path.join(bridgeRoot(env), "inbound-media");
}

export function webCacheRoot(env = process.env) {
  return path.join(bridgeRoot(env), "web-cache");
}

async function ensureBridgeDirs(env = process.env) {
  await ensureDataDirs(env);
  await fs.mkdir(path.join(bridgeRoot(env), "qrs"), { recursive: true });
  // WhatsApp session credentials: private when first created (existing dirs keep their mode).
  await fs.mkdir(sessionRoot(env), { recursive: true, mode: 0o700 });
  await fs.mkdir(inboundMediaRoot(env), { recursive: true });
  await fs.mkdir(webCacheRoot(env), { recursive: true });
}

async function exists(filePath) {
  try {
    await fs.access(filePath);
    return true;
  } catch {
    return false;
  }
}

function qrUrl(accountId) {
  return `${localWhatsAppBridgeBasePath}/qr.svg?accountId=${encodeURIComponent(accountId)}`;
}

function defaultAccountState(accountId) {
  return {
    accountId,
    label: accountLabel(accountId),
    state: "idle",
    ready: false,
    authenticated: false,
    started: false,
    qrAvailable: false,
    qrUrl: "",
    pairingCode: "",
    pairingCodeUpdatedAt: null,
    pairingPhoneNumber: "",
    phoneNumber: "",
    contactId: "",
    pushName: "",
    authenticatedAt: null,
    readyAt: null,
    loadingPercent: null,
    loadingMessage: "",
    waState: "",
    error: "",
    chatOpsReady: null,
    runtimeUsable: null,
    lastChatOpsProbeAt: null,
    lastChatOpsError: "",
    chatOpsUnavailableSince: null,
    lastRecoveryReason: "",
    lastRecoveryAt: null,
    recoveredChromeLocks: 0,
    recoveredChromeProcesses: 0,
    verifiedLogoutAt: null,
    lastInboundAt: null,
    updatedAt: null,
  };
}

function setAccountState(accountId, patch) {
  const current = accountStates.get(accountId) || defaultAccountState(accountId);
  const next = {
    ...current,
    ...patch,
    accountId,
    label: accountLabel(accountId),
    updatedAt: nowIso(),
  };
  accountStates.set(accountId, next);
  return next;
}

function markLocalWhatsAppAccountReady(accountId, client, patch = {}) {
  const current = accountStates.get(accountId) || defaultAccountState(accountId);
  const timestamp = nowIso();
  const identity = runtimeAccountIdentity({ client });
  return setAccountState(accountId, {
    state: "ready",
    ready: true,
    authenticated: true,
    started: true,
    authenticatedAt: current.authenticatedAt || timestamp,
    readyAt: timestamp,
    qrAvailable: false,
    pairingCode: "",
    pairingCodeUpdatedAt: null,
    loadingPercent: null,
    loadingMessage: "",
    error: "",
    chatOpsReady: true,
    runtimeUsable: true,
    lastChatOpsProbeAt: timestamp,
    lastChatOpsError: "",
    chatOpsUnavailableSince: null,
    phoneNumber: identity.phoneNumber || current.phoneNumber || "",
    contactId: identity.contactId || current.contactId || "",
    pushName: identity.pushName || current.pushName || "",
    ...patch,
  });
}

function verifiedLocalWhatsAppLogoutReason(reason = "") {
  const normalized = String(reason || "").trim().toLowerCase();
  return ["logout", "auth_failure", "authentication_failure"].includes(normalized);
}

async function accountSnapshot(accountId, env = process.env, options = {}) {
  let state = accountStates.get(accountId) || defaultAccountState(accountId);
  const runtime = runtimes.get(accountId);
  const hasClient = Boolean(runtime?.client);
  const readOnly = options.readOnly === true;
  if (!readOnly && hasClient && localWhatsAppChatOpsOnlyRuntimeDegradation(state)) {
    state = setAccountState(accountId, {
      state: "ready",
      ready: true,
      error: "",
      chatOpsReady: false,
      runtimeUsable: true,
      lastRecoveryReason: state.lastRecoveryReason || "chat_ops_probe_unavailable",
      lastRecoveryAt: state.lastRecoveryAt || nowIso(),
    });
  }
  if (
    hasClient &&
    state.ready === true &&
    state.chatOpsReady === false &&
    state.runtimeUsable !== false &&
    localWhatsAppBareRRuntimeError(state.lastChatOpsError || state.error || "")
  ) {
    const nowMs = Number(options.nowMs || Date.now());
    const error = new Error(state.lastChatOpsError || state.error || "r");
    const resetAfterMs = localWhatsAppChatOpsResetAfterMs(env);
    const lastProbeMs = Date.parse(String(state.lastChatOpsProbeAt || ""));
    const staleOutageDue = localWhatsAppChatOpsOutageExpired(state, env, nowMs);
    const recentlyMarkedGrace = state.lastRecoveryReason === "chat_ops_probe_ready_grace" &&
      !staleOutageDue &&
      Number.isFinite(resetAfterMs) &&
      Number.isFinite(lastProbeMs) &&
      lastProbeMs > 0 &&
      nowMs - lastProbeMs < resetAfterMs;
    if (!readOnly && !recentlyMarkedGrace && localWhatsAppChatOpsResetDue(state, error, env, { source: "chat_ops_probe", nowMs })) {
      await handleRecoverableLocalWhatsAppRuntimeInvalidation(accountId, error, env, {
        source: "chat_ops_probe",
        reason: "chat_ops_runtime_error",
        force: true,
        nowMs,
      });
      state = accountStates.get(accountId) || defaultAccountState(accountId);
    }
  }
  if (
    hasClient &&
    state.ready !== true &&
    state.authenticated === true &&
    state.chatOpsReady === true &&
    state.runtimeUsable === true &&
    !state.qrAvailable &&
    !state.pairingCode &&
    !state.error
  ) {
    state = readOnly ? state : markLocalWhatsAppAccountReady(accountId, runtime.client, {
      lastRecoveryReason: state.lastRecoveryReason || "chat_ops_ready_promoted",
      lastRecoveryAt: state.lastRecoveryAt || nowIso(),
    });
  }
  // Only a fresh authenticated lifecycle event clears this authoritative signal.
  const logoutAt = Date.parse(String(state.verifiedLogoutAt || ""));
  const verifiedLogoutIsNewer = Number.isFinite(logoutAt) && logoutAt > 0;
  const effectiveState = verifiedLogoutIsNewer
    ? { ...state, state: "auth_failure", ready: false, authenticated: false, started: false, qrAvailable: false }
    : state;
  const runtimeMissing = Boolean(!hasClient && (effectiveState.ready || effectiveState.state === "authenticated" || (effectiveState.authenticated && effectiveState.started)));
  const runtimeUnavailable = effectiveState.runtimeUsable === false;
  const staleReadyRuntime = Boolean((effectiveState.ready || runtimeMissing) && !hasClient);
  const diagnosticProbeFailed = readOnly && options.chatOpsProbe?.ok === false;
  const runtimeReady = Boolean(effectiveState.ready && hasClient && !runtimeUnavailable);
  const ready = runtimeReady && !diagnosticProbeFailed;
  const accountState = verifiedLogoutIsNewer
    ? "auth_failure"
    : staleReadyRuntime
      ? "stale_runtime"
      : diagnosticProbeFailed && effectiveState.state === "ready"
        ? "degraded"
        : effectiveState.state;
  // After a verified logout no QR is offered until a new pairing starts.
  const qrAvailable = !verifiedLogoutIsNewer && Boolean(state.qrAvailable || (await exists(qrPath(accountId, env))));
  return {
    ...effectiveState,
    state: accountState,
    ready,
    chatOpsReady: diagnosticProbeFailed ? false : effectiveState.chatOpsReady === false ? false : runtimeReady ? true : runtimeUnavailable ? false : null,
    runtimeUsable: runtimeReady ? true : runtimeUnavailable ? false : null,
    error: verifiedLogoutIsNewer
      ? "whatsapp_session_logout_verified"
      : staleReadyRuntime
        ? "whatsapp_local_runtime_missing"
        : diagnosticProbeFailed
          ? "whatsapp_chat_ops_probe_failed"
          : effectiveState.error,
    clientId: clientIdForAccount(accountId, env),
    sessionRoot: sessionRootForAccount(accountId, env),
    localAuthSessionDir: localAuthSessionDirForAccount(accountId, env),
    sessionRootAlreadyIncludesClient: sessionRootAlreadyIncludesClient(accountId, env),
    qrAvailable,
    qrUrl: qrAvailable ? qrUrl(accountId) : "",
    started: Boolean(effectiveState.started || (!verifiedLogoutIsNewer && runtimes.has(accountId))),
    capabilities: {
      auth: verifiedLogoutIsNewer ? "unavailable" : effectiveState.authenticated ? "available" : "unknown",
      read: diagnosticProbeFailed ? "degraded" : runtimeReady && effectiveState.chatOpsReady !== false ? "available" : runtimeUnavailable ? "unavailable" : "unknown",
      send: runtimeReady ? "available" : runtimeUnavailable ? "unavailable" : "unknown",
      inbound: diagnosticProbeFailed ? "degraded" : runtimeReady && effectiveState.chatOpsReady !== false ? "available" : runtimeUnavailable ? "unavailable" : "unknown",
      // An SDK method proves API shape only. A create capability needs authoritative create evidence.
      groupCreate: runtimeReady ? "unknown" : runtimeUnavailable ? "unavailable" : "unknown",
    },
    provenance: attestWhatsAppRuntimeProvenance({ accountId, runtime }),
    historyRead: historyReadHealth(accountId),
    warnings: historyReadWarnings(accountId),
    ...(readOnly && options.force === true && runtimeReady ? {
      groupCreateProtocol: await withLocalWhatsAppProbeTimeout(inspectWhatsAppGroupCreateProtocol(runtime.client), "whatsapp_group_protocol_probe", env)
        .catch(() => ({ available: false, adapter: "group_create_v1" })),
    } : {}),
  };
}

export function reduceLocalWhatsAppBridgeState(accounts) {
  if (accounts.some((account) => account.ready && (account.chatOpsReady === false || account.runtimeUsable === false))) return "failed";
  if (accounts.some((account) => account.ready)) return "ready";
  if (accounts.some((account) => account.pairingCode || account.state === "pairing_code")) return "pairing_code";
  if (accounts.some((account) => account.qrAvailable)) return "qr_needed";
  if (accounts.some((account) => account.state === "starting")) return "starting";
  if (accounts.some((account) => ["startup_timeout", "auth_failure", "auth_ready_timeout", "dependency_missing", "failed", "stale_runtime", "degraded"].includes(account.state))) return "failed";
  if (accounts.some((account) => account.authenticated || account.state === "authenticated")) return "authenticated";
  if (accounts.some((account) => account.state === "disconnected")) return "disconnected";
  return "idle";
}

function isGroupChatId(chatId) {
  return /@g\.us$/i.test(String(chatId || "").trim());
}

function localAccountMatches(accountId, selectedAccountId, env = process.env) {
  const account = String(accountId || "").trim();
  if (!account) return true;
  return account === selectedAccountId;
}

function addChat(target, chat) {
  const id = String(chat?.id || "").trim();
  if (!id) return;
  const existing = target.get(id) || {};
  target.set(id, {
    ...existing,
    ...chat,
    id,
    name: String(chat.name || existing.name || id).trim(),
    isGroup: Boolean(chat.isGroup ?? existing.isGroup ?? isGroupChatId(id)),
    unreadCount: Number(chat.unreadCount ?? existing.unreadCount ?? 0) || 0,
    timestamp: chat.timestamp || existing.timestamp || null,
  });
}

// The message's own id in "<true|false>_<chat>_<id>[_<suffix>]" (suffixes such
// as "_out" or a group participant follow it): the same message can come back
// on another chat id (phone id vs. hidden @lid id).
function messageLocalId(messageId = "") {
  const parts = String(messageId || "").trim().split("_");
  if (parts.length < 3 || !["true", "false"].includes(parts[0])) return "";
  return parts[2] || "";
}

function isOutboundMessageId(messageId = "") {
  const local = messageLocalId(messageId);
  return outboundMessageIds.has(String(messageId || "").trim()) || Boolean(local && outboundMessageIds.has(`local:${local}`));
}

function rememberOutboundMessageId(messageId) {
  const id = String(messageId || "").trim();
  if (!id) return;
  const local = messageLocalId(id);
  if (local) outboundMessageIds.add(`local:${local}`);
  outboundMessageIds.add(id);
  if (outboundMessageIds.size > 1000) {
    const [oldest] = outboundMessageIds;
    outboundMessageIds.delete(oldest);
  }
}

function outboundEchoTtlMs(env = process.env) {
  const parsed = Number(env.ORKESTR_WHATSAPP_OUTBOUND_ECHO_TTL_MS || 30 * 60 * 1000);
  return Number.isFinite(parsed) ? Math.max(60_000, Math.floor(parsed)) : 30 * 60 * 1000;
}

function textKey(accountId, chatId, text) {
  return `${String(accountId || "").trim()}:${String(chatId || "").trim()}:${String(text || "").replace(/\s+/g, " ").trim()}`;
}

function anyAccountTextKey(chatId, text) {
  return textKey("*", chatId, text);
}

function pruneOutboundTextKeys(env = process.env) {
  const cutoff = Date.now() - outboundEchoTtlMs(env);
  for (const [key, rememberedAt] of outboundMessageTextKeys.entries()) {
    if (Number(rememberedAt || 0) < cutoff) outboundMessageTextKeys.delete(key);
  }
  const rawLimit = Number(env.ORKESTR_WHATSAPP_OUTBOUND_ECHO_TEXT_LIMIT || 5000);
  const limit = Number.isFinite(rawLimit) ? Math.max(500, Math.floor(rawLimit)) : 5000;
  while (outboundMessageTextKeys.size > limit) {
    const [oldest] = outboundMessageTextKeys.keys();
    outboundMessageTextKeys.delete(oldest);
  }
}

function rememberOutboundTextKey(key, env = process.env) {
  if (!key || key.endsWith(":")) return;
  outboundMessageTextKeys.set(key, Date.now());
  pruneOutboundTextKeys(env);
}

function rememberOutboundText(accountId, chatId, text, env = process.env, options = {}) {
  rememberOutboundTextKey(textKey(accountId, chatId, text), env);
  const crossAccountKey = anyAccountTextKey(chatId, text);
  if (options.crossAccount === false) outboundMessageTextKeys.delete(crossAccountKey);
  else rememberOutboundTextKey(crossAccountKey, env);
}

function outboundTextRecentlySent(accountId, chatId, text, env = process.env) {
  pruneOutboundTextKeys(env);
  const accountKey = textKey(accountId, chatId, text);
  const chatKey = anyAccountTextKey(chatId, text);
  return Boolean((accountKey && outboundMessageTextKeys.has(accountKey)) || (chatKey && outboundMessageTextKeys.has(chatKey)));
}

function pruneOutboundAttachmentKeys(env = process.env) {
  const cutoff = Date.now() - outboundEchoTtlMs(env);
  for (const [key, rememberedAt] of outboundAttachmentKeys.entries()) {
    if (Number(rememberedAt || 0) < cutoff) outboundAttachmentKeys.delete(key);
  }
  for (const [key, rememberedAt] of outboundAttachmentSizeKeys.entries()) {
    if (Number(rememberedAt || 0) < cutoff) outboundAttachmentSizeKeys.delete(key);
  }
  while (outboundAttachmentKeys.size > 500) {
    const [oldest] = outboundAttachmentKeys.keys();
    outboundAttachmentKeys.delete(oldest);
  }
  while (outboundAttachmentSizeKeys.size > 500) {
    const [oldest] = outboundAttachmentSizeKeys.keys();
    outboundAttachmentSizeKeys.delete(oldest);
  }
}

function attachmentEchoFilename(attachment = {}) {
  return path.basename(String(attachment.filename || attachment.path || "").trim());
}

function attachmentEchoKey(accountId, chatId, attachment = {}) {
  const filename = attachmentEchoFilename(attachment);
  if (!filename) return "";
  return [
    String(accountId || "").trim(),
    String(chatId || "").trim(),
    filename,
  ].join(":");
}

function anyAccountAttachmentEchoKey(chatId, attachment = {}) {
  return attachmentEchoKey("*", chatId, attachment);
}

function attachmentEchoSizeKey(accountId, chatId, attachment = {}) {
  const size = Number(attachment.size);
  if (!Number.isFinite(size) || size <= 0) return "";
  return [
    String(accountId || "").trim(),
    String(chatId || "").trim(),
    Math.floor(size),
  ].join(":");
}

function rememberOutboundAttachment(accountId, chatId, attachment = {}, env = process.env, options = {}) {
  const key = attachmentEchoKey(accountId, chatId, attachment);
  const crossAccountKey = anyAccountAttachmentEchoKey(chatId, attachment);
  const sizeKey = attachmentEchoSizeKey(accountId, chatId, attachment);
  const rememberedAt = Date.now();
  if (key && !key.endsWith("::")) outboundAttachmentKeys.set(key, rememberedAt);
  if (options.crossAccount === false) outboundAttachmentKeys.delete(crossAccountKey);
  else if (crossAccountKey && !crossAccountKey.endsWith("::")) outboundAttachmentKeys.set(crossAccountKey, rememberedAt);
  if (sizeKey && !sizeKey.endsWith("::")) outboundAttachmentSizeKeys.set(sizeKey, rememberedAt);
  pruneOutboundAttachmentKeys(env);
}

function outboundAttachmentsRecentlySent(accountId, chatId, attachments = [], env = process.env, options = {}) {
  const items = Array.isArray(attachments) ? attachments : [];
  if (!items.length) return false;
  pruneOutboundAttachmentKeys(env);
  return items.every((attachment) => {
    const key = attachmentEchoKey(accountId, chatId, attachment);
    if (key && outboundAttachmentKeys.has(key)) return true;
    const chatKey = anyAccountAttachmentEchoKey(chatId, attachment);
    if (chatKey && outboundAttachmentKeys.has(chatKey)) return true;
    const sizeKey = attachmentEchoSizeKey(accountId, chatId, attachment);
    return Boolean(options.allowSizeOnly && sizeKey && outboundAttachmentSizeKeys.has(sizeKey));
  });
}

function inboundAttachmentEchoCandidates(message = {}) {
  const body = String(message.body || "").trim();
  const names = [
    message.filename,
    message.fileName,
    message._data?.filename,
    message._data?.fileName,
    message.rawData?.filename,
    message.mediaData?.filename,
    message.hasMedia || message.type === "document" ? body : "",
  ].map((value) => String(value || "").trim()).filter(Boolean);
  const seen = new Set();
  return names
    .filter((name) => {
      const key = name.toLowerCase();
      if (seen.has(key)) return false;
      seen.add(key);
      return true;
    })
    .map((filename) => ({ filename }));
}

function rememberInboundFailureNotice(accountId, eventId) {
  const key = `${String(accountId || "").trim()}:${String(eventId || "").trim()}`;
  if (!key.endsWith(":")) inboundFailureNoticeKeys.add(key);
  if (inboundFailureNoticeKeys.size > 500) {
    const [oldest] = inboundFailureNoticeKeys;
    inboundFailureNoticeKeys.delete(oldest);
  }
  return key;
}

function hasInboundFailureNotice(accountId, eventId) {
  const key = `${String(accountId || "").trim()}:${String(eventId || "").trim()}`;
  return Boolean(key.trim() && inboundFailureNoticeKeys.has(key));
}

function serializedId(value) {
  if (!value) return "";
  if (typeof value === "string") return value.trim();
  if (typeof value === "number" || typeof value === "bigint") return String(value);
  for (const candidate of [value._serialized, value.user]) {
    if (typeof candidate !== "string" && typeof candidate !== "number" && typeof candidate !== "bigint") continue;
    const text = String(candidate).trim();
    if (text && text !== "[object Object]") return text;
  }
  if (value.id && value.id !== value) {
    const nested = serializedId(value.id);
    if (nested) return nested;
  }
  const rendered = typeof value.toString === "function" ? String(value.toString()).trim() : "";
  return rendered && rendered !== "[object Object]" ? rendered : "";
}

function runtimeAccountIdentity(runtime = {}) {
  const info = runtime?.client?.info || {};
  const wid = info.wid || info.me || {};
  const contactId = serializedId(wid);
  const user = String(wid?.user || "").replace(/\D+/g, "").trim();
  const server = String(wid?.server || "").trim().toLowerCase();
  const phoneNumber = user && (server === "c.us" || /@c\.us$/i.test(contactId)) ? `+${user}` : "";
  return {
    phoneNumber,
    contactId,
    pushName: String(info.pushname || info.pushName || info.name || "").trim(),
  };
}

function runtimeIdentity(runtime) {
  return serializedId(runtime?.client?.info?.wid || runtime?.client?.info?.me);
}

// Newer WhatsApp addresses the owner's own "Message yourself" chat by a
// hidden @lid id, while the chat is bound by the phone id (@c.us). For the
// owner's own messages, map an @lid that belongs to the owner's number back
// to that number so the self-chat binding matches. Cached per LID.
const ownLidPhoneCache = new Map();
export async function localWhatsAppSelfChatId(client, chatId = "", fromMe = false, sender = "") {
  const id = String(chatId || "").trim();
  if (!fromMe || !id.endsWith("@lid")) return id;
  const own = String(client?.info?.wid?._serialized || "").trim();
  if (!own) return id;
  // In "Message yourself" the owner's own message goes from their LID to the
  // same LID: no lookup needed (lookups can fail while WhatsApp Web is slow).
  const from = String(sender || "").trim().replace(/:\d+(?=@)/, "");
  if (from && from === id) {
    ownLidPhoneCache.set(id, own);
    return own;
  }
  if (!ownLidPhoneCache.has(id)) {
    if (typeof client?.getContactLidAndPhone !== "function") return id;
    const [contact] = await client.getContactLidAndPhone([id]).catch(() => []) || [];
    const phone = String(contact?.pn || "").trim();
    if (!phone) return id;
    ownLidPhoneCache.set(id, phone);
  }
  return ownLidPhoneCache.get(id) === own ? own : id;
}

export function localWhatsAppMessageRouteFields(message = {}) {
  const fromMe = Boolean(message?.fromMe);
  const remote = serializedId(message?.id?.remote);
  const chatId = String(fromMe
    ? (message?.to || remote || message?.from || "")
    : (message?.from || remote || message?.to || "")
  ).trim();
  const from = String(message?.author || message?.from || "").trim();
  return { chatId, from, fromMe };
}

async function knownLocalWhatsAppChats(accountId, env = process.env) {
  const selectedAccountId = normalizeAccountId(accountId, env);
  const known = new Map();
  const eligibleChatIds = new Set();
  const suppressedChatIds = new Set();
  const threads = await listThreads(env).catch(() => []);
  for (const thread of threads) {
    const binding = thread?.binding || {};
    if (String(binding.connector || "whatsapp").trim().toLowerCase() !== "whatsapp") continue;
    const chatId = String(binding.chatId || "").trim();
    const accountIds = [...whatsappBindingAccountIds(binding)];
    if (!chatId || (accountIds.length && !accountIds.some((candidate) => localAccountMatches(candidate, selectedAccountId, env)))) continue;
    if (whatsappBindingIsRouteEligible(binding)) eligibleChatIds.add(chatId);
  }
  for (const thread of threads) {
    const binding = thread?.binding || {};
    if (String(binding.connector || "whatsapp").trim().toLowerCase() !== "whatsapp") continue;
    const chatId = String(binding.chatId || "").trim();
    const accountIds = [...whatsappBindingAccountIds(binding)];
    if (!chatId || (accountIds.length && !accountIds.some((candidate) => localAccountMatches(candidate, selectedAccountId, env)))) continue;
    if (!whatsappBindingIsRouteEligible(binding)) {
      if (!eligibleChatIds.has(chatId)) suppressedChatIds.add(chatId);
      continue;
    }
    addChat(known, {
      id: chatId,
      name: String(binding.displayName || thread.bindingName || thread.name || thread.title || chatId).trim(),
      isGroup: isGroupChatId(chatId),
      unreadCount: 0,
      timestamp: binding.updatedAt || thread.updatedAt || thread.createdAt || null,
      source: "thread_binding",
      threadId: thread.id,
      accountId: String(binding.responderAccountId || binding.outboundAccountId || binding.senderAccountId || selectedAccountId).trim(),
    });
  }
  const state = await readJson(dataPaths(env).whatsapp, { inboundEvents: [], outboundDeliveries: [] }).catch(() => ({ inboundEvents: [], outboundDeliveries: [] }));
  for (const event of state.inboundEvents || []) {
    const chatId = String(event?.chatId || "").trim();
    if (suppressedChatIds.has(chatId)) continue;
    if (!chatId || !localAccountMatches(event.accountId, selectedAccountId, env)) continue;
    addChat(known, {
      id: chatId,
      name: String(event.chatName || event.displayName || event.chatId || chatId).trim(),
      isGroup: isGroupChatId(chatId),
      timestamp: event.receivedAt || event.createdAt || null,
      source: "inbound_event",
      accountId: String(event.accountId || selectedAccountId).trim(),
    });
  }
  for (const delivery of state.outboundDeliveries || []) {
    const chatId = String(delivery?.chatId || "").trim();
    if (suppressedChatIds.has(chatId)) continue;
    if (!chatId || !localAccountMatches(delivery.accountId, selectedAccountId, env)) continue;
    addChat(known, {
      id: chatId,
      name: chatId,
      isGroup: isGroupChatId(chatId),
      timestamp: delivery.deliveredAt || null,
      source: "outbound_delivery",
      accountId: String(delivery.accountId || selectedAccountId).trim(),
    });
  }
  return [...known.values()].sort((a, b) =>
    String(a.name || a.id).localeCompare(String(b.name || b.id), undefined, { sensitivity: "base" }),
  );
}

async function suppressedLocalWhatsAppChatIds(accountId, env = process.env) {
  const selectedAccountId = normalizeAccountId(accountId, env);
  const threads = await listThreads(env).catch(() => []);
  const eligibleChatIds = new Set();
  const suppressed = new Set();
  for (const thread of threads) {
    const binding = thread?.binding || {};
    if (String(binding.connector || "whatsapp").trim().toLowerCase() !== "whatsapp") continue;
    const chatId = String(binding.chatId || "").trim();
    const accountIds = [...whatsappBindingAccountIds(binding)];
    if (!chatId || (accountIds.length && !accountIds.some((candidate) => localAccountMatches(candidate, selectedAccountId, env)))) continue;
    if (whatsappBindingIsRouteEligible(binding)) eligibleChatIds.add(chatId);
  }
  for (const thread of threads) {
    const binding = thread?.binding || {};
    if (String(binding.connector || "whatsapp").trim().toLowerCase() !== "whatsapp") continue;
    if (whatsappBindingIsRouteEligible(binding)) continue;
    const chatId = String(binding.chatId || "").trim();
    const accountIds = [...whatsappBindingAccountIds(binding)];
    if (!chatId || eligibleChatIds.has(chatId) || (accountIds.length && !accountIds.some((candidate) => localAccountMatches(candidate, selectedAccountId, env)))) continue;
    suppressed.add(chatId);
  }
  return suppressed;
}

function localWhatsAppChatOpsProbeIntervalMs(env = process.env) {
  const parsed = Number(env.ORKESTR_WHATSAPP_CHAT_OPS_PROBE_INTERVAL_MS || env.WA_CHAT_OPS_PROBE_INTERVAL_MS || 30_000);
  return Number.isFinite(parsed) ? Math.max(1000, parsed) : 30_000;
}

function localWhatsAppChatOpsProbeTimeoutMs(env = process.env) {
  const parsed = Number(env.ORKESTR_WHATSAPP_CHAT_OPS_PROBE_TIMEOUT_MS || env.WA_CHAT_OPS_PROBE_TIMEOUT_MS || 2500);
  return Number.isFinite(parsed) ? Math.min(5000, Math.max(500, parsed)) : 2500;
}

function localWhatsAppRuntimeDestroyTimeoutMs(env = process.env) {
  const parsed = Number(env.ORKESTR_WHATSAPP_RUNTIME_DESTROY_TIMEOUT_MS || env.WA_RUNTIME_DESTROY_TIMEOUT_MS || 5000);
  return Number.isFinite(parsed) ? Math.max(10, parsed) : 5000;
}

function localWhatsAppChatOpsReadyGraceMs(env = process.env) {
  const parsed = Number(env.ORKESTR_WHATSAPP_CHAT_OPS_READY_GRACE_MS || env.WA_CHAT_OPS_READY_GRACE_MS || 30_000);
  return Number.isFinite(parsed) ? Math.max(0, parsed) : 30_000;
}

function localWhatsAppChatOpsResetAfterMs(env = process.env) {
  const raw = String(env.ORKESTR_WHATSAPP_CHAT_OPS_RESET_AFTER_MS || env.WA_CHAT_OPS_RESET_AFTER_MS || "30000").trim().toLowerCase();
  if (["0", "false", "no", "off", "never"].includes(raw)) return Infinity;
  const parsed = Number(raw);
  return Number.isFinite(parsed) ? Math.max(0, parsed) : 30_000;
}

function localWhatsAppChatOpsOutageExpired(state = {}, env = process.env, nowMs = Date.now()) {
  const resetAfterMs = localWhatsAppChatOpsResetAfterMs(env);
  if (!Number.isFinite(resetAfterMs)) return false;
  const unavailableSinceMs = Date.parse(String(state.chatOpsUnavailableSince || ""));
  if (!Number.isFinite(nowMs) || !Number.isFinite(unavailableSinceMs) || unavailableSinceMs <= 0) return false;
  return nowMs - unavailableSinceMs >= resetAfterMs;
}

function localWhatsAppChatOpsProbeReadEnabled(env = process.env, options = {}) {
  if (options.deep === true || options.read === true) return true;
  const raw = String(env.ORKESTR_WHATSAPP_CHAT_OPS_PROBE_READ || env.WA_CHAT_OPS_PROBE_READ || "").trim().toLowerCase();
  return ["1", "true", "yes", "on"].includes(raw);
}

function localWhatsAppStatusChatOpsProbeEnabled(env = process.env, options = {}) {
  if (options.probeChatOps === true || options.deep === true || options.read === true) return true;
  if (options.probeChatOps === false) return false;
  const raw = String(env.ORKESTR_WHATSAPP_STATUS_CHAT_OPS_PROBE || env.WA_STATUS_CHAT_OPS_PROBE || "").trim().toLowerCase();
  return ["1", "true", "yes", "on"].includes(raw);
}

function withLocalWhatsAppProbeTimeout(promise, label = "whatsapp_chat_ops_probe", env = process.env) {
  return Promise.race([
    promise,
    new Promise((_, reject) => {
      const timer = setTimeout(() => reject(new Error(`${label}_timeout`)), localWhatsAppChatOpsProbeTimeoutMs(env));
      if (typeof timer.unref === "function") timer.unref();
    }),
  ]);
}

async function probeLocalWhatsAppBrowserStore(client, env = process.env) {
  if (!client?.pupPage || typeof client.pupPage.evaluate !== "function") return { ok: false, reason: "pup_page_unavailable" };
  try {
    const result = await withLocalWhatsAppProbeTimeout(client.pupPage.evaluate(() => {
      const requireModule = typeof window?.require === "function" ? window.require : null;
      let collections = null;
      try {
        collections = requireModule?.("WAWebCollections") || null;
      } catch {
        collections = null;
      }
      const chatStore = collections?.Chat || window?.Store?.Chat || null;
      const msgStore = collections?.Msg || window?.Store?.Msg || null;
      const appState = String(window?.AuthStore?.AppState?.state || window?.Store?.AppState?.state || "");
      const chatCount = typeof chatStore?.getModelsArray === "function"
        ? chatStore.getModelsArray().length
        : Array.isArray(chatStore?.models)
          ? chatStore.models.length
          : Number.isFinite(Number(chatStore?.length))
            ? Number(chatStore.length)
            : null;
      const storeReady = Boolean(chatStore && msgStore);
      const connected = !appState || appState.toUpperCase() === "CONNECTED";
      return {
        ok: Boolean(storeReady && connected),
        appState,
        chatCount,
        hasChatStore: Boolean(chatStore),
        hasMsgStore: Boolean(msgStore),
        wwebjs: typeof window?.WWebJS,
      };
    }), "whatsapp_browser_store_probe", env);
    return result?.ok
      ? { ok: true, ...result }
      : { ok: false, reason: "browser_store_unavailable", ...(result || {}) };
  } catch (error) {
    return { ok: false, reason: error?.message || String(error) };
  }
}

async function probeLocalWhatsAppAccountChatOps(accountId = "", env = process.env, options = {}) {
  const normalized = String(accountId || "").trim();
  if (!normalized) return { ok: false, reason: "missing_account" };
  const runtime = runtimes.get(normalized);
  const state = accountStates.get(normalized) || defaultAccountState(normalized);
  if (!runtime?.client) return { ok: false, reason: "missing_client" };
  const nowMs = Number(options.nowMs || Date.now());
  if (!state.ready) {
    if (state.authenticated || state.started) {
      const browserStore = await probeLocalWhatsAppBrowserStore(runtime.client, env);
      const appStateConnected = String(browserStore?.appState || "").trim().toUpperCase() === "CONNECTED";
      if (browserStore?.ok && (state.authenticated || appStateConnected)) {
        if (!options.readOnly) {
          markLocalWhatsAppAccountReady(normalized, runtime.client, {
            lastRecoveryReason: "browser_store_ready_fallback",
            lastRecoveryAt: nowIso(),
          });
          await appendEvent({
            type: "whatsapp_local_browser_store_ready_promoted",
            accountId: normalized,
            source: String(options.source || "chat_ops_probe"),
            previousState: String(state.state || ""),
            authenticated: Boolean(state.authenticated),
            chatCount: browserStore.chatCount ?? null,
            appState: String(browserStore.appState || ""),
          }, env).catch(() => {});
        }
        return { ok: true, fallback: "browser_store_ready", chatCount: browserStore.chatCount ?? null };
      }
      return {
        ok: false,
        reason: "not_ready",
        browserStoreReason: String(browserStore?.reason || ""),
        appState: String(browserStore?.appState || ""),
      };
    }
    return { ok: false, reason: "not_ready" };
  }
  const lastProbeMs = Date.parse(String(state.lastChatOpsProbeAt || ""));
  if (!options.force && Number.isFinite(lastProbeMs) && lastProbeMs > 0 && nowMs - lastProbeMs < localWhatsAppChatOpsProbeIntervalMs(env)) {
    return { ok: state.chatOpsReady !== false && state.runtimeUsable !== false, cached: true };
  }
  if (typeof runtime.client.getChats !== "function") {
    if (!options.readOnly) setAccountState(normalized, {
      chatOpsReady: true,
      runtimeUsable: true,
      lastChatOpsProbeAt: nowIso(),
      lastChatOpsError: "",
      chatOpsUnavailableSince: null,
    });
    return { ok: true, skipped: "getChats_unavailable" };
  }
  try {
    const chats = await withLocalWhatsAppProbeTimeout(Promise.resolve(runtime.client.getChats()), "whatsapp_get_chats", env);
    const sample = (Array.isArray(chats) ? chats : []).find((chat) => String(chat?.id?._serialized || chat?.id || "").trim());
    const sampleId = String(sample?.id?._serialized || sample?.id || "").trim();
    if (localWhatsAppChatOpsProbeReadEnabled(env, options) && sampleId && typeof runtime.client.getChatById === "function") {
      await withLocalWhatsAppProbeTimeout(Promise.resolve(runtime.client.getChatById(sampleId)), "whatsapp_get_chat_by_id", env);
    }
    if (!options.readOnly) setAccountState(normalized, {
      chatOpsReady: true,
      runtimeUsable: true,
      lastChatOpsProbeAt: nowIso(),
      lastChatOpsError: "",
      chatOpsUnavailableSince: null,
      error: "",
    });
    return { ok: true, chatCount: Array.isArray(chats) ? chats.length : 0, sampleChatId: sampleId };
  } catch (error) {
    // A slow chat list (many chats, slow host) is not a broken runtime: check
    // the cheap browser store before marking chat operations unusable.
    const browserStore = localWhatsAppBareRRuntimeError(error) || /whatsapp_get_chats_timeout/.test(String(error?.message || error))
      ? await probeLocalWhatsAppBrowserStore(runtime.client, env)
      : null;
    if (browserStore?.ok) {
      if (!options.readOnly) {
        markLocalWhatsAppAccountReady(normalized, runtime.client, {
          lastRecoveryReason: state.lastRecoveryReason || "browser_store_chat_ops_fallback",
          lastRecoveryAt: state.lastRecoveryAt || nowIso(),
        });
        await appendEvent({
          type: "whatsapp_local_chat_ops_probe_browser_store_ready",
          accountId: normalized,
          source: String(options.source || "chat_ops_probe"),
          chatCount: browserStore.chatCount ?? null,
          appState: String(browserStore.appState || ""),
        }, env).catch(() => {});
      }
      return { ok: true, fallback: "browser_store", chatCount: browserStore.chatCount ?? null };
    }
    const recoverable = options.readOnly ? false : await handleRecoverableLocalWhatsAppRuntimeInvalidation(normalized, error, env, {
      source: "chat_ops_probe",
      reason: "chat_ops_runtime_error",
      force: options.force === true,
      nowMs,
    });
    if (!recoverable) {
      if (!options.readOnly) setAccountState(normalized, {
        chatOpsReady: false,
        runtimeUsable: false,
        lastChatOpsProbeAt: nowIso(),
        lastChatOpsError: error?.message || String(error),
      });
    }
    return { ok: false, error: error?.message || String(error), recoverable, readOnly: options.readOnly === true };
  }
}

export async function getLocalWhatsAppBridgeStatus(env = process.env, options = {}) {
  const accountIds = await managedLocalWhatsAppAccountIds(env);
  const chatOpsProbes = new Map();
  if (localWhatsAppStatusChatOpsProbeEnabled(env, options)) {
    const probes = await Promise.all(accountIds.map(async (accountId) => ({
      accountId,
      probe: await probeLocalWhatsAppAccountChatOps(accountId, env, options).catch((error) => ({
        ok: false,
        error: error?.message || String(error),
      })),
    })));
    for (const { accountId, probe } of probes) chatOpsProbes.set(accountId, probe);
  }
  const accounts = await Promise.all(accountIds.map((accountId) => accountSnapshot(accountId, env, {
    ...options,
    chatOpsProbe: chatOpsProbes.get(accountId) || null,
  })));
  const state = reduceLocalWhatsAppBridgeState(accounts);
  const chatOpsReady = !accounts.some((account) => account.chatOpsReady === false);
  const runtimeUsable = !accounts.some((account) => account.runtimeUsable === false);
  const qrAccount = accounts.find((account) => account.qrAvailable);
  const activeTyping = [...typingSessions.values()].map((session) => ({
    accountId: session.accountId,
    chatId: session.chatId,
    startedAt: session.startedAt ? new Date(session.startedAt).toISOString() : null,
    lastSyncedAt: session.lastSyncedAt ? new Date(session.lastSyncedAt).toISOString() : null,
  }));
  return {
    ok: true,
    mode: "local",
    state,
    ready: state === "ready" && chatOpsReady && runtimeUsable,
    clientReady: state === "ready" && runtimeUsable,
    authenticated: accounts.some((account) => account.authenticated || account.ready),
    chatOpsReady,
    runtimeUsable,
    qrAvailable: Boolean(qrAccount),
    qrUrl: qrAccount?.qrUrl || "",
    maxAccounts: accountIds.length,
    accounts,
    activeTypingCount: activeTyping.length,
    activeTyping,
  };
}

async function loadBridgeDependencies() {
  const [whatsappModule, qrcodeModule] = await Promise.all([
    import("whatsapp-web.js"),
    import("qrcode"),
  ]);
  return {
    whatsapp: whatsappModule.default || whatsappModule,
    qrcode: qrcodeModule.default || qrcodeModule,
  };
}

function puppeteerOptions(env = process.env) {
  const executablePath = whatsappChromePath(env);
  const protocolTimeout = puppeteerProtocolTimeoutMs(env);
  return {
    headless: true,
    pipe: true,
    ...(executablePath ? { executablePath } : {}),
    protocolTimeout,
    args: [
      "--disable-dev-shm-usage",
      "--disable-gpu",
      "--no-first-run",
      "--no-sandbox",
      "--disable-setuid-sandbox",
    ],
  };
}

function whatsappUserAgent(env = process.env) {
  return String(
    env.WA_USER_AGENT ||
    env.WHATSAPP_USER_AGENT ||
    "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/147.0.0.0 Safari/537.36",
  ).trim();
}

function typingRefreshMs(env = process.env) {
  const parsed = Number(env.ORKESTR_WHATSAPP_TYPING_REFRESH_MS || env.WA_TYPING_REFRESH_MS || 8000);
  return Number.isFinite(parsed) ? Math.max(2000, parsed) : 8000;
}

function typingOperationTimeoutMs(env = process.env) {
  const parsed = Number(env.ORKESTR_WHATSAPP_TYPING_OPERATION_TIMEOUT_MS || env.WA_TYPING_OPERATION_TIMEOUT_MS || 2500);
  return Number.isFinite(parsed) ? Math.max(500, parsed) : 2500;
}

function typingMaxTtlMs(env = process.env) {
  const parsed = Number(env.ORKESTR_WHATSAPP_TYPING_MAX_TTL_MS || env.WA_TYPING_MAX_TTL_MS || 30_000);
  return Number.isFinite(parsed) ? Math.max(1000, parsed) : 30_000;
}

function typingStopGraceMs(env = process.env) {
  const parsed = Number(env.ORKESTR_WHATSAPP_TYPING_STOP_GRACE_MS || env.WA_TYPING_STOP_GRACE_MS || 10_000);
  return Number.isFinite(parsed) ? Math.max(0, parsed) : 10_000;
}

function typingRefreshFailureLimit(env = process.env) {
  const parsed = Number(
    env.ORKESTR_WHATSAPP_TYPING_REFRESH_FAILURE_LIMIT ||
    env.WA_TYPING_REFRESH_FAILURE_LIMIT ||
    env.ORKESTR_WHATSAPP_TYPING_MAX_REFRESH_FAILURES ||
    env.WA_TYPING_MAX_REFRESH_FAILURES ||
    3,
  );
  return Number.isFinite(parsed) ? Math.max(1, Math.floor(parsed)) : 3;
}

export function localWhatsAppTypingClearRetryDelaysMs(env = process.env) {
  const raw = String(env.ORKESTR_WHATSAPP_TYPING_CLEAR_RETRY_MS || env.WA_TYPING_CLEAR_RETRY_MS || "750,2500,8000").trim();
  if (!raw || raw === "0" || raw.toLowerCase() === "off") return [];
  const delays = raw
    .split(/[\s,]+/)
    .map((item) => Number(item))
    .filter((item) => Number.isFinite(item) && item >= 0 && item <= 60_000);
  return [...new Set(delays)];
}

function typingKey(accountId, chatId) {
  return `${String(accountId || "").trim()}:${String(chatId || "").trim()}`;
}

function clearTypingSessionTimers(session) {
  if (!session) return;
  if (session.interval) clearInterval(session.interval);
  if (session.ttlTimer) clearTimeout(session.ttlTimer);
  session.interval = null;
  session.ttlTimer = null;
  session.closed = true;
}

function withTypingOperationTimeout(promise, label = "typing_operation", env = process.env) {
  return Promise.race([
    promise,
    new Promise((_, reject) => {
      const timer = setTimeout(() => reject(new Error(`${label}_timeout`)), typingOperationTimeoutMs(env));
      if (typeof timer.unref === "function") timer.unref();
    }),
  ]);
}

async function directChatstate(runtime, chatId, state, env = process.env) {
  const page = runtime?.client?.pupPage;
  if (!page || typeof page.evaluate !== "function") return false;
  await withTypingOperationTimeout(
    page.evaluate((targetChatId, targetState) => {
      if (!window?.WWebJS?.sendChatstate) {
        throw new Error("sendChatstate_unavailable");
      }
      return window.WWebJS.sendChatstate(targetState, targetChatId);
    }, chatId, state),
    `typing_${state}_direct`,
    env,
  );
  return true;
}

function clearTypingClearRetryTimers(key) {
  for (const timer of typingClearRetryTimers.get(key) || []) clearTimeout(timer);
  typingClearRetryTimers.delete(key);
}

// A bare `r` from WhatsApp Web fails the same way on every retry, so stop
// retrying and suspend clears for the account (see whatsapp-typing-clear-backoff.js).
// Returns true when the failure was handled that way.
async function suspendTypingClearAfterFailure(accountId, chatId, error, env = process.env) {
  if (!localWhatsAppBareRRuntimeError(error)) return false;
  const suspension = suspendTypingClear(accountId, env);
  if (!typingClearSuspended(accountId)) return false;
  clearTypingClearRetryTimers(typingKey(accountId, chatId));
  if (suspension) {
    await appendEvent({
      type: "whatsapp_local_typing_clear_suspended",
      accountId,
      reason: "whatsapp_web_bare_r",
      suspendMs: suspension.durationMs,
      failures: suspension.failures,
    }, env).catch(() => {});
  }
  return true;
}

function clearAccountTypingStartPromises(accountId = "") {
  const prefix = `${String(accountId || "").trim()}:`;
  for (const key of [...typingStartPromises.keys()].filter((item) => item.startsWith(prefix))) {
    typingStartPromises.delete(key);
  }
}

function clearAccountTypingRuntimeState(accountId = "") {
  const normalized = String(accountId || "").trim();
  if (!normalized) return;
  clearAccountTypingStartPromises(normalized);
  resetTypingClearSuspension(normalized);
  for (const key of [...typingClearRetryTimers.keys()].filter((item) => item.startsWith(`${normalized}:`))) {
    clearTypingClearRetryTimers(key);
  }
  for (const session of [...typingSessions.values()].filter((item) => item.accountId === normalized)) {
    clearTypingSessionTimers(session);
    typingSessions.delete(typingKey(session.accountId, session.chatId));
  }
}

function runtimeErrorText(error) {
  return [
    error?.message,
    error?.stack,
    error?.cause?.message,
    String(error || ""),
  ].filter(Boolean).join("\n");
}

function recoverableRuntimeReasonText(error) {
  return runtimeErrorText(error).toLowerCase();
}

function localWhatsAppBareRRuntimeError(error) {
  const reason = recoverableRuntimeReasonText(error);
  const trimmed = reason.trim();
  const lines = reason.split(/\n+/g).map((line) => line.trim()).filter(Boolean);
  if (lines.some((line) => ["r", "error: r", "evaluation failed: r"].includes(line))) return true;
  return trimmed === "r" ||
    trimmed === "error: r" ||
    trimmed === "evaluation failed: r" ||
    reason.includes("evaluation failed: r") ||
    reason.includes("\nerror: r\n") ||
    reason.endsWith("\nerror: r");
}

function recoverableLocalWhatsAppChatReadRuntimeError(error) {
  return recoverableLocalWhatsAppRuntimeError(error);
}

function localWhatsAppChatOpsReadyGraceActive(state = {}, error, env = process.env, options = {}) {
  if (String(options.source || "") !== "chat_ops_probe") return false;
  if (!localWhatsAppBareRRuntimeError(error)) return false;
  if (state.ready !== true) return false;
  const graceMs = localWhatsAppChatOpsReadyGraceMs(env);
  if (graceMs <= 0) return false;
  const nowMs = Number(options.nowMs || Date.now());
  if (localWhatsAppChatOpsOutageExpired(state, env, nowMs)) return false;
  const referenceMs = Date.parse(String(state.readyAt || state.authenticatedAt || ""));
  if (!Number.isFinite(nowMs) || !Number.isFinite(referenceMs) || referenceMs <= 0) return false;
  const ageMs = nowMs - referenceMs;
  return ageMs >= 0 && ageMs <= graceMs;
}

function localWhatsAppChatOpsResetDue(state = {}, error, env = process.env, options = {}) {
  if (String(options.source || "") !== "chat_ops_probe") return false;
  if (!localWhatsAppBareRRuntimeError(error)) return false;
  if (localWhatsAppChatOpsReadyGraceActive(state, error, env, options)) return false;
  if (options.force === true && localWhatsAppChatOpsProbeReadEnabled(env, options)) return true;
  const resetAfterMs = localWhatsAppChatOpsResetAfterMs(env);
  if (!Number.isFinite(resetAfterMs)) return false;
  const nowMs = Number(options.nowMs || Date.now());
  const unavailableSinceMs = Date.parse(String(state.chatOpsUnavailableSince || ""));
  if (!Number.isFinite(nowMs) || !Number.isFinite(unavailableSinceMs) || unavailableSinceMs <= 0) return false;
  return nowMs - unavailableSinceMs >= resetAfterMs;
}

function localWhatsAppChatOpsOnlyRuntimeDegradation(state = {}) {
  const stateName = String(state?.state || "").trim();
  return Boolean(
    state?.ready === true &&
    state?.chatOpsReady === false &&
    state?.runtimeUsable === false &&
    ["ready", "chat_ops_warming"].includes(stateName) &&
    localWhatsAppBareRRuntimeError(state?.lastChatOpsError || state?.error || ""),
  );
}

async function appendLocalWhatsAppChatReadFailure(accountId = "", chatId = "", error, env = process.env, options = {}) {
  await appendEvent({
    type: "whatsapp_local_chat_read_failed",
    accountId: String(accountId || ""),
    chatId: String(chatId || ""),
    source: String(options.source || ""),
    reason: String(options.reason || "chat_read_runtime_error"),
    error: error?.message || String(error),
  }, env).catch(() => {});
}

async function handleRecoverableLocalWhatsAppRuntimeInvalidation(accountId = "", error, env = process.env, options = {}) {
  const normalized = String(accountId || "").trim();
  if (!normalized || !recoverableLocalWhatsAppRuntimeError(error)) return false;
  const message = error?.message || String(error) || "whatsapp_local_runtime_degraded";
  const current = accountStates.get(normalized) || defaultAccountState(normalized);
  const nowMs = Number(options.nowMs || Date.now());
  if (localWhatsAppChatOpsReadyGraceActive(current, error, env, options)) {
    const unavailableSince = current.chatOpsUnavailableSince || (Number.isFinite(nowMs) && nowMs > 0 ? new Date(nowMs).toISOString() : nowIso());
    setAccountState(normalized, {
      state: "ready",
      ready: true,
      authenticated: Boolean(current.authenticated),
      started: Boolean(current.started || runtimes.has(normalized)),
      qrAvailable: false,
      pairingCode: "",
      pairingCodeUpdatedAt: null,
      error: "",
      chatOpsReady: false,
      runtimeUsable: true,
      lastChatOpsProbeAt: nowIso(),
      lastChatOpsError: message,
      chatOpsUnavailableSince: unavailableSince,
      lastRecoveryReason: "chat_ops_probe_ready_grace",
    });
    await appendEvent({
      type: "whatsapp_local_chat_ops_probe_ready_grace",
      accountId: normalized,
      reason: String(options.reason || "runtime_invalidated"),
      source: String(options.source || ""),
      error: message,
      graceMs: localWhatsAppChatOpsReadyGraceMs(env),
      ageMs: nowMs - Date.parse(String(current.readyAt || current.authenticatedAt || "")),
      unavailableSince,
    }, env).catch(() => {});
    return true;
  }
  if (String(options.source || "") === "chat_ops_probe" && localWhatsAppBareRRuntimeError(error)) {
    if (localWhatsAppChatOpsResetDue(current, error, env, options)) {
      await appendEvent({
        type: "whatsapp_local_chat_ops_probe_recovery_due",
        accountId: normalized,
        reason: String(options.reason || "chat_ops_runtime_error"),
        source: String(options.source || ""),
        error: message,
        forced: options.force === true,
        unavailableSince: current.chatOpsUnavailableSince || null,
      }, env).catch(() => {});
    } else {
      const unavailableSince = current.chatOpsUnavailableSince || nowIso();
      setAccountState(normalized, {
        state: "ready",
        ready: true,
        authenticated: Boolean(current.authenticated),
        started: Boolean(current.started || runtimes.has(normalized)),
        qrAvailable: false,
        pairingCode: "",
        pairingCodeUpdatedAt: null,
        error: "",
        chatOpsReady: false,
        runtimeUsable: true,
        lastChatOpsProbeAt: nowIso(),
        lastChatOpsError: message,
        chatOpsUnavailableSince: unavailableSince,
        lastRecoveryReason: "chat_ops_probe_unavailable",
        lastRecoveryAt: nowIso(),
      });
      await appendEvent({
        type: "whatsapp_local_chat_ops_probe_unavailable",
        accountId: normalized,
        reason: String(options.reason || "chat_ops_runtime_error"),
        source: String(options.source || ""),
        error: message,
        unavailableSince,
      }, env).catch(() => {});
      return true;
    }
  }
  // Persistent chat-ops bare-r failures fall through to the normal runtime
  // recovery path below.
  const source = String(options.source || "");
  if (source.startsWith("typing_") && options.allowBrowserStoreFallback !== false && localWhatsAppBareRRuntimeError(error)) {
    const runtime = runtimes.get(normalized);
    const browserStore = runtime?.client ? await probeLocalWhatsAppBrowserStore(runtime.client, env) : null;
    if (browserStore?.ok) {
      markLocalWhatsAppAccountReady(normalized, runtime.client, {
        lastRecoveryReason: "browser_store_typing_runtime_fallback",
        lastRecoveryAt: nowIso(),
      });
      await appendEvent({
        type: "whatsapp_local_typing_runtime_browser_store_ready",
        accountId: normalized,
        source,
        reason: String(options.reason || "typing_runtime_error"),
        error: message,
        chatCount: browserStore.chatCount ?? null,
        appState: String(browserStore.appState || ""),
      }, env).catch(() => {});
      return true;
    }
  }
  // Read-only recovery can tolerate whatsapp-web.js' transient bare `r`
  // evaluation failure. A detached frame or closed browser runtime cannot
  // recover without replacing the client, so let those errors fall through
  // to the normal runtime recovery path.
  const deferUnreadRecovery = source === "unread_recovery" && localWhatsAppBareRRuntimeError(error);
  if (source.startsWith("typing_") || deferUnreadRecovery) {
    await appendEvent({
      type: source === "unread_recovery"
        ? "whatsapp_local_unread_runtime_recovery_deferred"
        : "whatsapp_local_typing_runtime_recovery_deferred",
      accountId: normalized,
      source,
      reason: String(options.reason || (source === "unread_recovery" ? "unread_recovery_runtime_error" : "typing_runtime_error")),
      error: message,
    }, env).catch(() => {});
    return false;
  }
  clearAccountTypingRuntimeState(normalized);
  setAccountState(normalized, {
    state: "degraded",
    ready: false,
    authenticated: Boolean(current.authenticated),
    started: Boolean(current.started || runtimes.has(normalized)),
    qrAvailable: false,
    pairingCode: "",
    pairingCodeUpdatedAt: null,
    error: message,
    chatOpsReady: false,
    runtimeUsable: false,
    lastChatOpsProbeAt: nowIso(),
    lastChatOpsError: message,
    chatOpsUnavailableSince: current.chatOpsUnavailableSince || nowIso(),
    lastRecoveryReason: String(options.reason || "runtime_invalidated"),
    lastRecoveryAt: nowIso(),
  });
  await appendEvent({
    type: "whatsapp_local_runtime_degraded",
    accountId: normalized,
    source: String(options.source || ""),
    reason: String(options.reason || "runtime_invalidated"),
    error: message,
  }, env).catch(() => {});

  if (localWhatsAppRuntimeRecoveryInFlight.has(normalized)) {
    scheduleLocalWhatsAppRuntimeRecovery(normalized, error, env, {
      source: String(options.source || "runtime_invalidated"),
      delayMs: localWhatsAppRecoveryDelayMs(env),
    });
    return true;
  }
  const cooldownMs = localWhatsAppRecoveryCooldownMs(env);
  const lastAttemptMs = Number(localWhatsAppRecoveryAttempts.get(normalized) || 0);
  if (!options.force && lastAttemptMs && nowMs - lastAttemptMs < cooldownMs) {
    const remainingMs = Math.max(0, cooldownMs - (nowMs - lastAttemptMs));
    await appendEvent({
      type: "whatsapp_local_runtime_recovery_skipped",
      accountId: normalized,
      reason: "cooldown",
      cooldownMs,
      source: String(options.source || ""),
    }, env).catch(() => {});
    scheduleLocalWhatsAppRuntimeRecovery(normalized, error, env, {
      source: String(options.source || "runtime_invalidated"),
      delayMs: remainingMs + localWhatsAppRecoveryDelayMs(env),
    });
    return true;
  }
  localWhatsAppRecoveryAttempts.set(normalized, nowMs);
  const hooks = runtimeRecoveryHooksForTest || {};
  const restartAccount = options.restartAccount || hooks.restartAccount || restartRecoverableLocalWhatsAppAccount;
  const startAccount = options.startAccount || hooks.startAccount || startLocalWhatsAppAccount;
  const recovery = (async () => {
    await appendEvent({
      type: "whatsapp_local_runtime_recovery_start",
      accountId: normalized,
      reason: String(options.reason || "runtime_invalidated"),
      source: String(options.source || ""),
      error: message,
    }, env).catch(() => {});
    await restartAccount(normalized, env, { reason: String(options.reason || "runtime_invalidated") });
    const account = await startAccount(normalized, env, { showNotification: false });
    await appendEvent({
      type: "whatsapp_local_runtime_recovery_started",
      accountId: normalized,
      state: account?.state || "",
      ready: account?.ready === true,
    }, env).catch(() => {});
  })().catch(async (recoveryError) => {
    await appendEvent({
      type: "whatsapp_local_runtime_recovery_failed",
      accountId: normalized,
      error: recoveryError?.message || String(recoveryError),
    }, env).catch(() => {});
    scheduleLocalWhatsAppRuntimeRecovery(normalized, recoveryError, env, {
      source: String(options.source || "runtime_invalidated"),
      delayMs: localWhatsAppRecoveryCooldownMs(env) + localWhatsAppRecoveryDelayMs(env),
    });
  }).finally(() => {
    if (localWhatsAppRuntimeRecoveryInFlight.get(normalized) === recovery) {
      localWhatsAppRuntimeRecoveryInFlight.delete(normalized);
    }
  });
  localWhatsAppRuntimeRecoveryInFlight.set(normalized, recovery);
  await recovery;
  return true;
}

function armTypingSessionTtl(session, key, env = process.env) {
  if (!session) return;
  if (session.ttlTimer) clearTimeout(session.ttlTimer);
  session.lastDesiredAt = Date.now();
  const ttlMs = typingMaxTtlMs(env);
  const expire = () => {
    const current = typingSessions.get(key);
    if (!current || current !== session) return;
    const ageMs = Date.now() - Number(current.lastDesiredAt || current.startedAt || 0);
    if (ageMs < ttlMs) {
      const timer = setTimeout(expire, Math.max(1, ttlMs - ageMs));
      if (typeof timer.unref === "function") timer.unref();
      current.ttlTimer = timer;
      return;
    }
    stopLocalWhatsAppTyping({ accountId: current.accountId, chatId: current.chatId, env })
      .then(() => appendEvent({ type: "whatsapp_local_typing_ttl_expired", accountId: current.accountId, chatId: current.chatId, ttlMs }, env).catch(() => {}))
      .catch((error) => appendEvent({ type: "whatsapp_local_typing_ttl_expire_failed", accountId: current.accountId, chatId: current.chatId, ttlMs, error: error.message || String(error) }, env).catch(() => {}));
  };
  const timer = setTimeout(expire, ttlMs);
  if (typeof timer.unref === "function") timer.unref();
  session.ttlTimer = timer;
}

async function refreshTypingSession(session, key, runtime, env = process.env) {
  if (!session || typingSessions.get(key) !== session) {
    clearTypingSessionTimers(session);
    return;
  }
  if (session.refreshInFlight) return;
  session.refreshInFlight = true;
  try {
    await sendChatTypingState(runtime, session.chatId, true, env);
    session.refreshFailureCount = 0;
    session.lastSyncedAt = Date.now();
  } catch (error) {
    if (await handleRecoverableLocalWhatsAppRuntimeInvalidation(session.accountId, error, env, {
      source: "typing_refresh",
      reason: "typing_refresh_runtime_error",
    })) return;
    session.refreshFailureCount = Number(session.refreshFailureCount || 0) + 1;
    await appendEvent({
      type: "whatsapp_local_typing_refresh_failed",
      accountId: session.accountId,
      chatId: session.chatId,
      error: error.message || String(error),
      failureCount: session.refreshFailureCount,
    }, env).catch(() => {});
    if (session.refreshFailureCount >= typingRefreshFailureLimit(env) && typingSessions.get(key) === session) {
      await appendEvent({
        type: "whatsapp_local_typing_refresh_exhausted",
        accountId: session.accountId,
        chatId: session.chatId,
        failureCount: session.refreshFailureCount,
      }, env).catch(() => {});
      await stopLocalWhatsAppTyping({ accountId: session.accountId, chatId: session.chatId, env }).catch(() => {});
    }
  } finally {
    session.refreshInFlight = false;
  }
}

async function sendChatTypingState(runtime, chatId, active, env = process.env) {
  if (!active) {
    // Clearing a typing indicator is best effort. Unlike starting typing, it
    // must not use a direct page evaluation: a stale WhatsApp Web frame can
    // make that fallback race an outbound send and tear down the usable page.
    await clearLocalWhatsAppChatTypingState(runtime, chatId, env, { allowDirectFallback: false });
    return;
  }
  let chatApiError = "";
  let directError = "";
  try {
    const chat = await withTypingOperationTimeout(runtime.client.getChatById(chatId), "typing_get_chat", env);
    await runtime.client.sendPresenceAvailable?.().catch(() => {});
    await withTypingOperationTimeout(chat.sendStateTyping(), "typing_send_state", env);
    return;
  } catch (error) {
    chatApiError = error?.message || String(error);
  }
  try {
    if (await directChatstate(runtime, chatId, "typing", env)) return;
  } catch (error) {
    directError = error?.message || String(error);
  }
  const error = new Error(directError || chatApiError || "typing_start_failed");
  error.chatApiError = chatApiError;
  error.directError = directError;
  throw error;
}

export async function clearLocalWhatsAppChatTypingState(runtime, chatId, env = process.env, { allowDirectFallback = true } = {}) {
  const id = String(chatId || "").trim();
  if (!runtime?.client || !id) return { ok: false, chatApiOk: false, directOk: false, reason: !id ? "missing_chat_id" : "missing_client" };
  let chatApiOk = false;
  let directOk = false;
  let chatApiError = "";
  let directError = "";
  try {
    const chat = await withTypingOperationTimeout(runtime.client.getChatById(id), "typing_get_chat", env);
    if (typeof chat?.clearState === "function") {
      await withTypingOperationTimeout(chat.clearState(), "typing_clear_state", env);
      chatApiOk = true;
    }
  } catch (error) {
    chatApiError = error?.message || String(error);
  }
  if (allowDirectFallback) {
    try {
      directOk = await directChatstate(runtime, id, "stop", env);
    } catch (error) {
      directError = error?.message || String(error);
    }
  }
  if (!chatApiOk && !directOk) {
    const error = new Error(directError || chatApiError || "typing_clear_failed");
    error.chatApiError = chatApiError;
    error.directError = directError;
    throw error;
  }
  return { ok: true, chatApiOk, directOk };
}

function scheduleTypingClearRetries({ accountId = "", chatId = "", env = process.env } = {}) {
  const selectedAccountId = String(accountId || "").trim();
  const id = String(chatId || "").trim();
  if (!selectedAccountId || !id) return;
  const account = accountStates.get(selectedAccountId);
  if (account?.chatOpsReady === false || account?.runtimeUsable === false) return;
  const key = typingKey(selectedAccountId, id);
  const delays = localWhatsAppTypingClearRetryDelaysMs(env);
  clearTypingClearRetryTimers(key);
  if (!delays.length) return;
  const timers = delays.map((delayMs) => {
    const timer = setTimeout(() => {
      const remaining = (typingClearRetryTimers.get(key) || []).filter((item) => item !== timer);
      if (remaining.length) typingClearRetryTimers.set(key, remaining);
      else typingClearRetryTimers.delete(key);
      if (typingSessions.has(key) || typingClearSuspended(selectedAccountId)) return;
      const runtime = runtimes.get(selectedAccountId);
      const state = accountStates.get(selectedAccountId);
      if (!runtime?.client || !state?.ready || state?.chatOpsReady === false || state?.runtimeUsable === false) return;
      sendChatTypingState(runtime, id, false, env)
        .then(() => {
          clearTypingClearRetryTimers(key);
          resetTypingClearSuspension(selectedAccountId);
          return appendEvent({ type: "whatsapp_local_typing_clear_retry", accountId: selectedAccountId, chatId: id, delayMs }, env).catch(() => {});
        })
        .catch(async (error) => {
          if (typingClearSuspended(selectedAccountId)) return;
          await suspendTypingClearAfterFailure(selectedAccountId, id, error, env);
          appendEvent({ type: "whatsapp_local_typing_clear_retry_failed", accountId: selectedAccountId, chatId: id, delayMs, error: error.message || String(error) }, env).catch(() => {});
          await handleRecoverableLocalWhatsAppRuntimeInvalidation(selectedAccountId, error, env, {
            source: "typing_clear_retry",
            reason: "typing_clear_runtime_error",
            allowBrowserStoreFallback: false,
          });
        });
    }, delayMs);
    if (typeof timer.unref === "function") timer.unref();
    return timer;
  });
  typingClearRetryTimers.set(key, timers);
}

export async function startLocalWhatsAppTyping({ chatId = "", accountId = "", env = process.env } = {}) {
  const selectedAccountId = accountId
    ? normalizeAccountId(accountId, env)
    : localWhatsAppAccountIdsForEnv(env).find((id) => accountStates.get(id)?.ready);
  const id = String(chatId || "").trim();
  const runtime = selectedAccountId ? runtimes.get(selectedAccountId) : null;
  const state = selectedAccountId ? accountStates.get(selectedAccountId) : null;
  if (!id || !runtime?.client || !state?.ready || state?.chatOpsReady === false || state?.runtimeUsable === false) return { ok: false, reason: !id ? "missing_chat_id" : "whatsapp_local_bridge_not_ready" };
  const key = typingKey(selectedAccountId, id);
  const inFlight = typingStartPromises.get(key);
  if (inFlight) {
    const result = await inFlight;
    return { ...result, reused: true };
  }
  if (typingSessions.has(key)) {
    armTypingSessionTtl(typingSessions.get(key), key, env);
    return { ok: true, active: true, reused: true, accountId: selectedAccountId, chatId: id };
  }
  const startPromise = (async () => {
    clearTypingClearRetryTimers(key);
    const session = {
      accountId: selectedAccountId,
      chatId: id,
      interval: null,
      startedAt: Date.now(),
      lastSyncedAt: Date.now(),
      lastDesiredAt: Date.now(),
      ttlTimer: null,
      generation: ++typingSessionGeneration,
      refreshFailureCount: 0,
      refreshInFlight: false,
      closed: false,
    };
    typingSessions.set(key, session);
    try {
      await sendChatTypingState(runtime, id, true, env);
    } catch (error) {
      if (typingSessions.get(key) === session) typingSessions.delete(key);
      clearTypingSessionTimers(session);
      await handleRecoverableLocalWhatsAppRuntimeInvalidation(selectedAccountId, error, env, {
        source: "typing_start",
        reason: "typing_start_runtime_error",
      });
      throw error;
    }
    const currentSession = typingSessions.get(key);
    if (currentSession !== session) {
      clearTypingSessionTimers(session);
      if (!currentSession) {
        await sendChatTypingState(runtime, id, false, env).catch(async (error) => {
          appendEvent({ type: "whatsapp_local_typing_clear_failed", accountId: selectedAccountId, chatId: id, error: error.message || String(error) }, env).catch(() => {});
          await handleRecoverableLocalWhatsAppRuntimeInvalidation(selectedAccountId, error, env, {
            source: "typing_start_cancel_clear",
            reason: "typing_clear_runtime_error",
            allowBrowserStoreFallback: false,
          });
        });
      }
      return { ok: true, active: false, cancelled: true, reused: false, accountId: selectedAccountId, chatId: id };
    }
    const interval = setInterval(() => {
      void refreshTypingSession(session, key, runtime, env);
    }, typingRefreshMs(env));
    if (typeof interval.unref === "function") interval.unref();
    session.interval = interval;
    session.lastSyncedAt = Date.now();
    armTypingSessionTtl(session, key, env);
    await appendEvent({ type: "whatsapp_local_typing_started", accountId: selectedAccountId, chatId: id, generation: session.generation }, env).catch(() => {});
    return { ok: true, active: true, reused: false, accountId: selectedAccountId, chatId: id };
  })();
  typingStartPromises.set(key, startPromise);
  try {
    return await startPromise;
  } finally {
    if (typingStartPromises.get(key) === startPromise) typingStartPromises.delete(key);
  }
}

export async function stopLocalWhatsAppTyping({ chatId = "", accountId = "", env = process.env } = {}) {
  const selectedAccountId = accountId
    ? normalizeAccountId(accountId, env)
    : localWhatsAppAccountIdsForEnv(env).find((id) => accountStates.get(id)?.ready);
  const id = String(chatId || "").trim();
  if (!selectedAccountId || !id) return { ok: false, reason: "missing_target" };
  const key = typingKey(selectedAccountId, id);
  const session = typingSessions.get(key);
  if (!session) {
    clearTypingClearRetryTimers(key);
    return { ok: true, active: false, skipped: "not_typing", accountId: selectedAccountId, chatId: id };
  }
  clearTypingSessionTimers(session);
  typingSessions.delete(key);
  const runtime = runtimes.get(selectedAccountId);
  const state = accountStates.get(selectedAccountId);
  const clearSuspended = typingClearSuspended(selectedAccountId);
  if (clearSuspended) clearTypingClearRetryTimers(key);
  if (!clearSuspended && runtime?.client && state?.ready && state?.chatOpsReady !== false && state?.runtimeUsable !== false) {
    let recoverableClearFailure = false;
    await sendChatTypingState(runtime, id, false, env).then(() => {
      resetTypingClearSuspension(selectedAccountId);
    }, async (error) => {
      if (await suspendTypingClearAfterFailure(selectedAccountId, id, error, env)) recoverableClearFailure = true;
      appendEvent({ type: "whatsapp_local_typing_clear_failed", accountId: selectedAccountId, chatId: id, error: error.message || String(error) }, env).catch(() => {});
      if (await handleRecoverableLocalWhatsAppRuntimeInvalidation(selectedAccountId, error, env, {
        source: "typing_clear",
        reason: "typing_clear_runtime_error",
        allowBrowserStoreFallback: false,
      })) recoverableClearFailure = true;
    });
    if (!recoverableClearFailure) scheduleTypingClearRetries({ accountId: selectedAccountId, chatId: id, env });
  }
  if (session) await appendEvent({ type: "whatsapp_local_typing_stopped", accountId: selectedAccountId, chatId: id, ...(clearSuspended ? { clearSkipped: "suspended" } : {}) }, env).catch(() => {});
  return { ok: true, active: false, accountId: selectedAccountId, chatId: id };
}

export async function syncLocalWhatsAppTypingTargets(targets = [], env = process.env) {
  const active = new Set();
  const started = [];
  const kept = [];
  const stopped = [];
  const now = Date.now();
  const stopGraceMs = typingStopGraceMs(env);
  for (const target of targets) {
    const chatId = String(target?.chatId || "").trim();
    if (!chatId) continue;
    let selectedAccountId = "";
    if (target?.accountId) {
      try {
        selectedAccountId = normalizeAccountId(target.accountId, env);
      } catch {
        selectedAccountId = "";
      }
    }
    selectedAccountId ||= localWhatsAppAccountIdsForEnv(env).find((id) => accountStates.get(id)?.ready) || "";
    if (!selectedAccountId) continue;
    const result = await startLocalWhatsAppTyping({ accountId: selectedAccountId, chatId, env }).catch((error) => ({ ok: false, error: error.message || String(error) }));
    if (!result?.ok) continue;
    active.add(typingKey(result.accountId || selectedAccountId, chatId));
    if (result?.ok && !result.reused) started.push(result);
  }
  for (const session of [...typingSessions.values()]) {
    if (active.has(typingKey(session.accountId, session.chatId))) continue;
    const ageMs = now - Number(session.lastDesiredAt || session.startedAt || now);
    if (stopGraceMs > 0 && ageMs < stopGraceMs) {
      const key = typingKey(session.accountId, session.chatId);
      active.add(key);
      kept.push({ ok: true, active: true, accountId: session.accountId, chatId: session.chatId, graceMs: stopGraceMs, ageMs });
      continue;
    }
    const result = await stopLocalWhatsAppTyping({ accountId: session.accountId, chatId: session.chatId, env });
    if (result?.ok) stopped.push(result);
  }
  return { ok: true, active: active.size, started, kept, stopped };
}

export function setLocalWhatsAppRuntimeForTest(accountId = "", runtime = {}, statePatch = {}, env = process.env) {
  const normalized = normalizeAccountId(accountId, env);
  const runtimeWithGeneration = { ...runtime, generation: Number(runtime.generation || 0) || ++localWhatsAppRuntimeGeneration };
  runtimes.set(normalized, runtimeWithGeneration);
  setAccountState(normalized, {
    state: "ready",
    ready: true,
    authenticated: true,
    started: true,
    qrAvailable: false,
    error: "",
    chatOpsReady: true,
    runtimeUsable: true,
    lastChatOpsProbeAt: nowIso(),
    lastChatOpsError: "",
    ...runtimeAccountIdentity(runtimeWithGeneration),
    ...statePatch,
  });
  return normalized;
}

export async function resetLocalWhatsAppBridgeForTest(env = process.env) {
  await stopLocalWhatsAppBridge(env).catch(() => {});
  accountStates.clear();
  outboundMessageIds.clear();
  outboundMessageTextKeys.clear();
  outboundAttachmentKeys.clear();
  resetPendingOutboundAttachmentEchoes();
  inboundFailureNoticeKeys.clear();
  inboundForwardLedgerKeys.clear();
  typingStartPromises.clear();
  typingClearRetryTimers.clear();
  resetTypingClearSuspension();
  localWhatsAppRuntimeRecoveryInFlight.clear();
  localWhatsAppUnreadRecoveryCursorByAccount.clear();
  for (const key of [...localWhatsAppScheduledRecoveryTimers.keys()]) clearScheduledLocalWhatsAppRecovery(key);
  localWhatsAppRecoveryAttempts.clear();
  localWhatsAppStartPromises.clear();
  localWhatsAppPairingRequiredNotificationAttempts.clear();
  // Repair QR email cooldown is file-based; reset is per-test ORKESTR_HOME, no in-memory clear needed.
  runtimeRecoveryHooksForTest = null;
  localWhatsAppRuntimeGeneration = 0;
  resetHistoryReadHealthForTest();
}

export function setLocalWhatsAppRuntimeRecoveryHooksForTest(hooks = null) {
  runtimeRecoveryHooksForTest = hooks && typeof hooks === "object" ? hooks : null;
}

function authReadyTimeoutMs(env = process.env, options = {}) {
  const parsed = Number(options.authReadyTimeoutMs || env.WA_AUTH_READY_TIMEOUT_MS || env.WHATSAPP_AUTH_READY_TIMEOUT_MS || 180_000);
  return Number.isFinite(parsed) ? Math.max(30_000, parsed) : 180_000;
}

function startupTimeoutMs(env = process.env, options = {}) {
  const parsed = Number(options.startupTimeoutMs || env.WA_STARTUP_TIMEOUT_MS || env.WHATSAPP_STARTUP_TIMEOUT_MS || 90_000);
  return Number.isFinite(parsed) ? Math.max(100, parsed) : 90_000;
}

function puppeteerProtocolTimeoutMs(env = process.env) {
  const parsed = Number(env.WA_PUPPETEER_PROTOCOL_TIMEOUT_MS || env.WHATSAPP_PUPPETEER_PROTOCOL_TIMEOUT_MS || 300_000);
  return Number.isFinite(parsed) ? Math.max(30_000, parsed) : 300_000;
}

export function localWhatsAppReadyFallbackEligible(state = {}) {
  if (state.ready || !state.authenticated) return false;
  const percent = Number(state.loadingPercent ?? 0);
  if (percent >= 100) return true;
  const message = String(state.loadingMessage || "").trim().toLowerCase();
  return percent >= 99 && message === "whatsapp";
}

export function localWhatsAppConnectedPageReadyFallbackEligible(state = {}, page = {}) {
  if (state.ready) return false;
  const hasSynced = page.hasSynced === true || page.hasSynced === "function";
  if (!hasSynced) return false;
  const appState = String(page.appState || page.waState || "").trim().toUpperCase();
  return appState === "CONNECTED";
}

function connectedPageReadyFallbackDelayMs(env = process.env) {
  const parsed = Number(env.ORKESTR_WHATSAPP_CONNECTED_READY_FALLBACK_MS || env.WHATSAPP_CONNECTED_READY_FALLBACK_MS || 15_000);
  return Number.isFinite(parsed) ? Math.max(1000, parsed) : 15_000;
}

function connectedPageReadyFallbackAttempts(env = process.env) {
  const parsed = Number(env.ORKESTR_WHATSAPP_CONNECTED_READY_FALLBACK_ATTEMPTS || env.WHATSAPP_CONNECTED_READY_FALLBACK_ATTEMPTS || 8);
  return Number.isFinite(parsed) ? Math.max(0, Math.min(24, Math.floor(parsed))) : 8;
}

function safeFilePart(value = "", fallback = "attachment") {
  const cleaned = String(value || "")
    .trim()
    .replace(/[/\\]+/g, "-")
    .replace(/[^a-zA-Z0-9._-]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 96);
  return cleaned || fallback;
}

function extensionForMime(mimetype = "") {
  const normalized = String(mimetype || "").toLowerCase();
  if (normalized.includes("jpeg") || normalized.includes("jpg")) return ".jpg";
  if (normalized.includes("png")) return ".png";
  if (normalized.includes("webp")) return ".webp";
  if (normalized.includes("gif")) return ".gif";
  if (normalized.includes("pdf")) return ".pdf";
  if (normalized.includes("ogg")) return ".ogg";
  if (normalized.includes("mpeg") || normalized.includes("mp3")) return ".mp3";
  if (normalized.includes("mp4")) return ".mp4";
  if (normalized.includes("csv")) return ".csv";
  if (normalized.includes("json")) return ".json";
  if (normalized.includes("plain")) return ".txt";
  return ".bin";
}

function inboundMediaDownloadAttempts(env = process.env) {
  const raw = env.ORKESTR_WHATSAPP_INBOUND_MEDIA_DOWNLOAD_ATTEMPTS ?? env.WHATSAPP_INBOUND_MEDIA_DOWNLOAD_ATTEMPTS;
  const parsed = raw === undefined ? 4 : Number(raw);
  return Number.isFinite(parsed) ? Math.max(1, Math.min(8, Math.floor(parsed))) : 4;
}

function inboundMediaDownloadRetryMs(env = process.env) {
  const raw = env.ORKESTR_WHATSAPP_INBOUND_MEDIA_DOWNLOAD_RETRY_MS ?? env.WHATSAPP_INBOUND_MEDIA_DOWNLOAD_RETRY_MS;
  const parsed = raw === undefined ? 1_000 : Number(raw);
  return Number.isFinite(parsed) ? Math.max(0, Math.min(10_000, Math.floor(parsed))) : 1_000;
}

function inboundMediaDownloadTimeoutMs(env = process.env) {
  const raw = env.ORKESTR_WHATSAPP_INBOUND_MEDIA_DOWNLOAD_TIMEOUT_MS ?? env.WHATSAPP_INBOUND_MEDIA_DOWNLOAD_TIMEOUT_MS;
  const parsed = raw === undefined ? 30_000 : Number(raw);
  return Number.isFinite(parsed) ? Math.max(100, Math.min(120_000, Math.floor(parsed))) : 30_000;
}

function withInboundMediaDownloadTimeout(promise, env = process.env) {
  const timeoutMs = inboundMediaDownloadTimeoutMs(env);
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      const error = new Error("whatsapp_inbound_media_download_timeout");
      error.statusCode = 504;
      reject(error);
    }, timeoutMs);
    Promise.resolve(promise)
      .then(resolve, reject)
      .finally(() => clearTimeout(timer));
  });
}

async function refreshedInboundMediaMessage(message, client = null) {
  const eventId = serializedMessageId(message);
  if (!eventId || typeof client?.getMessageById !== "function") return message;
  const refreshed = await client.getMessageById(eventId).catch(() => null);
  return refreshed?.hasMedia && typeof refreshed.downloadMedia === "function" ? refreshed : message;
}

async function downloadInboundMediaFromBrowserBlob(message, client = null, env = process.env, diagnostics = null) {
  return browserBlobInboundMedia({
    client,
    eventId: serializedMessageId(message),
    withTimeout: (promise) => withInboundMediaDownloadTimeout(promise, env),
    onMedia: (media) => diagnostics?.noteBrowserMedia(media),
  });
}

async function downloadInboundMediaFromBrowserStore(message, client = null, env = process.env, diagnostics = null) {
  return browserStoreInboundMedia({
    client,
    eventId: serializedMessageId(message),
    chatId: localWhatsAppMessageRouteFields(message).chatId,
    withTimeout: (promise) => withInboundMediaDownloadTimeout(promise, env),
    onMedia: (media) => diagnostics?.noteBrowserMedia(media),
  });
}

async function requestLocalWhatsAppInboundMediaReupload(client, eventId = "", env = process.env) {
  return requestInboundMediaReupload({
    client,
    eventId,
    withTimeout: (promise) => withInboundMediaDownloadTimeout(promise, env),
  });
}

async function downloadInboundMedia(accountId, message, env = process.env, { client = null } = {}) {
  const attempts = inboundMediaDownloadAttempts(env);
  const retryMs = inboundMediaDownloadRetryMs(env);
  const eventId = serializedMessageId(message);
  let candidate = message;
  let lastError = null;
  const diagnostics = createInboundMediaDiagnostics(message);
  for (let attempt = 1; attempt <= attempts; attempt += 1) {
    try {
      let media = null;
      let primaryError = null;
      if (typeof candidate?.downloadMedia === "function") {
        try {
          media = await withInboundMediaDownloadTimeout(candidate.downloadMedia(), env);
        } catch (error) {
          primaryError = error;
          diagnostics.record(attempt, "primary", error);
        }
      }
      const hasDownloadedMedia = Array.isArray(media)
        ? media.some((item) => item?.data)
        : Boolean(media?.data);
      if (!hasDownloadedMedia) {
        let blobError = null;
        try {
          media = await downloadInboundMediaFromBrowserBlob(candidate || message, client, env, diagnostics);
          if (media?.data) {
            await appendEvent({
              type: "whatsapp_local_inbound_media_download_browser_blob_recovered",
              accountId,
              eventId,
              attempt,
              primaryError: primaryError?.message || "",
            }, env).catch(() => {});
          }
        } catch (fallbackError) {
          blobError = fallbackError;
          diagnostics.record(attempt, "browser_blob", fallbackError);
        }
        const hasBrowserBlobMedia = Array.isArray(media)
          ? media.some((item) => item?.data)
          : Boolean(media?.data);
        if (!hasBrowserBlobMedia) {
          try {
            media = await downloadInboundMediaFromBrowserStore(candidate || message, client, env, diagnostics);
            if (media?.data) {
              await appendEvent({
                type: "whatsapp_local_inbound_media_download_browser_store_recovered",
                accountId,
                eventId,
                attempt,
                primaryError: primaryError?.message || blobError?.message || "",
              }, env).catch(() => {});
            }
          } catch (fallbackError) {
            diagnostics.record(attempt, "browser_store", fallbackError);
            if (!primaryError) primaryError = blobError || fallbackError;
          }
        }
      }
      const hasRecoveredMedia = Array.isArray(media)
        ? media.some((item) => item?.data)
        : Boolean(media?.data);
      if (primaryError && !hasRecoveredMedia) throw primaryError;
      if (!hasRecoveredMedia) throw new Error("whatsapp_inbound_media_not_ready");
      if (attempt > 1) {
        await appendEvent({
          type: "whatsapp_local_inbound_media_download_recovered",
          accountId,
          eventId,
          attempt,
        }, env).catch(() => {});
      }
      return media;
    } catch (error) {
      lastError = error;
      if (attempt >= attempts) break;
      await appendEvent({
        type: "whatsapp_local_inbound_media_download_retry",
        accountId,
        eventId,
        attempt,
        error: error?.message || String(error),
        errorDetail: diagnostics.summary(error).error,
      }, env).catch(() => {});
      if (retryMs > 0) await wait(retryMs);
      candidate = await refreshedInboundMediaMessage(message, client);
    }
  }
  const failure = diagnostics.summary(lastError);
  await appendEvent({
    type: "whatsapp_local_inbound_media_download_failed",
    accountId,
    eventId,
    attempts,
    error: lastError?.message || String(lastError || "whatsapp_inbound_media_not_ready"),
    errorDetail: failure.error,
    attemptErrors: failure.attemptErrors,
    media: failure.media,
    browserMedia: failure.browserMedia,
  }, env).catch(() => {});
  const error = new Error("whatsapp_inbound_media_download_failed");
  error.statusCode = 503;
  error.retryable = true;
  error.cause = lastError;
  error.diagnostics = failure;
  throw error;
}

async function saveInboundMedia(accountId, message, env = process.env, options = {}) {
  if (!message?.hasMedia) return [];
  const media = await downloadInboundMedia(accountId, message, env, options);
  const mediaItems = (Array.isArray(media) ? media : [media]).filter((item) => item?.data);
  if (!mediaItems.length) return [];
  const date = new Date().toISOString().slice(0, 10);
  const outDir = path.join(inboundMediaRoot(env), date);
  await fs.mkdir(outDir, { recursive: true });
  const eventId = safeFilePart(serializedMessageId(message) || `${accountId}-${Date.now()}`, "message");
  const attachments = [];
  for (const [index, item] of mediaItems.entries()) {
    const originalName = safeFilePart(item.filename || (mediaItems.length === 1 ? message._data?.filename : "") || "", "");
    const ext = path.extname(originalName) || extensionForMime(item.mimetype);
    const baseName = originalName
      ? `${eventId}-${originalName}`
      : `${eventId}-attachment${index + 1}${ext}`;
    const filePath = path.join(outDir, baseName);
    const body = Buffer.from(item.data, "base64");
    await fs.writeFile(filePath, body);
    attachments.push({
      path: filePath,
      filename: originalName || path.basename(filePath),
      mimetype: item.mimetype || "",
      kind: message.type || "",
      size: body.length,
    });
  }
  return attachments;
}

function attachmentSummaryText(attachments = []) {
  if (!attachments.length) return "";
  return [
    "WhatsApp attachment received.",
    ...attachments.map((attachment, index) => [
      `Attachment ${index + 1}: ${attachment.path}`,
      attachment.filename ? `filename: ${attachment.filename}` : "",
      attachment.mimetype ? `mimetype: ${attachment.mimetype}` : "",
    ].filter(Boolean).join("\n")),
  ].join("\n\n");
}

async function recordLocalTransformedMediaEchoDecision({ accountId = "", chatId = "", eventId = "", result = {}, terminal = false, env = process.env } = {}) {
  if (!result?.matched?.length) return;
  const routerTraceId = routerTraceIdFor({
    connector: "whatsapp",
    accountId,
    chatId,
    eventId: eventId || "missing_event_id",
    fallbackId: `${accountId}:${chatId}:transformed_media_echo`,
  });
  const turnId = turnIdFor({ routerTraceId });
  await recordRouterTraceEvent({
    routerTraceId,
    turnId,
    connector: "whatsapp",
    accountId,
    chatId,
    sourceEventId: eventId,
    phase: terminal ? "skipped" : (result.action === "shadow" ? "shadow" : "filtered"),
    reason: "outbound_echo_attachment_transformed",
    terminal,
  }, env).catch(() => {});
  await appendEvent({
    type: "whatsapp_outbound_echo_attachment_transformed",
    eventId,
    routerTraceId,
    chatId,
    accountId,
    source: "local_bridge",
    mode: result.mode || "",
    decision: terminal ? "suppress" : result.action || "",
    matchedAttachmentCount: result.matched.length,
    retainedAttachmentCount: Array.isArray(result.attachments) ? result.attachments.length : 0,
  }, env).catch(() => {});
}

async function recordLocalTransformedMediaEchoCycleSignal({ accountId = "", chatId = "", eventId = "", result = {}, env = process.env } = {}) {
  if (result?.cycleSignal?.suspected !== true) return;
  const signal = result.cycleSignal;
  const routerTraceId = routerTraceIdFor({
    connector: "whatsapp",
    accountId,
    chatId,
    eventId: eventId || "missing_event_id",
    fallbackId: `${accountId}:${chatId}:transformed_media_echo_cycle`,
  });
  const turnId = turnIdFor({ routerTraceId });
  await recordRouterTraceEvent({
    routerTraceId,
    turnId,
    connector: "whatsapp",
    accountId,
    chatId,
    sourceEventId: eventId,
    phase: "warning",
    reason: "outbound_media_inbound_assistant_cycle_suspected",
  }, env).catch(() => {});
  await appendEvent({
    type: "whatsapp_outbound_echo_attachment_transformed_cycle_suspected",
    eventId,
    routerTraceId,
    source: "local_bridge",
    mode: signal.mode || result.mode || "",
    decision: result.action || "",
    reason: signal.reason || "",
    mediaKind: signal.mediaKind || "image",
    matchedAttachmentBucket: signal.matchedAttachmentBucket || "",
    retainedAttachmentBucket: signal.retainedAttachmentBucket || "",
    candidateRecordBucket: signal.candidateRecordBucket || "",
  }, env).catch(() => {});
  await recordWatcherAlert({
    severity: "warning",
    source: "connectors.whatsapp.media_echo",
    code: "outbound_media_inbound_assistant_cycle_suspected",
    message: "Potential WhatsApp outbound media echo is being routed back to the assistant.",
    details: {
      connector: "whatsapp",
      source: "local_bridge",
      mode: signal.mode || result.mode || "",
      decision: result.action || "",
      reason: signal.reason || "",
      mediaKind: signal.mediaKind || "image",
      matchedAttachmentBucket: signal.matchedAttachmentBucket || "",
      retainedAttachmentBucket: signal.retainedAttachmentBucket || "",
      candidateRecordBucket: signal.candidateRecordBucket || "",
    },
  }, env).catch(() => {});
}

async function deleteMatchedInboundEchoFiles({ accountId = "", chatId = "", eventId = "", matched = [], env = process.env } = {}) {
  const root = inboundMediaRoot(env);
  let deleted = 0;
  let skipped = 0;
  for (const item of Array.isArray(matched) ? matched : []) {
    const filePath = String(item?.attachment?.path || "").trim();
    if (!filePath || !sameOrInsidePath(root, filePath)) {
      skipped += 1;
      continue;
    }
    try {
      const stat = await fs.stat(filePath);
      if (!stat.isFile()) {
        skipped += 1;
        continue;
      }
      await fs.unlink(filePath);
      deleted += 1;
    } catch (error) {
      if (error?.code === "ENOENT") continue;
      skipped += 1;
      await appendEvent({
        type: "whatsapp_outbound_echo_attachment_transformed_cleanup_failed",
        accountId,
        eventId,
        chatId,
        errorClass: "inbound_echo_file_cleanup_failed",
      }, env).catch(() => {});
    }
  }
  if (deleted || skipped) {
    await appendEvent({
      type: "whatsapp_outbound_echo_attachment_transformed_cleanup",
      accountId,
      eventId,
      chatId,
      deleted,
      skipped,
    }, env).catch(() => {});
  }
}

function publicHelpUrl(env = process.env) {
  const configured = [
    tenantPublicSetupUrl({}, env),
    publicTenantVmSetupUrl(env),
    env.ORKESTR_CONNECT_PUBLIC_SETUP_URL,
    env.ORKESTR_PAIRING_URL,
    env.ORKESTR_PUBLIC_AUTH_URL,
    env.ORKESTR_PUBLIC_SITE_URL,
    env.ORKESTR_PUBLIC_HELP_URL,
  ].map((value) => publicHttpUrl(value)).find(Boolean) || "";
  const fallback = "https://orkestr.example.test/";
  try {
    return new URL(configured || fallback).toString();
  } catch {
    return fallback;
  }
}

function publicTenantVmSetupUrl(env = process.env) {
  const base = publicHttpUrl(env.ORKESTR_CONNECT_PUBLIC_BASE_URL || env.ORKESTR_CONNECT_PUBLIC_URL);
  const tenantVmId = String(env.ORKESTR_TENANT_VM_ID || "").trim();
  if (!base || !tenantVmId) return "";
  try {
    const url = new URL(base);
    url.pathname = `${url.pathname.replace(/\/+$/, "")}/i/${encodeURIComponent(tenantVmId)}/app/`;
    url.search = "";
    url.hash = "";
    return url.toString();
  } catch {
    return "";
  }
}

export function inboundRoutingFailureNoticeText(error, { env = process.env } = {}) {
  const reason = String(error?.message || error || "routing_failed").trim();
  const failure = routingFailureFromError(error, { reason });
  const lowered = reason.toLowerCase();
  const failureText = `${failure.code} ${failure.reason} ${failure.safeMessage}`.toLowerCase();
  if (failureText.includes("whatsapp_inbound_token")) {
    return "This chat route is configured, but the target Orkestr instance rejected or is missing the broker WhatsApp token. Your message was not delivered; ask the admin to sync the target inbound token, then resend.";
  }
  if (reason === "llm_sanitizer_unconfigured") {
    return "Orkestr could not accept your message because the isolated-user LLM sanitizer is not configured. Ask the admin to connect the sanitizer, then resend.";
  }
  if (/^llm_sanitizer_(?:http_(?:408|409|425|429|5\d\d)|timeout|empty_response|invalid_json|unavailable|(?:codex|ollama)_(?:timeout|unavailable|failed|invalid_json|http_(?:408|409|425|429|5\d\d)))$/i.test(reason)) {
    return "Orkestr could not safely verify this message because the isolated-user safety service was temporarily unavailable. Please resend it in a moment.";
  }
  if (failure.code === "target_codex_not_configured" || failure.userFacingCategory === "codex") {
    const actionUrl = String(failure.appUrl || failure.setupUrl || "").trim();
    return actionUrl
      ? `This Orkestr VM is not ready for chat yet. Open ${actionUrl} and enable Codex in the web UI, then resend your message.`
      : "This Orkestr VM is not ready for chat yet. Open the Orkestr web UI and enable Codex on the VM, then resend your message.";
  }
  if (failure.code === "target_instance_unhealthy" || failure.userFacingCategory === "instance_health") {
    return "This Orkestr instance is temporarily unavailable for this chat. Your message was not delivered; please resend it after the instance is healthy.";
  }
  if (failure.code === "whatsapp_inbound_route_failed") {
    if (failureText.includes("eacces") || failureText.includes("permission denied")) {
      return "The target Orkestr instance could not write its local chat state. Your message was not delivered; ask the admin to repair the instance data ownership, then resend.";
    }
    return failure.safeMessage || "The target Orkestr instance could not accept this WhatsApp message. Your message was not delivered; ask the admin to check the instance route, then resend.";
  }
  if (failure.code === "whatsapp_binding_disabled" || failure.code === "disabled_whatsapp_binding" || reason === "whatsapp_binding_disabled") {
    return "This WhatsApp chat is connected to Orkestr, but inbound messages are currently disabled for the bound thread. Your message was not delivered; ask the admin to enable the WhatsApp binding, then resend.";
  }
  if (failure.code === "whatsapp_inbound_sender_denied" || failure.reason === "unknown_sender") {
    return failure.safeMessage || "This WhatsApp sender is not allowed to control this Orkestr chat.";
  }
  if (failure.capability === "timers" || failure.userFacingCategory === "timer" || lowered.includes("timer")) {
    return "Timers are not available for this chat right now. Please try again after Orkestr is healthy.";
  }
  if (reason === "browser_pairing_required") {
    return `This Orkestr chat needs browser pairing approval before it can accept messages. Open ${publicHelpUrl(env)} to complete pairing, then resend.`;
  }
  if (reason === "whatsapp_target_required") {
    return "Orkestr could not route your message because this WhatsApp chat is not connected to a thread.";
  }
  if (lowered.includes("gmail")) {
    return "Gmail is not connected or enabled for this chat yet. Ask the Orkestr admin to connect Gmail for this user, then resend.";
  }
  if (lowered.includes("outlook")) {
    return "Outlook is not connected or enabled for this chat yet. Ask the Orkestr admin to connect Outlook for this user, then resend.";
  }
  if (lowered.includes("linkedin") || lowered.includes("desktop")) {
    return "The managed desktop is not connected or enabled for this chat yet. Ask the Orkestr admin to enable the desktop for this user, then resend.";
  }
  if (lowered.includes("whatsapp") || lowered.includes("connector") || lowered.includes("capability") || lowered.includes("account identity")) {
    return "This chat is missing a required Orkestr capability or connector setup. Please retry after the chat setup is healthy.";
  }
  if (reason.startsWith("llm_sanitizer")) {
    return "Orkestr could not accept your message because the isolated-user safety policy blocked or could not verify it. Please retry with a simpler request, or ask the admin to check the chat setup.";
  }
  return `Orkestr could not route your message: ${reason}.`;
}

function inboundRoutingFailureShouldNotify(error) {
  const reason = String(error?.message || error || "").trim();
  const failure = routingFailureFromError(error, { reason });
  if (reason === "whatsapp_target_required" || failure.code === "whatsapp_target_required") return false;
  if (reason === "whatsapp_worker_event_sink_required" || failure.code === "whatsapp_worker_event_sink_required") return false;
  if (reason === "message_text_required" || failure.code === "message_text_required") return false;
  return true;
}

function disabledBindingRoutingError(routed = {}) {
  const error = new Error("whatsapp_binding_disabled");
  error.routingFailure = normalizeRoutingFailure({
    code: "whatsapp_binding_disabled",
    reason: "disabled_whatsapp_binding",
    threadId: String(routed?.threadId || ""),
    safeMessage: "This WhatsApp chat is connected to Orkestr, but inbound messages are disabled for the bound thread.",
    userFacingCategory: "connector",
    retryable: false,
  }, {
    reason: "disabled_whatsapp_binding",
  });
  return error;
}

async function sendInboundRoutingFailureNotice({ accountId = "", chatId = "", eventId = "", error = null, client = null, env = process.env } = {}) {
  const selectedAccountId = String(accountId || "").trim();
  const id = String(chatId || "").trim();
  const sourceEventId = String(eventId || "").trim();
  if (!selectedAccountId || !id || !sourceEventId) return { sent: false, reason: "missing_target" };
  if (!inboundRoutingFailureShouldNotify(error)) return { sent: false, reason: "routing_failure_not_user_notifiable" };
  if (hasInboundFailureNotice(selectedAccountId, sourceEventId)) return { sent: false, reason: "already_notified" };
  const failure = routingFailureFromError(error);
  const claimed = await claimWhatsAppInboundFailureNotice({
    accountId: selectedAccountId,
    eventId: sourceEventId,
    chatId: id,
    failureCode: failure.code || failure.reason,
  }, env);
  if (!claimed.claimed) {
    rememberInboundFailureNotice(selectedAccountId, sourceEventId);
    return { sent: false, reason: claimed.reason || "already_notified" };
  }
  const text = inboundRoutingFailureNoticeText(error, { env });
  rememberInboundFailureNotice(selectedAccountId, sourceEventId);
  try {
    if (client) {
      rememberOutboundText(selectedAccountId, id, text, env);
      const message = await sendWhatsAppTextWithConfirmation({ client, chatId: id, text, env });
      rememberOutboundMessageId(serializedMessageId(message));
    } else {
      await sendLocalWhatsAppText({ accountId: selectedAccountId, chatId: id, text, env });
    }
    await appendEvent({
      type: "whatsapp_local_inbound_failure_notice_delivered",
      accountId: selectedAccountId,
      eventId: sourceEventId,
      chatId: id,
      reason: String(error?.message || error || ""),
    }, env).catch(() => {});
    return { sent: true };
  } catch (noticeError) {
    await appendEvent({
      type: "whatsapp_local_inbound_failure_notice_failed",
      accountId: selectedAccountId,
      eventId: sourceEventId,
      chatId: id,
      reason: String(error?.message || error || ""),
      error: noticeError?.message || String(noticeError),
    }, env).catch(() => {});
    return { sent: false, reason: noticeError?.message || String(noticeError) };
  }
}

function forwardedSecurityApprovalNoticeText(payload = {}) {
  if (payload?.approvedSecurityChallenge === true) {
    return "Orkestr access approved. Return to the Orkestr web UI to continue.";
  }
  const reason = String(
    payload?.skipped ||
      payload?.event?.ignoredReason ||
      payload?.routingFailure?.code ||
      payload?.error ||
      "",
  ).trim();
  if (!reason.startsWith("security_approval_")) return "";
  if (reason === "security_approval_challenge_not_found") {
    return "That Orkestr approval code is not pending here. Open a fresh Orkestr link and approve the new code.";
  }
  if (reason === "security_approval_sender_denied") {
    return "This WhatsApp sender or chat is not allowed to approve that Orkestr access request.";
  }
  if (reason === "security_approval_challenge_expired") {
    return "That Orkestr approval code has expired. Open the Orkestr link again and approve the new code.";
  }
  if (reason === "security_approval_challenge_rejected") {
    return "That Orkestr approval request was already rejected. Open the Orkestr link again to create a new code.";
  }
  if (reason === "security_approval_challenge_consumed") {
    return "That Orkestr approval code was already used. Return to the browser where you opened the Orkestr link.";
  }
  if (reason === "security_approval_challenge_approved") {
    return "That Orkestr access request is already approved. Return to the browser where you opened the Orkestr link.";
  }
  return "Orkestr could not approve that access request. Open the Orkestr link again and use the newest approval code.";
}

async function sendForwardedSecurityApprovalNotice({ accountId = "", chatId = "", eventId = "", forwarded = null, client = null, env = process.env } = {}) {
  const selectedAccountId = String(accountId || "").trim();
  const id = String(chatId || "").trim();
  const sourceEventId = String(eventId || "").trim();
  const text = forwardedSecurityApprovalNoticeText(forwarded?.payload || {});
  if (!text) return { sent: false, reason: "not_security_approval" };
  if (!selectedAccountId || !id || !sourceEventId) return { sent: false, reason: "missing_target" };
  try {
    if (client) {
      rememberOutboundText(selectedAccountId, id, text, env);
      const message = await sendWhatsAppTextWithConfirmation({ client, chatId: id, text, env });
      rememberOutboundMessageId(serializedMessageId(message));
      await appendEvent({
        type: "whatsapp_local_forwarded_security_approval_notice_delivered",
        accountId: selectedAccountId,
        eventId: sourceEventId,
        chatId: id,
        messageId: serializedMessageId(message),
      }, env).catch(() => {});
      return { sent: true, messageId: serializedMessageId(message) };
    }
    await sendLocalWhatsAppText({ accountId: selectedAccountId, chatId: id, text, env });
    await appendEvent({
      type: "whatsapp_local_forwarded_security_approval_notice_delivered",
      accountId: selectedAccountId,
      eventId: sourceEventId,
      chatId: id,
    }, env).catch(() => {});
    return { sent: true };
  } catch (noticeError) {
    await appendEvent({
      type: "whatsapp_local_forwarded_security_approval_notice_failed",
      accountId: selectedAccountId,
      eventId: sourceEventId,
      chatId: id,
      error: noticeError?.message || String(noticeError),
    }, env).catch(() => {});
    return { sent: false, reason: noticeError?.message || String(noticeError) };
  }
}

async function clearQr(accountId, env = process.env) {
  await fs.unlink(qrPath(accountId, env)).catch(() => {});
  await fs.unlink(qrPngPath(accountId, env)).catch(() => {});
  await fs.unlink(qrRawPath(accountId, env)).catch(() => {});
}

// Renders the QR files under temporary names and publishes them only if
// `shouldPublish()` still holds afterwards (the runtime still owns the
// account), so a slow write from a failed or replaced runtime never
// overwrites a newer QR. Returns whether the QR was published.
async function writeQr(accountId, qr, qrcode, env = process.env, shouldPublish = () => true) {
  await ensureBridgeDirs(env);
  const suffix = `.tmp-${process.pid}-${Date.now()}-${Math.random().toString(36).slice(2)}`;
  const files = [];
  try {
    const svg = await qrcode.toString(qr, { type: "svg", margin: 1, width: 320 });
    files.push([`${qrPath(accountId, env)}${suffix}`, qrPath(accountId, env)]);
    await fs.writeFile(files.at(-1)[0], svg);
    files.push([`${qrRawPath(accountId, env)}${suffix}`, qrRawPath(accountId, env)]);
    await fs.writeFile(files.at(-1)[0], String(qr || ""), "utf8");
    const pngTemp = `${qrPngPath(accountId, env)}${suffix}`;
    if (typeof qrcode.toFile === "function") {
      files.push([pngTemp, qrPngPath(accountId, env)]);
      await qrcode.toFile(pngTemp, qr, { type: "png", margin: 1, width: 512 });
    } else if (typeof qrcode.toBuffer === "function") {
      files.push([pngTemp, qrPngPath(accountId, env)]);
      await fs.writeFile(pngTemp, await qrcode.toBuffer(qr, { type: "png", margin: 1, width: 512 }));
    }
    if (!shouldPublish()) return false;
    // Synchronous renames: nothing else runs between the check and publish.
    for (const [temp, target] of files) fsSync.renameSync(temp, target);
    files.length = 0;
    return true;
  } finally {
    for (const [temp] of files) await fs.rm(temp, { force: true }).catch(() => {});
  }
}

function localWhatsAppApiAgentAutoRun(env = process.env) {
  return String(env.ORKESTR_WHATSAPP_API_AGENT_AUTORUN || "1").trim().toLowerCase() !== "0";
}

function failedInboundMediaCanRouteAsLinkText(message = {}, text = "") {
  const type = String(message?.type || message?._data?.type || "").trim().toLowerCase();
  return type === "chat" && /\bhttps?:\/\/\S+/i.test(String(text || ""));
}

// Raw WhatsApp Web store models keep a base64 thumbnail in `body` for media
// messages; like whatsapp-web.js's Message wrapper, use the caption instead.
const STORE_MEDIA_TYPES = new Set(["image", "video", "gif", "sticker", "document", "audio", "ptt", "ptv"]);
export function storeModelBodyText(model = null) {
  const type = String(model?.type || "").toLowerCase();
  if (STORE_MEDIA_TYPES.has(type)) return String(model?.caption || "");
  return String(model?.body || model?.caption || model?.pollName || model?.eventName || "");
}

export async function handleInboundRevision(accountId, message, change, env = process.env, options = {}) {
  const scoped = scopedNativeWorker(env);
  if (!scoped) return { skipped: "not_scoped" };
  const client = options.client || runtimes.get(String(accountId))?.client;
  return { scoped: true, recorded: await scoped.observeRevision(String(accountId), client, message, change) };
}

export async function handleInboundMessage(accountId, message, env = process.env, options = {}) {
  const scoped = scopedNativeWorker(env);
  if (scoped) return { scoped: true, recorded: await scoped.observe(String(accountId), options.client || runtimes.get(String(accountId))?.client, message) };
  const fromMe = Boolean(message?.fromMe);
  if (options.ownOnly && !fromMe) return { skipped: "not_own_message" };
  if (message?.isStatus) return { skipped: "status_message" };
  const text = String(message?.body || "").trim();
  const routeFields = localWhatsAppMessageRouteFields(message);
  const { from, fromMe: routeFromMe } = routeFields;
  const chatId = await localWhatsAppSelfChatId(options.client || runtimes.get(String(accountId || "").trim())?.client, routeFields.chatId, routeFromMe, message?.from);
  const protocolEventId = stableProtocolMessageId(message);
  const eventId = String(serializedMessageId(message) || `${accountId}:${chatId}:${message.timestamp || Date.now()}`).trim();
  setAccountState(String(accountId || "").trim(), { lastInboundAt: nowIso() });
  if (!isRoutableWhatsAppConversationId(chatId)) {
    await appendEvent({
      type: "whatsapp_local_inbound_invalid_conversation_skipped",
      accountId,
      eventId,
      chatId,
    }, env).catch(() => {});
    return { skipped: "invalid_conversation_id", eventId, chatId, from, fromMe: routeFromMe };
  }
  if (isLocalWhatsAppSystemMessage(message)) {
    await appendEvent({
      type: "whatsapp_local_inbound_system_message_skipped",
      accountId,
      eventId,
      chatId,
      from,
      fromMe: routeFromMe,
      messageType: localWhatsAppSystemMessageType(message),
      messageSubtype: localWhatsAppSystemMessageSubtype(message),
    }, env).catch(() => {});
    return { skipped: "system_message", eventId, chatId, from, fromMe: routeFromMe };
  }
  const terminalEchoReplay = fromMe && protocolEventId
    ? await claimTransformedMediaEchoTerminalReplayAudit({ accountId, chatId, eventId: protocolEventId, env }).catch(() => null)
    : null;
  if (terminalEchoReplay) {
    if (terminalEchoReplay.replayAuditNeeded !== false) {
      const replayAuditId = String(terminalEchoReplay.replayAuditId || terminalEchoReplay.replayAudit?.id || "").trim();
      try {
        if (injectedTerminalReplayAuditAppendFailure(env, protocolEventId, replayAuditId)) {
          throw new Error("transformed_media_echo_terminal_replay_audit_injected_failure");
        }
        await appendEvent({
          type: "whatsapp_outbound_echo_attachment_transformed_terminal_replay",
          accountId,
          eventId: protocolEventId,
          chatId,
          auditId: replayAuditId,
          idempotencyKey: replayAuditId,
          mode: terminalEchoReplay.mode || "",
          matchedAttachmentCount: terminalEchoReplay.matchedAttachmentCount || 0,
        }, env);
        await recordTransformedMediaEchoTerminalReplayAudit({
          accountId,
          chatId,
          eventId: protocolEventId,
          auditId: replayAuditId,
          env,
        }).catch(() => {});
      } catch {
        // The replay is still suppressed. A pending audit state remains durable
        // and the next exact redelivery retries the append before marking recorded.
      }
    }
    return {
      duplicate: true,
      skipped: terminalEchoReplay.skipped || "outbound_echo_attachment_transformed",
      eventId,
      chatId,
      matchedAttachmentCount: terminalEchoReplay.matchedAttachmentCount || 0,
    };
  }
  if (fromMe && isOutboundMessageId(eventId)) return { skipped: "outbound_echo_id", eventId, chatId };
  // WhatsApp can report our own media before sendMessage returns its id. While
  // own media sends to this chat are in flight, wait for them and compare ids:
  // only an id we delivered is an echo. Anything else is the owner's own
  // message (e.g. a photo in "Message yourself") and is processed as usual.
  if (fromMe && message?.hasMedia && hasPendingOutboundAttachmentEcho(accountId, chatId)) {
    const pending = await waitForPendingOutboundAttachmentEchoes(accountId, chatId, env);
    if (isOutboundMessageId(eventId)) {
      await appendEvent({
        type: "whatsapp_outbound_echo_attachment_pending_send",
        accountId,
        eventId,
        chatId,
        messageType: message?.type || message?._data?.type || "",
      }, env).catch(() => {});
      return { skipped: "outbound_echo_attachment_pending_send", eventId, chatId };
    }
    if (!pending.settled) {
      await appendEvent({
        type: "whatsapp_outbound_echo_attachment_wait_timeout",
        accountId,
        eventId,
        chatId,
      }, env).catch(() => {});
    }
  }
  if (outboundTextRecentlySent(accountId, chatId, text, env)) {
    return { skipped: fromMe ? "outbound_echo_text" : "outbound_echo_cross_account_text", eventId, chatId };
  }
  if (outboundAttachmentsRecentlySent(accountId, chatId, inboundAttachmentEchoCandidates(message), env)) {
    return { skipped: fromMe ? "outbound_echo_attachment" : "outbound_echo_cross_account_attachment", eventId, chatId };
  }
  const mediaRetryAttempt = Number(options.mediaRetryAttempt || 0) || 0;
  const mediaType = String(message?.type || message?._data?.type || "");
  const mediaGate = message?.hasMedia
    ? await inboundMediaProcessingGate({ accountId, eventId, scheduledAttempt: mediaRetryAttempt, explicit: options.mediaRetryExplicit === true }, env)
    : { action: "process" };
  if (mediaGate.action === "skip") {
    return { skipped: mediaGate.reason, eventId, chatId, from, fromMe: routeFromMe, mediaState: mediaGate.entry?.state || "" };
  }
  let attachments;
  try {
    if (mediaGate.action === "reuse") {
      attachments = mediaGate.attachments;
    } else {
      attachments = await saveInboundMedia(accountId, message, env, { client: options.client || null });
      if (message?.hasMedia && attachments.length) {
        await markInboundMediaDelivered({ accountId, eventId, chatId, messageType: mediaType, attachments }, env).catch(() => {});
      }
    }
  } catch (error) {
    await appendEvent({
      type: "whatsapp_local_inbound_media_save_failed",
      accountId,
      eventId,
      chatId,
      error: error?.message || String(error),
      retryable: error?.retryable === true,
    }, env).catch(() => {});
    if (!failedInboundMediaCanRouteAsLinkText(message, text)) {
      const settled = await settleInboundMediaDownloadFailure({
        accountId,
        eventId,
        chatId,
        messageType: mediaType,
        scheduledAttempt: mediaRetryAttempt,
        diagnostics: error?.diagnostics || null,
      }, env, { nowMs: Number(options.mediaRetryNowMs || 0) || Date.now() });
      if (settled.state === "pending_retry" && !mediaRetryAttempt && options.client) {
        void requestLocalWhatsAppInboundMediaReupload(options.client, eventId, env).catch(() => null);
      }
      return {
        error: error?.message || String(error),
        retryable: error?.retryable === true,
        eventId,
        chatId,
        from,
        fromMe: routeFromMe,
        mediaRetry: { state: settled.state, attempt: settled.attempt, nextAt: settled.nextAt },
        mediaFailureWarning: settled.warning,
      };
    }
    attachments = [];
    await appendEvent({
      type: "whatsapp_local_inbound_link_preview_media_skipped",
      accountId,
      eventId,
      chatId,
      error: error?.message || String(error),
    }, env).catch(() => {});
  }
  if (!text && !attachments.length) return { skipped: "empty_message" };
  let routedTextSource = text;
  const transformedEcho = await filterTransformedMediaEchoAttachments({
    accountId,
    chatId,
    eventId,
    terminalEventId: protocolEventId,
    fromMe,
    text,
    attachments,
    env,
    source: "local_bridge",
  }).catch((error) => {
    appendEvent({
      type: "whatsapp_outbound_echo_attachment_transformed_match_failed",
      accountId,
      eventId,
      chatId,
      errorClass: "transformed_media_echo_match_failed",
    }, env).catch(() => {});
    return null;
  });
  const transformedMediaEchoChecked = transformedEcho
    ? {
        source: "local_bridge",
        mode: transformedEcho.mode || "",
        action: transformedEcho.action || "",
        matchedAttachmentCount: Array.isArray(transformedEcho.matched) ? transformedEcho.matched.length : 0,
        cycleSignalHandled: transformedEcho?.cycleSignal?.suspected === true,
      }
    : null;
  if (transformedEcho?.matched?.length) {
    attachments = transformedEcho.attachments;
    routedTextSource = transformedEcho.text;
    const terminal = transformedEcho.mode === "enforce" && !routedTextSource && !attachments.length;
    if (transformedEcho.mode === "enforce") {
      await deleteMatchedInboundEchoFiles({ accountId, chatId, eventId, matched: transformedEcho.matched, env });
    }
    await recordLocalTransformedMediaEchoDecision({ accountId, chatId, eventId, result: transformedEcho, terminal, env });
    if (terminal) {
      return {
        skipped: "outbound_echo_attachment_transformed",
        eventId,
        chatId,
        matchedAttachmentCount: transformedEcho.matched.length,
      };
    }
  }
  if (!routedTextSource && !attachments.length) return { skipped: "empty_message" };
  if (outboundAttachmentsRecentlySent(accountId, chatId, attachments, env, { allowSizeOnly: fromMe })) {
    return { skipped: fromMe ? "outbound_echo_attachment" : "outbound_echo_cross_account_attachment", eventId, chatId };
  }
  if (transformedEcho?.cycleSignal?.suspected) {
    await recordLocalTransformedMediaEchoCycleSignal({ accountId, chatId, eventId, result: transformedEcho, env });
  }
  const routeAccountId = String(options.routeAccountId || accountId || "").trim();
  const routedText = routedTextSource || attachmentSummaryText(attachments);
  const quoted = await whatsappQuotedContext(message);
  const inbound = {
    eventId,
    chatId,
    from,
    accountId: routeAccountId,
    fromMe: routeFromMe,
    text: routedText,
    attachments,
    ...(quoted ? { quoted } : {}),
    ...(transformedMediaEchoChecked ? { transformedMediaEchoChecked } : {}),
    timestamp: message.timestamp ? new Date(Number(message.timestamp) * 1000).toISOString() : nowIso(),
  };
  try {
    const forwarded = await forwardLocalWhatsAppInbound(inbound, env);
    if (forwarded) {
      const approvalNotice = await sendForwardedSecurityApprovalNotice({
        accountId,
        chatId,
        eventId,
        forwarded,
        client: options.client || null,
        env,
      });
      return { routed: forwarded.payload, forwarded: true, eventId, chatId, from, fromMe: routeFromMe, approvalNotice };
    }
    const { deliverWhatsAppReplies, routeWhatsAppInbound } = await import("./whatsapp.js");
    const routed = await routeWhatsAppInbound({ ...inbound, deferApiAgentAutoRun: true }, env);
    if (routed?.ignoredDisabledBinding) {
      const error = disabledBindingRoutingError(routed);
      const notice = await sendInboundRoutingFailureNotice({
        accountId,
        chatId,
        eventId,
        error,
        client: options.client || null,
        env,
      }).catch((noticeError) => ({ sent: false, reason: noticeError?.message || String(noticeError) }));
      return {
        routed,
        eventId,
        chatId,
        from,
        fromMe: routeFromMe,
        noticeSent: notice?.sent === true,
        noticeReason: notice?.reason || "",
        routingFailure: error.routingFailure,
      };
    }
    if (routed.threadId && !routed.duplicate) {
      const thread = await getThread(routed.threadId, env).catch(() => null);
      if (threadUsesApiAgent(thread || {}, env)) {
        await deliverWhatsAppReplies(env).catch(() => {});
        if (localWhatsAppApiAgentAutoRun(env)) await processApiAgentThreadInput(thread.id, env).catch(() => null);
        await deliverWhatsAppReplies(env).catch(() => {});
        return { routed: { ...routed, runtimeKind: "api-agent" }, eventId, chatId, from, fromMe: routeFromMe };
      }
      await deliverWhatsAppReplies(env).catch(() => {});
      requestThreadInputDelivery(routed.threadId, env);
    }
    return { routed, eventId, chatId, from, fromMe: routeFromMe };
  } catch (error) {
    const routingFailure = routingFailureFromError(error);
    const deliveredElsewhere = await findInboundForwardLedgerEntry({ chatId, eventId }, env).catch(() => null);
    if (deliveredElsewhere) {
      await appendEvent({
        type: "whatsapp_local_inbound_failure_notice_suppressed",
        accountId,
        eventId,
        chatId,
        reason: "source_event_already_forwarded",
        threadId: deliveredElsewhere.threadId || null,
        messageId: deliveredElsewhere.messageId || null,
      }, env).catch(() => {});
      return {
        routed: {
          duplicate: true,
          threadId: deliveredElsewhere.threadId || null,
          messageId: deliveredElsewhere.messageId || null,
        },
        eventId,
        chatId,
        from,
        fromMe: routeFromMe,
        skipped: "source_event_already_forwarded",
        noticeSent: false,
      };
    }
    const notice = await sendInboundRoutingFailureNotice({
      accountId,
      chatId,
      eventId,
      error,
      client: options.client || null,
      env,
    }).catch((noticeError) => ({ sent: false, reason: noticeError?.message || String(noticeError) }));
    await appendEvent(
      {
        type: "whatsapp_local_inbound_failed",
        accountId,
        eventId,
        chatId,
        from,
        fromMe: routeFromMe,
        error: error.message || String(error),
        routingFailure,
        noticeSent: notice?.sent === true,
        noticeReason: notice?.reason || "",
      },
      env,
    );
    return { error: error.message || String(error), routingFailure, eventId, chatId, from, fromMe: routeFromMe, noticeSent: notice?.sent === true, noticeReason: notice?.reason || "" };
  }
}

export async function recoverLocalWhatsAppChatMessages({ accountId = "", chatId = "", limit = 20, unreadOnly = true, markSeen = true, sinceMs = 0, eventIds = /** @type {string[]} */ ([]) } = {}, env = process.env) {
  if (scopedNativeWorker(env)) return { ok: true, skipped: "scoped_worker_recovery_disabled", routed: [] };
  const exactEventIds = [...new Set((Array.isArray(eventIds) ? eventIds : []).map((value) => String(value || "").trim()).filter(Boolean))].slice(0, 20);
  if (exactEventIds.length) {
    return recoverLocalWhatsAppMessagesById({ accountId, chatId, eventIds: exactEventIds }, env);
  }
  return recoverLocalWhatsAppChatMessagesWithClient({ accountId, chatId, limit, unreadOnly, markSeen, sinceMs }, env);
}

function localWhatsAppMessageTimestampMs(message = {}) {
  const raw = Number(message?.timestamp || message?.timestampMs || 0);
  if (!Number.isFinite(raw) || raw <= 0) return 0;
  return raw > 1_000_000_000_000 ? raw : raw * 1000;
}

async function readCachedLocalWhatsAppChatMessages(client, chatId = "", limit = 20) {
  if (!client?.pupPage || typeof client.pupPage.evaluate !== "function") return null;
  const id = String(chatId || "").trim();
  if (!id) return null;
  const max = Math.max(1, Math.min(100, Number(limit || 20) || 20));
  return client.pupPage.evaluate((targetChatId, targetLimit) => {
    // In-page copy of storeModelBodyText: evaluate callbacks are serialized
    // into the browser and cannot reference this module's scope.
    const storeModelBodyText = (model) => {
      const type = String(model?.type || "").toLowerCase();
      if (["image", "video", "gif", "sticker", "document", "audio", "ptt", "ptv"].includes(type)) return String(model?.caption || "");
      return String(model?.body || model?.caption || model?.pollName || model?.eventName || "");
    };
    const serialized = (value) => {
      if (!value) return "";
      if (typeof value === "string") return value;
      const candidates = [value._serialized, value.id?._serialized, value.user];
      for (const candidate of candidates) {
        if (typeof candidate !== "string" && typeof candidate !== "number") continue;
        const text = String(candidate).trim();
        if (text && text !== "[object Object]") return text;
      }
      if (value.id && value.id !== value) {
        const nested = serialized(value.id);
        if (nested) return nested;
      }
      const rendered = typeof value.toString === "function" ? String(value.toString()).trim() : "";
      return rendered && rendered !== "[object Object]" ? rendered : "";
    };
    const serializeMessage = (message) => {
      let model = null;
      try {
        model = window.WWebJS?.getMessageModel ? window.WWebJS.getMessageModel(message) : null;
      } catch {
        model = null;
      }
      if (!model) {
        try {
          model = typeof message?.serialize === "function" ? message.serialize() : message;
        } catch {
          model = message || {};
        }
      }
      const messageId = model?.id || message?.id || {};
      const remote = serialized(messageId.remote || message?.id?.remote || model?.from || message?.from || targetChatId);
      const local = serialized(messageId.id || model?.messageId || message?.messageId);
      const participant = serialized(messageId.participant || model?.author || message?.author);
      const stableMessageId = serialized(messageId) || [
        Boolean(model?.id?.fromMe ?? message?.id?.fromMe ?? model?.fromMe) ? "true" : "false",
        remote,
        local,
        participant,
      ].filter(Boolean).join("_");
      return {
        id: {
          ...messageId,
          _serialized: stableMessageId,
          remote,
        },
        body: storeModelBodyText(model),
        type: String(model?.type || message?.type || ""),
        fromMe: Boolean(model?.id?.fromMe ?? message?.id?.fromMe ?? model?.fromMe),
        from: serialized(model?.from || message?.from || messageId.remote || targetChatId),
        to: serialized(model?.to || message?.to || targetChatId),
        author: serialized(model?.author || message?.author || messageId.participant || message?.id?.participant),
        timestamp: Number(model?.t || model?.timestamp || message?.t || message?.timestamp || 0) || 0,
        hasMedia: Boolean(model?.directPath || model?.hasMedia || message?.directPath || message?.mediaKey),
        isStatus: Boolean(model?.isStatus || message?.isStatus),
      };
    };
    const collections = window.require?.("WAWebCollections");
    const widFactory = window.require?.("WAWebWidFactory");
    const chatWid = widFactory?.createWid ? widFactory.createWid(targetChatId) : targetChatId;
    const chat = collections?.Chat?.get?.(chatWid) || collections?.Chat?.get?.(targetChatId);
    if (!chat) return { found: false, unreadCount: 0, messages: [] };
    const models = typeof chat.msgs?.getModelsArray === "function" ? chat.msgs.getModelsArray() : [];
    const messages = models
      .filter((message) => message && !message.isNotification)
      .slice(-targetLimit)
      .map(serializeMessage);
    return {
      found: true,
      unreadCount: Number(chat.unreadCount || 0) || 0,
      messages,
    };
  }, id, max);
}

async function readCachedLocalWhatsAppBoundChats(client, chatIds = [], limit = 20, sinceMs = 0, env = process.env) {
  if (!client?.pupPage || typeof client.pupPage.evaluate !== "function") return null;
  const ids = [...new Set((Array.isArray(chatIds) ? chatIds : [])
    .map((value) => String(value || "").trim())
    .filter(Boolean))];
  if (!ids.length) return [];
  const max = Math.max(1, Math.min(100, Number(limit || 20) || 20));
  const minimumTimestampMs = Math.max(0, Number(sinceMs || 0) || 0);
  return withLocalWhatsAppProbeTimeout(client.pupPage.evaluate((targetChatIds, targetLimit, minTimestampMs) => {
    // In-page copy of storeModelBodyText: evaluate callbacks are serialized
    // into the browser and cannot reference this module's scope.
    const storeModelBodyText = (model) => {
      const type = String(model?.type || "").toLowerCase();
      if (["image", "video", "gif", "sticker", "document", "audio", "ptt", "ptv"].includes(type)) return String(model?.caption || "");
      return String(model?.body || model?.caption || model?.pollName || model?.eventName || "");
    };
    const serialized = (value) => {
      if (!value) return "";
      if (typeof value === "string") return value;
      const candidates = [value._serialized, value.id?._serialized, value.user];
      for (const candidate of candidates) {
        if (typeof candidate !== "string" && typeof candidate !== "number") continue;
        const text = String(candidate).trim();
        if (text && text !== "[object Object]") return text;
      }
      if (value.id && value.id !== value) {
        const nested = serialized(value.id);
        if (nested) return nested;
      }
      const rendered = typeof value.toString === "function" ? String(value.toString()).trim() : "";
      return rendered && rendered !== "[object Object]" ? rendered : "";
    };
    const serializeMessage = (message, targetChatId) => {
      let model = null;
      try {
        model = window.WWebJS?.getMessageModel ? window.WWebJS.getMessageModel(message) : null;
      } catch {
        model = null;
      }
      if (!model) {
        try {
          model = typeof message?.serialize === "function" ? message.serialize() : message;
        } catch {
          model = message || {};
        }
      }
      const messageId = model?.id || message?.id || {};
      const remote = serialized(messageId.remote || message?.id?.remote || model?.from || message?.from || targetChatId);
      const local = serialized(messageId.id || model?.messageId || message?.messageId);
      const participant = serialized(messageId.participant || model?.author || message?.author);
      const stableMessageId = serialized(messageId) || [
        Boolean(model?.id?.fromMe ?? message?.id?.fromMe ?? model?.fromMe) ? "true" : "false",
        remote,
        local,
        participant,
      ].filter(Boolean).join("_");
      return {
        id: { ...messageId, _serialized: stableMessageId, remote },
        body: storeModelBodyText(model),
        type: String(model?.type || message?.type || ""),
        fromMe: Boolean(model?.id?.fromMe ?? message?.id?.fromMe ?? model?.fromMe),
        from: serialized(model?.from || message?.from || messageId.remote || targetChatId),
        to: serialized(model?.to || message?.to || targetChatId),
        author: serialized(model?.author || message?.author || messageId.participant || message?.id?.participant),
        timestamp: Number(model?.t || model?.timestamp || message?.t || message?.timestamp || 0) || 0,
        hasMedia: Boolean(model?.directPath || model?.hasMedia || message?.directPath || message?.mediaKey),
        isStatus: Boolean(model?.isStatus || message?.isStatus),
      };
    };
    const timestampMs = (message) => {
      const value = Number(message?.t || message?.timestamp || 0);
      if (!Number.isFinite(value) || value <= 0) return 0;
      return value > 1_000_000_000_000 ? value : value * 1000;
    };
    const collections = window.require?.("WAWebCollections");
    const widFactory = window.require?.("WAWebWidFactory");
    return targetChatIds.map((targetChatId) => {
      const chatWid = widFactory?.createWid ? widFactory.createWid(targetChatId) : targetChatId;
      const chat = collections?.Chat?.get?.(chatWid) || collections?.Chat?.get?.(targetChatId);
      if (!chat) return { chatId: targetChatId, found: false, unreadCount: 0, messages: [] };
      const unreadCount = Number(chat.unreadCount || 0) || 0;
      const models = (typeof chat.msgs?.getModelsArray === "function" ? chat.msgs.getModelsArray() : [])
        .filter((message) => message && !message.isNotification);
      const unreadStart = Math.max(0, models.length - unreadCount);
      const selected = models
        .filter((message, index) => index >= unreadStart || (minTimestampMs > 0 && timestampMs(message) >= minTimestampMs))
        .slice(-targetLimit)
        .map((message) => serializeMessage(message, targetChatId));
      return { chatId: targetChatId, found: true, unreadCount, messages: selected };
    });
  }, ids, max, minimumTimestampMs), "whatsapp_bound_chat_snapshot", env);
}

async function readCachedLocalWhatsAppMessageById(client, eventId = "", chatId = "") {
  if (!client?.pupPage || typeof client.pupPage.evaluate !== "function") return null;
  const id = String(eventId || "").trim();
  const targetChatId = String(chatId || "").trim();
  if (!id || !targetChatId) return null;
  return client.pupPage.evaluate(async (messageId, expectedChatId) => {
    // In-page copy of storeModelBodyText: evaluate callbacks are serialized
    // into the browser and cannot reference this module's scope.
    const storeModelBodyText = (model) => {
      const type = String(model?.type || "").toLowerCase();
      if (["image", "video", "gif", "sticker", "document", "audio", "ptt", "ptv"].includes(type)) return String(model?.caption || "");
      return String(model?.body || model?.caption || model?.pollName || model?.eventName || "");
    };
    const serialized = (value) => {
      if (!value) return "";
      if (typeof value === "string") return value;
      const direct = value._serialized || value.id?._serialized || value.user;
      if (typeof direct === "string" || typeof direct === "number") return String(direct);
      return "";
    };
    const collections = window.require?.("WAWebCollections");
    const idValues = (value) => {
      if (!value) return [];
      if (typeof value === "string" || typeof value === "number") return [String(value)];
      return [value._serialized, value.id, value.id?._serialized, value.id?.id]
        .filter((candidate) => typeof candidate === "string" || typeof candidate === "number")
        .map(String);
    };
    const matchesMessageId = (candidate) => [candidate?.id, candidate?.__x_id]
      .flatMap(idValues)
      .includes(messageId);
    let message = collections?.Msg?.get?.(messageId) || null;
    if (!message && typeof collections?.Msg?.getMessagesById === "function") {
      message = (await collections.Msg.getMessagesById([messageId]))?.messages?.[0] || null;
    }
    if (!message) {
      const widFactory = window.require?.("WAWebWidFactory");
      const chatWid = widFactory?.createWid ? widFactory.createWid(expectedChatId) : expectedChatId;
      const chat = collections?.Chat?.get?.(chatWid) || collections?.Chat?.get?.(expectedChatId);
      const messages = typeof chat?.msgs?.getModelsArray === "function" ? chat.msgs.getModelsArray() : [];
      message = messages.find(matchesMessageId) || null;
    }
    if (!message) return null;
    let model = null;
    try {
      model = window.WWebJS?.getMessageModel ? window.WWebJS.getMessageModel(message) : null;
    } catch {
      model = null;
    }
    if (!model) model = message;
    const messageIdModel = model?.id || message?.id || {};
    const remote = serialized(messageIdModel.remote || model?.from || message?.from || expectedChatId);
    const local = typeof messageIdModel === "string"
      ? messageIdModel
      : serialized(messageIdModel.id || model?.messageId || message?.messageId);
    const stableMessageId = serialized(messageIdModel) || messageId;
    return {
      id: {
        ...(messageIdModel && typeof messageIdModel === "object" ? messageIdModel : {}),
        id: local || messageId,
        _serialized: stableMessageId,
        remote,
      },
      body: storeModelBodyText(model),
      type: String(model?.type || message?.type || ""),
      fromMe: Boolean(model?.id?.fromMe ?? message?.id?.fromMe ?? model?.fromMe),
      from: serialized(model?.from || message?.from || messageIdModel.remote || expectedChatId),
      to: serialized(model?.to || message?.to || expectedChatId),
      author: serialized(model?.author || message?.author || messageIdModel.participant || message?.id?.participant),
      timestamp: Number(model?.t || model?.timestamp || message?.t || message?.timestamp || 0) || 0,
      hasMedia: Boolean(model?.directPath || model?.hasMedia || message?.directPath || message?.mediaKey),
      isStatus: Boolean(model?.isStatus || message?.isStatus),
      ack: Number.isFinite(Number(model?.ack ?? message?.ack)) ? Number(model?.ack ?? message?.ack) : null,
    };
  }, id, targetChatId);
}

async function recoverLocalWhatsAppMessagesById({ accountId = "", chatId = "", eventIds = [] } = {}, env = process.env) {
  const normalized = normalizeAccountId(accountId, env);
  const id = String(chatId || "").trim();
  if (!id) {
    const error = new Error("whatsapp_chat_id_required");
    error.statusCode = 400;
    throw error;
  }
  const runtime = runtimes.get(normalized);
  const state = accountStates.get(normalized) || defaultAccountState(normalized);
  if (!runtime?.client || !state.ready || state.runtimeUsable === false) {
    return { ok: false, accountId: normalized, chatId: id, ready: false, state: state.state || "idle", routed: [], skipped: [] };
  }
  const routed = [];
  const skipped = [];
  for (const eventId of eventIds) {
    let message = typeof runtime.client.getMessageById === "function"
      ? await runtime.client.getMessageById(eventId).catch(() => null)
      : null;
    if (!message) message = await readCachedLocalWhatsAppMessageById(runtime.client, eventId, id).catch(() => null);
    let searched = null;
    if (!message) ({ message, searched } = await findMessageBeyondMemory({ client: runtime.client, chatId: id, eventId, readById: readCachedLocalWhatsAppMessageById, env }));
    if (!message) {
      skipped.push({ eventId, reason: "message_not_found", ...(searched ? { detail: { searched } } : {}) });
      continue;
    }
    const route = localWhatsAppMessageRouteFields(message);
    if (route.chatId !== id) {
      skipped.push({ eventId, reason: "conversation_scope_mismatch" });
      continue;
    }
    if (message.fromMe) {
      skipped.push({ eventId, reason: "from_me" });
      continue;
    }
    const result = await handleInboundMessage(normalized, message, env, { client: runtime.client, mediaRetryExplicit: true });
    if (result?.forwarded || (result?.routed && !result.routed.duplicate)) {
      routed.push({ eventId, threadId: result?.routed?.threadId || "", messageId: result?.routed?.messageId || "" });
    } else {
      skipped.push({ eventId, reason: result?.routed?.duplicate ? "duplicate" : result?.skipped || result?.error || "not_routed" });
    }
  }
  await appendEvent({
    type: "whatsapp_local_exact_messages_recovered",
    accountId: normalized,
    chatId: id,
    requested: eventIds.length,
    routed: routed.length,
    skipped: skipped.length,
  }, env).catch(() => {});
  return { ok: true, accountId: normalized, chatId: id, exact: true, requested: eventIds.length, routed, skipped };
}

async function recoverLocalWhatsAppChatMessagesWithClient({ accountId = "", chatId = "", limit = 20, unreadOnly = true, markSeen = true, sinceMs = 0 } = {}, env = process.env, options = {}) {
  const normalized = normalizeAccountId(accountId, env);
  const id = String(chatId || "").trim();
  if (!id) {
    const error = new Error("whatsapp_chat_id_required");
    error.statusCode = 400;
    throw error;
  }
  const client = options.client || runtimes.get(normalized)?.client;
  const state = options.state || accountStates.get(normalized) || defaultAccountState(normalized);
  const failureSource = String(options.failureSource || "chat_message_recovery");
  if (!client || !state.ready || state.chatOpsReady === false || state.runtimeUsable === false) {
    return { ok: false, accountId: normalized, chatId: id, ready: false, state: state.state || "idle", routed: [], skipped: [] };
  }
  let chat;
  try {
    chat = options.chat || await client.getChatById(id);
  } catch (error) {
    const cached = await readCachedLocalWhatsAppChatMessages(client, id, limit).catch(() => null);
    if (cached?.found) {
      return recoverLocalWhatsAppChatMessagesWithClient({ accountId: normalized, chatId: id, limit, unreadOnly, markSeen: false, sinceMs }, env, {
        ...options,
        chat: {
          id: { _serialized: id },
          unreadCount: cached.unreadCount,
          async fetchMessages() {
            return cached.messages;
          },
        },
      });
    }
    if (recoverableLocalWhatsAppChatReadRuntimeError(error)) {
      await handleRecoverableLocalWhatsAppRuntimeInvalidation(normalized, error, env, {
        source: failureSource,
        reason: "chat_read_runtime_error",
        force: true,
      });
      const recoveryDeferred = failureSource === "unread_recovery";
      return { ok: false, accountId: normalized, chatId: id, ready: recoveryDeferred, state: recoveryDeferred ? (state.state || "ready") : "degraded", routed: [], skipped: [], error: error?.message || String(error) };
    }
    await appendLocalWhatsAppChatReadFailure(normalized, id, error, env, { source: failureSource });
    return { ok: false, accountId: normalized, chatId: id, ready: true, state: state.state || "ready", routed: [], skipped: [], error: error?.message || String(error) };
  }
  const fetchLimit = Math.max(1, Math.min(100, Number(limit || 20) || 20));
  let messages;
  try {
    messages = await chat.fetchMessages({ limit: fetchLimit });
  } catch (error) {
    const cached = await readCachedLocalWhatsAppChatMessages(client, id, fetchLimit).catch(() => null);
    if (cached?.found) {
      chat = {
        id: { _serialized: id },
        unreadCount: cached.unreadCount,
      };
      messages = cached.messages;
    } else {
      if (recoverableLocalWhatsAppChatReadRuntimeError(error)) {
        await handleRecoverableLocalWhatsAppRuntimeInvalidation(normalized, error, env, {
          source: failureSource,
          reason: "chat_read_runtime_error",
          force: true,
        });
        const recoveryDeferred = failureSource === "unread_recovery";
        return { ok: false, accountId: normalized, chatId: id, ready: recoveryDeferred, state: recoveryDeferred ? (state.state || "ready") : "degraded", routed: [], skipped: [], error: error?.message || String(error) };
      }
      await appendLocalWhatsAppChatReadFailure(normalized, id, error, env, { source: failureSource });
      return { ok: false, accountId: normalized, chatId: id, ready: true, state: state.state || "ready", routed: [], skipped: [], error: error?.message || String(error) };
    }
  }
  const unreadCount = Number(chat?.unreadCount || 0) || 0;
  let candidates = unreadOnly && unreadCount > 0
    ? messages.slice(-Math.min(unreadCount, messages.length))
    : messages;
  const minTimestampMs = Number(sinceMs || 0) || 0;
  if (minTimestampMs > 0) {
    candidates = candidates.filter((message) => {
      const timestampMs = localWhatsAppMessageTimestampMs(message);
      return timestampMs > 0 && timestampMs >= minTimestampMs;
    });
  }
  const routed = [];
  const skipped = [];
  for (const message of candidates) {
    const eventId = String(message?.id?._serialized || "").trim();
    if (message?.fromMe) {
      skipped.push({ eventId, reason: "from_me" });
      continue;
    }
    const result = await handleInboundMessage(normalized, message, env, { client });
    if (result?.routed?.threadId && !result.routed.duplicate) routed.push({ eventId, threadId: result.routed.threadId, messageId: result.routed.messageId });
    else skipped.push({ eventId, reason: result?.routed?.duplicate ? "duplicate" : result?.skipped || result?.error || "not_routed", noticeSent: result?.noticeSent === true });
  }
  const notifiedFailures = skipped.filter((entry) => entry.noticeSent === true).length;
  if (markSeen && (routed.length || notifiedFailures) && typeof chat.sendSeen === "function") await chat.sendSeen().catch(() => {});
  await appendEvent({
    type: "whatsapp_local_chat_recovered",
    accountId: normalized,
    chatId: id,
    unreadOnly: unreadOnly !== false,
    sinceMs: minTimestampMs || null,
    unreadCount,
    fetched: messages.length,
    candidates: candidates.length,
    routed: routed.length,
    skipped: skipped.length,
  }, env).catch(() => {});
  return { ok: true, accountId: normalized, chatId: id, unreadOnly: unreadOnly !== false, sinceMs: minTimestampMs || null, unreadCount, fetched: messages.length, candidates: candidates.length, routed, skipped };
}

function localWhatsAppUnreadRecoveryEnabled(env = process.env) {
  const raw = String(env.ORKESTR_WHATSAPP_UNREAD_RECOVERY || env.WHATSAPP_LOCAL_UNREAD_RECOVERY || "1").trim().toLowerCase();
  return !["0", "false", "no", "off"].includes(raw);
}

export function localWhatsAppUnreadRecoveryIntervalMs(env = process.env) {
  const parsed = Number(env.ORKESTR_WHATSAPP_UNREAD_RECOVERY_MS || env.WHATSAPP_LOCAL_UNREAD_RECOVERY_MS || 10_000);
  return Number.isFinite(parsed) ? Math.max(10_000, parsed) : 10_000;
}

function localWhatsAppUnreadRecoveryFetchLimit(env = process.env) {
  const parsed = Number(env.ORKESTR_WHATSAPP_UNREAD_RECOVERY_FETCH_LIMIT || env.WHATSAPP_LOCAL_UNREAD_RECOVERY_FETCH_LIMIT || 20);
  return Number.isFinite(parsed) ? Math.max(1, Math.min(100, parsed)) : 20;
}

function localWhatsAppRecentRecoveryEnabled(env = process.env) {
  const raw = String(env.ORKESTR_WHATSAPP_RECENT_RECOVERY || env.WHATSAPP_LOCAL_RECENT_RECOVERY || "1").trim().toLowerCase();
  return !["0", "false", "no", "off"].includes(raw);
}

export function localWhatsAppRecentRecoveryMaxAgeMs(env = process.env) {
  const parsed = Number(env.ORKESTR_WHATSAPP_RECENT_RECOVERY_MAX_AGE_MS || env.WHATSAPP_LOCAL_RECENT_RECOVERY_MAX_AGE_MS || 10 * 60_000);
  return Number.isFinite(parsed) ? Math.max(30_000, Math.min(24 * 60 * 60_000, parsed)) : 10 * 60_000;
}

function localWhatsAppUnreadRecoveryMaxChats(env = process.env) {
  const parsed = Number(env.ORKESTR_WHATSAPP_UNREAD_RECOVERY_MAX_CHATS || env.WHATSAPP_LOCAL_UNREAD_RECOVERY_MAX_CHATS || 10);
  return Number.isFinite(parsed) ? Math.max(1, Math.min(100, parsed)) : 10;
}

export function localWhatsAppUnreadRecoveryBoundChats(threads = [], accountId = "", env = process.env) {
  const selectedAccountId = normalizeAccountId(accountId, env);
  const byChatId = new Map();
  for (const thread of Array.isArray(threads) ? threads : []) {
    const binding = thread?.binding || {};
    if (String(binding.connector || "whatsapp").trim().toLowerCase() !== "whatsapp") continue;
    if (!whatsappBindingIsRouteEligible(binding)) continue;
    const chatId = String(binding.chatId || "").trim();
    if (!chatId) continue;
    const accounts = [...whatsappBindingAccountIds(binding)];
    if (accounts.length && !accounts.some((candidate) => localAccountMatches(candidate, selectedAccountId, env))) continue;
    byChatId.set(chatId, {
      chatId,
      threadId: String(thread?.id || "").trim(),
      accountId: selectedAccountId,
    });
  }
  for (const chatId of localWhatsAppInboundForwardChatIds(env)) {
    if (byChatId.has(chatId)) continue;
    byChatId.set(chatId, {
      chatId,
      threadId: "",
      accountId: selectedAccountId,
      source: "inbound_forward_map",
    });
  }
  return [...byChatId.values()];
}

async function localWhatsAppUnreadRecoveryTenantRouteChats(accountId = "", env = process.env) {
  const selectedAccountId = normalizeAccountId(accountId, env);
  const routes = await listTenantWhatsAppRoutes(env).catch(() => []);
  const chats = [];
  for (const route of Array.isArray(routes) ? routes : []) {
    if (route?.enabled !== true || route?.forwardingReady !== true) continue;
    const chatId = String(route.chatId || "").trim();
    if (!chatId) continue;
    const routeAccountId = String(route.accountId || "").trim();
    if (routeAccountId && !localAccountMatches(routeAccountId, selectedAccountId, env)) continue;
    chats.push({
      chatId,
      threadId: "",
      accountId: selectedAccountId,
      source: "tenant_whatsapp_route",
      tenantVmId: String(route.tenantVmId || "").trim(),
    });
  }
  return chats;
}

function optionMapLookup(collection, key) {
  if (!collection) return undefined;
  if (collection instanceof Map) return collection.get(key);
  return collection[key];
}

function rotatingUnreadRecoveryChats(accountId = "", boundChats = [], maxChats = 10) {
  const chats = Array.isArray(boundChats) ? boundChats : [];
  if (!chats.length) return [];
  const count = Math.max(1, Math.min(chats.length, Number(maxChats || 10) || 10));
  const start = Math.max(0, Number(localWhatsAppUnreadRecoveryCursorByAccount.get(accountId) || 0)) % chats.length;
  const selected = Array.from({ length: count }, (_, index) => chats[(start + index) % chats.length]);
  localWhatsAppUnreadRecoveryCursorByAccount.set(accountId, (start + count) % chats.length);
  return selected;
}

async function recoverBoundChatsAfterListFailure({
  accountId = "",
  boundChats = [],
  client = null,
  state = {},
  maxChats = 10,
  limit = 20,
  recentEnabled = true,
  recentSinceMs = 0,
  env = process.env,
} = {}) {
  if (typeof client?.getChatById !== "function" && typeof client?.pupPage?.evaluate !== "function") return null;
  const snapshots = await readCachedLocalWhatsAppBoundChats(
    client,
    boundChats.map((target) => target.chatId),
    limit,
    recentEnabled ? recentSinceMs : 0,
    env,
  ).catch(() => null);
  if (Array.isArray(snapshots) && snapshots.some((snapshot) => snapshot?.found === true)) {
    const byChatId = new Map(snapshots.map((snapshot) => [String(snapshot?.chatId || ""), snapshot]));
    const results = [];
    for (const target of boundChats) {
      const snapshot = byChatId.get(target.chatId);
      if (!snapshot?.found) continue;
      if (!snapshot.messages?.length) {
        results.push({
          ok: true,
          accountId,
          chatId: target.chatId,
          ready: true,
          unreadOnly: false,
          sinceMs: recentEnabled ? recentSinceMs : null,
          unreadCount: Number(snapshot.unreadCount || 0) || 0,
          fetched: 0,
          candidates: 0,
          routed: [],
          skipped: [],
          recoveryMode: "bound_chat_batch",
        });
        continue;
      }
      const result = await recoverLocalWhatsAppChatMessagesWithClient({
        accountId,
        chatId: target.chatId,
        limit,
        unreadOnly: false,
        markSeen: false,
        sinceMs: recentEnabled ? recentSinceMs : 0,
      }, env, {
        client,
        state,
        failureSource: "unread_recovery",
        chat: {
          id: { _serialized: target.chatId },
          unreadCount: Number(snapshot.unreadCount || 0) || 0,
          async fetchMessages() {
            return snapshot.messages;
          },
        },
      });
      results.push({ ...result, recoveryMode: "bound_chat_batch" });
    }
    return results;
  }
  const selected = rotatingUnreadRecoveryChats(accountId, boundChats, maxChats);
  const results = [];
  for (const target of selected) {
    const result = await recoverLocalWhatsAppChatMessagesWithClient({
      accountId,
      chatId: target.chatId,
      limit,
      unreadOnly: false,
      markSeen: false,
      sinceMs: recentEnabled ? recentSinceMs : 0,
    }, env, { client, state, failureSource: "unread_recovery" });
    results.push({ ...result, recoveryMode: "bound_chat_fallback" });
  }
  return results;
}

async function recoverUnreadLocalWhatsAppMessagesOnce(env = process.env, options = {}) {
  const mediaRetries = await runLocalWhatsAppInboundMediaRetries(env, options);
  const accountIds = options.accountIds || localWhatsAppAccountIdsForEnv(env);
  const threads = options.threads || await listThreads(env).catch(() => []);
  const maxChats = localWhatsAppUnreadRecoveryMaxChats(env);
  const limit = Number(options.limit || localWhatsAppUnreadRecoveryFetchLimit(env));
  const nowMs = Number(options.nowMs || Date.now());
  const recentEnabled = localWhatsAppRecentRecoveryEnabled(env);
  const recentSinceMs = Number(options.recentSinceMs || (nowMs - localWhatsAppRecentRecoveryMaxAgeMs(env)));
  const checked = [];
  const recovered = [];
  const skipped = [];
  const failed = [];
  for (const accountId of accountIds) {
    const normalized = normalizeAccountId(accountId, env);
    const state = optionMapLookup(options.accountStates, normalized) || accountStates.get(normalized) || defaultAccountState(normalized);
    const client = optionMapLookup(options.clients, normalized) || optionMapLookup(options.runtimes, normalized)?.client || runtimes.get(normalized)?.client;
    const boundChatMap = new Map(localWhatsAppUnreadRecoveryBoundChats(threads, normalized, env).map((chat) => [chat.chatId, chat]));
    for (const chat of await localWhatsAppUnreadRecoveryTenantRouteChats(normalized, env)) {
      if (!boundChatMap.has(chat.chatId)) boundChatMap.set(chat.chatId, chat);
    }
    const boundChats = [...boundChatMap.values()];
    const ready = Boolean(client && state.ready && state.chatOpsReady !== false && state.runtimeUsable !== false);
    checked.push({ accountId: normalized, boundChats: boundChats.length, ready });
    if (!boundChats.length) continue;
    if (!ready) {
      skipped.push({ accountId: normalized, reason: "not_ready" });
      continue;
    }
    let chats = [];
    try {
      chats = optionMapLookup(options.chatsByAccount, normalized) || await client.getChats();
    } catch (error) {
      const fallback = localWhatsAppBareRRuntimeError(error)
        ? await recoverBoundChatsAfterListFailure({
            accountId: normalized,
            boundChats,
            client,
            state,
            maxChats,
            limit,
            recentEnabled,
            recentSinceMs,
            env,
          })
        : null;
      const successful = (fallback || []).filter((result) => result.ok === true);
      if (successful.length) {
        recovered.push(...successful);
        const fallbackFailed = (fallback || []).filter((result) => result.ok !== true);
        failed.push(...fallbackFailed.map((result) => ({
          accountId: normalized,
          chatId: result.chatId,
          reason: "bound_chat_fallback_failed",
          error: result.error || "chat_read_failed",
        })));
        await appendEvent({
          type: "whatsapp_local_unread_chat_list_fallback",
          accountId: normalized,
          scanned: fallback.length,
          recovered: successful.length,
          routed: successful.reduce((count, result) => count + Number(result?.routed?.length || 0), 0),
          failed: fallbackFailed.length,
          reason: "chat_list_runtime_error",
          error: error?.message || String(error),
        }, env).catch(() => {});
        continue;
      }
      await handleRecoverableLocalWhatsAppRuntimeInvalidation(normalized, error, env, {
        source: "unread_recovery",
        reason: "chat_list_runtime_error",
        force: true,
      });
      failed.push({ accountId: normalized, reason: "list_chats_failed", error: error?.message || String(error) });
      continue;
    }
    const boundIds = new Set(boundChats.map((chat) => chat.chatId));
    const chatEntries = (Array.isArray(chats) ? chats : [])
      .map((chat) => ({
        chat,
        chatId: String(chat?.id?._serialized || chat?.id || "").trim(),
        unreadCount: Number(chat?.unreadCount || 0) || 0,
      }))
      .filter((entry) => entry.chatId && boundIds.has(entry.chatId));
    const unreadChats = chatEntries.filter((entry) => entry.unreadCount > 0).slice(0, maxChats);
    const unreadIds = new Set(unreadChats.map((entry) => entry.chatId));
    const recentChats = recentEnabled
      ? chatEntries.filter((entry) => !unreadIds.has(entry.chatId)).slice(0, Math.max(0, maxChats - unreadChats.length))
      : [];
    if (!unreadChats.length && !recentChats.length) continue;
    for (const entry of unreadChats) {
      try {
        const result = await recoverLocalWhatsAppChatMessagesWithClient({
          accountId: normalized,
          chatId: entry.chatId,
          limit,
          unreadOnly: true,
          markSeen: true,
        }, env, { client, state, chat: entry.chat, failureSource: "unread_recovery" });
        recovered.push(result);
      } catch (error) {
        failed.push({ accountId: normalized, chatId: entry.chatId, error: error?.message || String(error) });
      }
    }
    for (const entry of recentChats) {
      try {
        const result = await recoverLocalWhatsAppChatMessagesWithClient({
          accountId: normalized,
          chatId: entry.chatId,
          limit,
          unreadOnly: false,
          markSeen: false,
          sinceMs: recentSinceMs,
        }, env, { client, state, chat: entry.chat, failureSource: "unread_recovery" });
        if (result.candidates > 0 || result.routed.length > 0) recovered.push({ ...result, recoveryMode: "recent" });
      } catch (error) {
        failed.push({ accountId: normalized, chatId: entry.chatId, error: error?.message || String(error) });
      }
    }
  }
  const routed = recovered.reduce((count, result) => count + Number(result?.routed?.length || 0), 0);
  if (recovered.length || failed.length) {
    await appendEvent({
      type: "whatsapp_local_unread_recovery_checked",
      checked: checked.length,
      recovered: recovered.length,
      routed,
      failed: failed.length,
    }, env).catch(() => {});
  }
  return { enabled: true, checked, recovered, routed, skipped, failed, mediaRetries };
}

async function loadLocalWhatsAppInboundMediaRetryMessage(entry = {}, env = process.env) {
  const normalized = normalizeAccountId(entry.accountId, env);
  const runtime = runtimes.get(normalized);
  const state = accountStates.get(normalized) || defaultAccountState(normalized);
  if (!runtime?.client || !state.ready || state.runtimeUsable === false) return { deferred: true, reason: "runtime_not_ready" };
  const client = runtime.client;
  let message = typeof client.getMessageById === "function"
    ? await client.getMessageById(entry.eventId).catch(() => null)
    : null;
  if (!message) message = await readCachedLocalWhatsAppMessageById(client, entry.eventId, entry.chatId).catch(() => null);
  return { message, client, accountId: normalized };
}

// Runs delayed inbound media retries whose persisted `nextAt` is due. Driven by
// the periodic unread scan, so pending retries resume after a restart.
export async function runLocalWhatsAppInboundMediaRetries(env = process.env, options = {}) {
  const nowMs = Number(options.nowMs || Date.now());
  return runDueInboundMediaRetries({
    env,
    nowMs,
    loadMessage: (entry) => loadLocalWhatsAppInboundMediaRetryMessage(entry, env),
    requestReupload: (entry, loaded) => requestLocalWhatsAppInboundMediaReupload(loaded.client, entry.eventId, env),
    processMessage: (entry, loaded, attempt) => handleInboundMessage(loaded.accountId || entry.accountId, loaded.message, env, {
      client: loaded.client,
      mediaRetryAttempt: attempt,
      mediaRetryNowMs: nowMs,
    }),
  }).catch((error) => ({ due: 0, results: [], error: error?.message || String(error) }));
}

export async function recoverUnreadLocalWhatsAppMessages(env = process.env, options = {}) {
  if (scopedNativeWorker(env)) return { ok: true, skipped: "scoped_worker_recovery_disabled", routed: [] };
  if (!localWhatsAppUnreadRecoveryEnabled(env) && !options.force) {
    await runLocalWhatsAppInboundMediaRetries(env, options);
    return { enabled: false, checked: [], recovered: [], routed: 0, skipped: [], failed: [] };
  }
  const nowMs = Number(options.nowMs || Date.now());
  const intervalMs = localWhatsAppUnreadRecoveryIntervalMs(env);
  if (!options.force && localWhatsAppUnreadRecoveryLastRunMs && nowMs - localWhatsAppUnreadRecoveryLastRunMs < intervalMs) {
    return { enabled: true, checked: [], recovered: [], routed: 0, skipped: [{ reason: "cooldown", intervalMs }], failed: [] };
  }
  if (localWhatsAppUnreadRecoveryInFlight) return localWhatsAppUnreadRecoveryInFlight;
  localWhatsAppUnreadRecoveryLastRunMs = nowMs;
  localWhatsAppUnreadRecoveryInFlight = recoverUnreadLocalWhatsAppMessagesOnce(env, options).finally(() => {
    localWhatsAppUnreadRecoveryInFlight = null;
  });
  return localWhatsAppUnreadRecoveryInFlight;
}

function localWhatsAppAutostartEnabled(env = process.env) {
  const raw = String(env.ORKESTR_WHATSAPP_AUTOSTART || env.WHATSAPP_LOCAL_AUTOSTART || "").trim().toLowerCase();
  return ["1", "true", "yes", "on"].includes(raw);
}

function localWhatsAppAutostartAccountIds(env = process.env) {
  if (!localWhatsAppAutostartEnabled(env)) return [];
  const accountIds = splitAccountList(env.ORKESTR_WHATSAPP_AUTOSTART_ACCOUNT_IDS || env.WHATSAPP_LOCAL_AUTOSTART_ACCOUNT_IDS);
  return accountIds.length ? accountIds : localWhatsAppAccountIdsForEnv(env);
}

export async function startConfiguredLocalWhatsAppAccounts(env = process.env) {
  if (!localWhatsAppAutostartEnabled(env)) return { enabled: false, accounts: [] };
  const selected = localWhatsAppAutostartAccountIds(env);
  const accounts = await Promise.all(selected.map((accountId) => startLocalWhatsAppAccount(accountId, env)));
  return { enabled: true, accounts };
}

const localWhatsAppRecoveryAttempts = new Map();
const recoverableLocalWhatsAppStates = new Set(["startup_timeout", "auth_ready_timeout", "disconnected", "stale_runtime"]);
const localWhatsAppChromeLockFiles = new Set(["SingletonCookie", "SingletonLock", "SingletonSocket"]);
let localWhatsAppUnreadRecoveryInFlight = null;
let localWhatsAppUnreadRecoveryLastRunMs = 0;
const localWhatsAppUnreadRecoveryCursorByAccount = new Map();

function chromeLockPidFromText(value = "") {
  const matches = String(value || "").match(/\b[1-9]\d{1,9}\b/g) || [];
  for (const match of matches.reverse()) {
    const pid = Number(match);
    if (Number.isInteger(pid) && pid > 1) return pid;
  }
  return null;
}

function pidAlive(pid) {
  if (!Number.isInteger(pid) || pid <= 1) return false;
  try {
    process.kill(pid, 0);
    return true;
  } catch (error) {
    return error?.code === "EPERM";
  }
}

async function chromeLockPid(filePath) {
  const stats = await fs.lstat(filePath).catch(() => null);
  if (!stats) return null;
  const candidates = [];
  if (stats.isSymbolicLink()) {
    candidates.push(await fs.readlink(filePath).catch(() => ""));
  }
  if (stats.isFile() && stats.size <= 1024) {
    candidates.push(await fs.readFile(filePath, "utf8").catch(() => ""));
  }
  for (const candidate of candidates) {
    const pid = chromeLockPidFromText(candidate);
    if (pid) return pid;
  }
  return null;
}

async function moveStaleChromeLock(filePath, index, nowMs) {
  const destination = `${filePath}.orkestr-stale-${nowMs}-${index}`;
  await fs.rename(filePath, destination);
  return destination;
}

function chromeUserDataDirFromArgv(argv = []) {
  const args = Array.isArray(argv) ? argv.map((item) => String(item || "")) : [];
  for (let index = 0; index < args.length; index += 1) {
    const arg = args[index];
    if (arg.startsWith("--user-data-dir=")) return arg.slice("--user-data-dir=".length).trim();
    if (arg === "--user-data-dir") return String(args[index + 1] || "").trim();
  }
  return "";
}

function chromeProcessCommand(argv = [], command = "") {
  return path.basename(String(argv?.[0] || command || "").trim()).toLowerCase();
}

function localWhatsAppChromeProcess(processInfo = {}, profileDirs = []) {
  const argv = Array.isArray(processInfo.argv)
    ? processInfo.argv
    : Array.isArray(processInfo.cmdline)
      ? processInfo.cmdline
      : String(processInfo.cmdline || "")
        .split(/\0|\s+/g)
        .filter(Boolean);
  const command = chromeProcessCommand(argv, processInfo.command);
  if (!/(?:^|-)chrome(?:$|-)|chromium|google-chrome/.test(command)) return null;
  const userDataDir = chromeUserDataDirFromArgv(argv);
  if (!userDataDir) return null;
  const matchedProfileDir = profileDirs.find((dir) => sameOrInsidePath(dir, userDataDir));
  if (!matchedProfileDir) return null;
  const pid = Number(processInfo.pid);
  if (!Number.isInteger(pid) || pid <= 1 || pid === process.pid) return null;
  return { pid, command, userDataDir: path.resolve(userDataDir), profileDir: matchedProfileDir };
}

async function listLocalChromeProcessesFromProc(procRoot = "/proc") {
  const entries = await fs.readdir(procRoot, { withFileTypes: true }).catch(() => []);
  const processes = [];
  for (const entry of entries) {
    if (!entry.isDirectory() || !/^\d+$/.test(entry.name)) continue;
    const pid = Number(entry.name);
    const cmdlinePath = path.join(procRoot, entry.name, "cmdline");
    const raw = await fs.readFile(cmdlinePath).catch(() => null);
    if (!raw?.length) continue;
    const argv = raw.toString("utf8").split("\0").filter(Boolean);
    processes.push({ pid, argv, command: argv[0] || "" });
  }
  return processes;
}

async function waitForProcessExit(pid, options = {}) {
  const processAlive = options.processAlive || pidAlive;
  const timeoutMs = Math.max(0, Number(options.timeoutMs || 1500) || 0);
  const intervalMs = Math.max(25, Math.min(250, Number(options.intervalMs || 100) || 100));
  const startedAt = Date.now();
  while (processAlive(pid)) {
    if (Date.now() - startedAt >= timeoutMs) return false;
    await new Promise((resolve) => setTimeout(resolve, intervalMs));
  }
  return true;
}

async function terminateChromeProcess(pid, options = {}) {
  const killProcess = options.killProcess || ((targetPid, signal) => process.kill(targetPid, signal));
  const processAlive = options.processAlive || pidAlive;
  try {
    await killProcess(pid, "SIGTERM");
  } catch (error) {
    if (error?.code === "ESRCH") return { terminated: false, alreadyExited: true };
    throw error;
  }
  const exited = await waitForProcessExit(pid, {
    processAlive,
    timeoutMs: options.graceMs,
    intervalMs: options.pollMs,
  });
  if (exited || !processAlive(pid)) return { terminated: true, signal: "SIGTERM" };
  try {
    await killProcess(pid, "SIGKILL");
    await waitForProcessExit(pid, {
      processAlive,
      timeoutMs: Math.min(1000, Math.max(100, Number(options.graceMs || 1000) || 1000)),
      intervalMs: options.pollMs,
    });
    return { terminated: true, signal: "SIGKILL" };
  } catch (error) {
    if (error?.code === "ESRCH") return { terminated: true, signal: "SIGTERM", alreadyExited: true };
    throw error;
  }
}

export async function cleanupLocalWhatsAppOrphanChromeProcesses(accountId = "", env = process.env, options = {}) {
  const normalized = await normalizeManagedAccountId(accountId, env);
  if (runtimes.get(normalized)?.client) {
    return { accountId: normalized, killed: [], skipped: [{ reason: "active_runtime" }] };
  }
  const profileDirs = localWhatsAppChromeProfileDirsForAccount(normalized, env);
  const listProcesses = options.listChromeProcesses || options.listProcesses || listLocalChromeProcessesFromProc;
  const processes = await listProcesses(options.procRoot || "/proc");
  const matches = [];
  const seenPids = new Set();
  for (const processInfo of processes || []) {
    const match = localWhatsAppChromeProcess(processInfo, profileDirs);
    if (!match || seenPids.has(match.pid)) continue;
    seenPids.add(match.pid);
    matches.push(match);
  }
  const killed = [];
  const skipped = [];
  for (const match of matches) {
    try {
      const result = await terminateChromeProcess(match.pid, {
        killProcess: options.killChromeProcess || options.killProcess,
        processAlive: options.isChromeProcessAlive || options.processAlive,
        graceMs: options.orphanChromeGraceMs ?? options.graceMs,
        pollMs: options.orphanChromePollMs ?? options.pollMs,
      });
      if (result.terminated || result.alreadyExited) killed.push({ ...match, signal: result.signal || null, alreadyExited: result.alreadyExited === true });
    } catch (error) {
      skipped.push({ ...match, reason: error?.message || String(error) });
    }
  }
  if (killed.length || skipped.length) {
    await appendEvent({
      type: "whatsapp_local_orphan_chrome_cleanup",
      accountId: normalized,
      killed: killed.length,
      skipped: skipped.length,
      pids: killed.map((item) => item.pid),
    }, env).catch(() => {});
  }
  return { accountId: normalized, profileDirs, killed, skipped };
}

function recoverableLocalWhatsAppFailure(account = {}) {
  const state = String(account?.state || "").trim();
  if (state === "chat_ops_warming") return false;
  if (recoverableLocalWhatsAppStates.has(state)) return true;
  if (localWhatsAppChatOpsOnlyRuntimeDegradation(account)) return false;
  if (account?.runtimeUsable === false) return true;
  if (state !== "failed") return false;
  const error = String(account?.error || "").toLowerCase();
  return error.includes("target closed") ||
    error.trim() === "r" ||
    error.includes("whatsapp_local_runtime_missing") ||
    error.includes("execution context was destroyed") ||
    error.includes("browser has disconnected") ||
    error.includes("page closed") ||
    error.includes("runtime.addbinding") ||
    error.includes("browser is already running") ||
    error.includes("userdatadir");
}

function localWhatsAppRecoveryCooldownMs(env = process.env) {
  const parsed = Number(env.ORKESTR_WHATSAPP_AUTO_RECOVER_MS || env.WHATSAPP_LOCAL_AUTO_RECOVER_MS || 60_000);
  return Number.isFinite(parsed) ? Math.max(5000, parsed) : 60_000;
}

function localWhatsAppRecoveryDelayMs(env = process.env) {
  const parsed = Number(env.ORKESTR_WHATSAPP_AUTO_RECOVER_DELAY_MS || env.WHATSAPP_LOCAL_AUTO_RECOVER_DELAY_MS || 1500);
  return Number.isFinite(parsed) ? Math.max(0, parsed) : 1500;
}

function localWhatsAppAutostartAccountSelected(accountId = "", env = process.env) {
  const normalized = String(accountId || "").trim();
  if (!normalized || !localWhatsAppAutostartEnabled(env)) return false;
  const selected = localWhatsAppAutostartAccountIds(env);
  if (selected.includes(normalized)) return true;
  const ids = localWhatsAppAccountIdsForEnv(env);
  try {
    return selected.includes(resolveLocalAccountAlias(normalized, env, ids));
  } catch {
    return false;
  }
}

function clearScheduledLocalWhatsAppRecovery(accountId = "") {
  const normalized = String(accountId || "").trim();
  if (!normalized) return;
  const timer = localWhatsAppScheduledRecoveryTimers.get(normalized);
  if (timer) clearTimeout(timer);
  localWhatsAppScheduledRecoveryTimers.delete(normalized);
}

function scheduleLocalWhatsAppRuntimeRecovery(accountId = "", error, env = process.env, options = {}) {
  const normalized = String(accountId || "").trim();
  if (!normalized || !localWhatsAppAutostartAccountSelected(normalized, env)) return false;
  if (localWhatsAppScheduledRecoveryTimers.has(normalized)) return true;
  const requestedDelayMs = Number(options.delayMs);
  const delayMs = Number.isFinite(requestedDelayMs) ? Math.max(0, requestedDelayMs) : localWhatsAppRecoveryDelayMs(env);
  const source = String(options.source || "runtime_closed");
  const message = error?.message || String(error || "");
  const timer = setTimeout(async () => {
    localWhatsAppScheduledRecoveryTimers.delete(normalized);
    if (localWhatsAppRuntimeRecoveryInFlight.has(normalized)) {
      scheduleLocalWhatsAppRuntimeRecovery(normalized, error, env, {
        ...options,
        source,
        delayMs: localWhatsAppRecoveryDelayMs(env),
      });
      return;
    }
    const hooks = runtimeRecoveryHooksForTest || {};
    await appendEvent({
      type: "whatsapp_local_runtime_auto_recover_run",
      accountId: normalized,
      source,
      error: message,
    }, env).catch(() => {});
    await recoverConfiguredLocalWhatsAppAccounts(env, {
      ...(typeof hooks.restartAccount === "function" ? { restartAccount: hooks.restartAccount } : {}),
      ...(typeof hooks.startAccount === "function" ? { startAccount: hooks.startAccount } : {}),
      startOptions: { showNotification: false },
    }).catch(async (recoverError) => {
      await appendEvent({
        type: "whatsapp_local_runtime_auto_recover_failed",
        accountId: normalized,
        source,
        error: recoverError?.message || String(recoverError),
      }, env).catch(() => {});
    });
  }, delayMs);
  if (typeof timer.unref === "function") timer.unref();
  localWhatsAppScheduledRecoveryTimers.set(normalized, timer);
  void appendEvent({
    type: "whatsapp_local_runtime_auto_recover_scheduled",
    accountId: normalized,
    source,
    delayMs,
    error: message,
  }, env).catch(() => {});
  return true;
}

async function destroyLocalWhatsAppClient(client, accountId = "", env = process.env, options = {}) {
  if (!client || typeof client.destroy !== "function") return { ok: true, skipped: true };
  const timeoutMs = Number(options.timeoutMs ?? localWhatsAppRuntimeDestroyTimeoutMs(env));
  let timer = null;
  const timeout = Symbol("destroy_timeout");
  const destroyResult = Promise.resolve()
    .then(() => client.destroy())
    .then(() => ({ ok: true }))
    .catch((error) => ({ ok: false, error }));
  const result = await Promise.race([
    destroyResult,
    new Promise((resolve) => {
      timer = setTimeout(() => resolve(timeout), timeoutMs);
    }),
  ]);
  if (timer) clearTimeout(timer);
  if (result === timeout) {
    await appendEvent({
      type: "whatsapp_local_runtime_destroy_timeout",
      accountId: String(accountId || ""),
      source: String(options.source || ""),
      timeoutMs,
    }, env).catch(() => {});
    return { ok: false, timedOut: true, timeoutMs };
  }
  if (result?.ok === false) {
    await appendEvent({
      type: "whatsapp_local_runtime_destroy_failed",
      accountId: String(accountId || ""),
      source: String(options.source || ""),
      error: result.error?.message || String(result.error),
    }, env).catch(() => {});
    return { ok: false, error: result.error?.message || String(result.error) };
  }
  return { ok: true };
}

export function recoverableLocalWhatsAppAccountIds(accounts = [], selectedAccountIds = []) {
  const selected = new Set(selectedAccountIds.map((accountId) => String(accountId || "").trim()).filter(Boolean));
  return accounts
    .filter((account) => {
      const accountId = String(account?.accountId || "").trim();
      return accountId &&
        selected.has(accountId) &&
        account.ready !== true &&
        recoverableLocalWhatsAppFailure(account);
    })
    .map((account) => String(account.accountId).trim());
}

export async function cleanupLocalWhatsAppChromeLocks(accountId = "", env = process.env) {
  const normalized = await normalizeManagedAccountId(accountId, env);
  const root = sessionRootForAccount(normalized, env);
  const clientId = clientIdForAccount(normalized, env);
  const candidates = new Set([root, path.join(root, `session-${clientId}`)]);
  const firstLevel = await fs.readdir(root, { withFileTypes: true }).catch(() => []);
  for (const entry of firstLevel) {
    if (entry.isDirectory()) candidates.add(path.join(root, entry.name));
  }
  const removed = [];
  const moved = [];
  const stalePids = new Set();
  const nowMs = Date.now();
  for (const dir of candidates) {
    const entries = await fs.readdir(dir, { withFileTypes: true }).catch(() => []);
    const lockPaths = entries
      .filter((entry) => localWhatsAppChromeLockFiles.has(entry.name))
      .map((entry) => path.join(dir, entry.name));
    const staleLocks = [];
    for (const filePath of lockPaths) {
      const pid = await chromeLockPid(filePath);
      const otherHost = chromeLockFromOtherHost(await chromeLockHost(filePath));
      if (!otherHost && (!pid || pidAlive(pid))) continue;
      staleLocks.push({ filePath, pid });
      stalePids.add(pid);
    }
    if (!staleLocks.length) continue;
    for (const filePath of lockPaths) {
      try {
        const destination = await moveStaleChromeLock(filePath, moved.length + 1, nowMs);
        removed.push(filePath);
        moved.push({ from: filePath, to: destination });
      } catch {
        // If Chrome already removed the marker between scan and rename, there is nothing left to recover.
      }
    }
  }
  if (removed.length) {
    await appendEvent({
      type: "whatsapp_local_chrome_locks_moved",
      accountId: normalized,
      count: removed.length,
      stalePids: [...stalePids],
    }, env).catch(() => {});
  }
  return { accountId: normalized, removed, moved, stalePids: [...stalePids] };
}

export async function restartRecoverableLocalWhatsAppAccount(accountId = "", env = process.env, options = {}) {
  const normalized = await normalizeManagedAccountId(accountId, env);
  const runtime = runtimes.get(normalized);
  if (runtime?.client) {
    runtime.clearStartupTimer?.();
    runtime.clearAuthReadyTimer?.();
    runtime.clearReadyFallbackTimer?.();
    runtime.clearConnectedPageReadyFallbackTimer?.();
    runtime.clearPairingCodeUnhandledRejectionHandler?.();
    runtime.clearRuntimeCloseUnhandledRejectionHandler?.();
  }
  runtimes.delete(normalized);
  if (runtime?.client) {
    await destroyLocalWhatsAppClient(runtime.client, normalized, env, { source: String(options.reason || "auto_recover") });
  }
  clearAccountTypingRuntimeState(normalized);
  const orphanCleanup = await cleanupLocalWhatsAppOrphanChromeProcesses(normalized, env, options);
  const cleanup = await cleanupLocalWhatsAppChromeLocks(normalized, env);
  setAccountState(normalized, {
    state: "idle",
    ready: false,
    authenticated: false,
    started: false,
    qrAvailable: false,
    pairingCode: "",
    pairingCodeUpdatedAt: null,
    authenticatedAt: null,
    readyAt: null,
    loadingPercent: null,
    loadingMessage: "",
    waState: "",
    error: "",
    chatOpsReady: null,
    runtimeUsable: null,
    lastChatOpsProbeAt: null,
    lastChatOpsError: "",
    chatOpsUnavailableSince: null,
  });
  await appendEvent({
    type: "whatsapp_local_auto_recover_reset",
    accountId: normalized,
    reason: String(options.reason || "auto_recover"),
    hadRuntime: Boolean(runtime?.client),
    killedChromeProcesses: orphanCleanup.killed.length,
    removedChromeLocks: cleanup.removed.length,
  }, env).catch(() => {});
  return {
    accountId: normalized,
    hadRuntime: Boolean(runtime?.client),
    killedChromeProcesses: orphanCleanup.killed.length,
    removedChromeLocks: cleanup.removed.length,
  };
}

export async function recoverConfiguredLocalWhatsAppAccounts(env = process.env, options = {}) {
  const selected = localWhatsAppAutostartAccountIds(env);
  if (!selected.length) return { enabled: false, recovered: [], skipped: [] };
  const status = options.status || await getLocalWhatsAppBridgeStatus(env, {
    probeChatOps: true,
    read: true,
    nowMs: options.nowMs,
  });
  const resetCandidates = recoverableLocalWhatsAppAccountIds(status.accounts || [], selected);
  const resetCandidateSet = new Set(resetCandidates);
  const selectedSet = new Set(selected.map((accountId) => String(accountId || "").trim()).filter(Boolean));
  const startCandidates = (status.accounts || [])
    .map((account) => ({
      accountId: String(account?.accountId || "").trim(),
      state: String(account?.state || "").trim(),
      ready: account?.ready === true,
    }))
    .filter((account) =>
      account.accountId &&
      selectedSet.has(account.accountId) &&
      !resetCandidateSet.has(account.accountId) &&
      account.ready !== true &&
      account.state === "idle"
    )
    .map((account) => account.accountId);
  const candidates = [
    ...resetCandidates.map((accountId) => ({ accountId, reset: true })),
    ...startCandidates.map((accountId) => ({ accountId, reset: false })),
  ];
  const cooldownMs = localWhatsAppRecoveryCooldownMs(env);
  const nowMs = Number(options.nowMs || Date.now());
  const recovered = [];
  const skipped = [];
  for (const candidate of candidates) {
    const { accountId, reset } = candidate;
    const lastAttemptMs = Number(localWhatsAppRecoveryAttempts.get(accountId) || 0);
    if (!options.force && lastAttemptMs && nowMs - lastAttemptMs < cooldownMs) {
      skipped.push({ accountId, reason: "cooldown" });
      continue;
    }
    localWhatsAppRecoveryAttempts.set(accountId, nowMs);
    await appendEvent({ type: reset ? "whatsapp_local_auto_recover_start" : "whatsapp_local_auto_start_start", accountId }, env).catch(() => {});
    try {
      const restartAccount = options.restartAccount || restartRecoverableLocalWhatsAppAccount;
      const startAccount = options.startAccount || startLocalWhatsAppAccount;
      if (reset) await restartAccount(accountId, env, { reason: "auto_recover" });
      const account = await startAccount(accountId, env, options.startOptions || {});
      recovered.push({ accountId, state: account.state, ready: account.ready === true });
      await appendEvent({ type: "whatsapp_local_auto_recover_started", accountId, state: account.state, ready: account.ready === true }, env).catch(() => {});
    } catch (error) {
      skipped.push({ accountId, reason: error?.message || String(error) });
      await appendEvent({ type: "whatsapp_local_auto_recover_failed", accountId, error: error?.message || String(error) }, env).catch(() => {});
    }
  }
  return { enabled: true, recovered, skipped };
}

async function recoverOutboundAfterLocalWhatsAppReady(accountId = "", env = process.env) {
  if (scopedNativeWorker(env)) return { skipped: "scoped_worker_no_backlog" };
  try {
    const probe = await probeLocalWhatsAppAccountChatOps(accountId, env, {
      force: true,
      read: true,
      nowMs: Date.now(),
    }).catch((error) => ({ ok: false, error: error?.message || String(error) }));
    const runtime = runtimes.get(accountId);
    const state = accountStates.get(accountId) || defaultAccountState(accountId);
    const sendReady = Boolean(runtime?.client && state?.ready && state?.runtimeUsable !== false);
    if (!probe?.ok && !sendReady) {
      const reason = String(probe?.reason || probe?.error || "chat_ops_not_ready");
      await appendEvent({
        type: "whatsapp_local_ready_outbox_recovery_skipped",
        accountId,
        reason,
        recoverable: probe?.recoverable === true,
      }, env).catch(() => {});
      return { ok: false, retried: [], skipped: [{ accountId, reason }], probe };
    }
    if (!probe?.ok) {
      await appendEvent({
        type: "whatsapp_local_ready_outbox_recovery_chat_ops_degraded",
        accountId,
        reason: String(probe?.reason || probe?.error || "chat_ops_not_ready"),
        recoverable: probe?.recoverable === true,
      }, env).catch(() => {});
    }
    const { retryRecoverableWhatsAppOutboxJobsForAccounts } = await import("./whatsapp-outbox-recovery.js");
    const outbox = await retryRecoverableWhatsAppOutboxJobsForAccounts({
      accountIds: [accountId],
      reason: "whatsapp_local_account_ready",
    }, env);
    if (!outbox.retried.length) return outbox;
    const { deliverWhatsAppReplies } = await import("./whatsapp.js");
    const delivery = await deliverWhatsAppReplies(env).catch((error) => ({
      delivered: [],
      failed: [{ error: error?.message || String(error) }],
    }));
    await appendEvent({
      type: "whatsapp_local_ready_outbox_delivery",
      accountId,
      retried: outbox.retried.length,
      delivered: Number(delivery?.delivered?.length || 0),
      failed: Number(delivery?.failed?.length || 0),
    }, env).catch(() => {});
    return { ...outbox, delivery };
  } catch (error) {
    await appendEvent({
      type: "whatsapp_local_ready_outbox_recovery_failed",
      accountId,
      error: error?.message || String(error),
    }, env).catch(() => {});
    return { ok: false, error: error?.message || String(error), retried: [] };
  }
}

export async function startLocalWhatsAppAccount(accountId = "", env = process.env, options = {}) {
  const normalized = await normalizeManagedAccountId(accountId, env);
  const pairingPhoneNumber = normalizePairingPhoneNumber(options.phoneNumber);
  if (options.phoneNumber && !pairingPhoneNumber) {
    const error = new Error("whatsapp_pairing_phone_number_invalid");
    error.statusCode = 400;
    throw error;
  }
  const inFlight = localWhatsAppStartPromises.get(normalized);
  if (inFlight) return inFlight;
  const promise = startLocalWhatsAppAccountOnce(normalized, env, options, pairingPhoneNumber).finally(() => {
    if (localWhatsAppStartPromises.get(normalized) === promise) localWhatsAppStartPromises.delete(normalized);
  });
  localWhatsAppStartPromises.set(normalized, promise);
  return promise;
}

async function startLocalWhatsAppAccountOnce(normalized, env = process.env, options = {}, pairingPhoneNumber = "") {
  const existingRuntime = runtimes.get(normalized);
  const scopedStartup = scopedNativeWorker(env);
  if (scopedStartup) scopedStartup.claimStart({ accountId: normalized, existing: Boolean(existingRuntime), options, previous: accountStates.get(normalized) || {}, profile: localAuthSessionDirForAccount(normalized, env) });
  if (existingRuntime) {
    const state = accountStates.get(normalized) || defaultAccountState(normalized);
    const shouldResetRuntime = options.resetRuntime === true || options.reset === true || options.force === true;
    const shouldReplaceRuntime = Boolean(pairingPhoneNumber) &&
      !state.ready &&
      !state.authenticated &&
      state.state !== "pairing_code";
    if (!shouldResetRuntime && !shouldReplaceRuntime) return accountSnapshot(normalized, env);
    existingRuntime.clearStartupTimer?.();
    existingRuntime.clearAuthReadyTimer?.();
    existingRuntime.clearReadyFallbackTimer?.();
    existingRuntime.clearConnectedPageReadyFallbackTimer?.();
    existingRuntime.clearPairingCodeUnhandledRejectionHandler?.();
    existingRuntime.clearRuntimeCloseUnhandledRejectionHandler?.();
    runtimes.delete(normalized);
    await destroyLocalWhatsAppClient(existingRuntime.client, normalized, env, {
      source: shouldResetRuntime ? "reset_runtime" : "replace_pairing_runtime",
    });
    await clearQr(normalized, env).catch(() => {});
    await appendEvent({
      type: shouldResetRuntime ? "whatsapp_local_runtime_reset_requested" : "whatsapp_local_pairing_runtime_replaced",
      accountId: normalized,
      previousState: String(state.state || ""),
    }, env).catch(() => {});
  }
  await ensureBridgeDirs(env);
  const orphanCleanup = scopedStartup ? { killed: [] } : await cleanupLocalWhatsAppOrphanChromeProcesses(normalized, env, options);
  const staleLockCleanup = scopedStartup ? { moved: [] } : await cleanupLocalWhatsAppChromeLocks(normalized, env);
  // Connect after a verified logout: the saved session would only fail again.
  const previousState = accountStates.get(normalized) || {};
  if (previousState.verifiedLogoutAt || previousState.state === "auth_failure") {
    const retired = await retireLoggedOutSession(localAuthSessionDirForAccount(normalized, env)).catch(() => "");
    setAccountState(normalized, { verifiedLogoutAt: null });
    if (retired) await appendEvent({ type: "whatsapp_local_logged_out_session_retired", accountId: normalized }, env).catch(() => {});
  }
  setAccountState(normalized, {
    state: "starting",
    started: true,
    ready: false,
    pairingCode: "",
    pairingCodeUpdatedAt: null,
    pairingPhoneNumber: maskPairingPhoneNumber(pairingPhoneNumber),
    error: "",
    chatOpsReady: null,
    runtimeUsable: null,
    lastChatOpsProbeAt: null,
    lastChatOpsError: "",
    chatOpsUnavailableSince: null,
    ...(orphanCleanup.killed.length
      ? {
          lastRecoveryReason: "orphan_chrome_recovered",
          lastRecoveryAt: nowIso(),
          recoveredChromeProcesses: orphanCleanup.killed.length,
        }
      : {}),
    ...(staleLockCleanup.moved.length
      ? {
          lastRecoveryReason: orphanCleanup.killed.length ? "orphan_chrome_and_stale_lock_recovered" : "stale_lock_recovered",
          lastRecoveryAt: nowIso(),
          recoveredChromeLocks: staleLockCleanup.moved.length,
        }
      : {}),
  });

  let dependencies;
  try {
    dependencies = typeof options.loadBridgeDependencies === "function"
      ? await options.loadBridgeDependencies()
      : await loadBridgeDependencies();
  } catch (error) {
    setAccountState(normalized, {
      state: "dependency_missing",
      started: false,
      error: "Install whatsapp-web.js and qrcode dependencies before starting the local bridge.",
    });
    await appendEvent({ type: "whatsapp_local_dependency_missing", accountId: normalized, error: error.message || String(error) }, env);
    return accountSnapshot(normalized, env);
  }

  const { Client, LocalAuth } = dependencies.whatsapp;
  const authTimeoutMs = authReadyTimeoutMs(env, options);
  const startTimeoutMs = startupTimeoutMs(env, options);
  let client = null;
  let startupTimer = null;
  let startupSettled = false;
  const ownsRuntime = () => runtimes.get(normalized)?.client === client;
  const clearStartupTimer = () => {
    if (!startupTimer) return;
    clearTimeout(startupTimer);
    startupTimer = null;
  };
  let authReadyTimer = null;
  const clearAuthReadyTimer = () => {
    if (!authReadyTimer) return;
    clearTimeout(authReadyTimer);
    authReadyTimer = null;
  };
  let pairingCodeUnhandledRejectionHandler = null;
  const clearPairingCodeUnhandledRejectionHandler = () => {
    if (!pairingCodeUnhandledRejectionHandler) return;
    process.off("unhandledRejection", pairingCodeUnhandledRejectionHandler);
    pairingCodeUnhandledRejectionHandler = null;
  };
  const armPairingCodeUnhandledRejectionHandler = () => {
    if (!pairingPhoneNumber || pairingCodeUnhandledRejectionHandler) return;
    pairingCodeUnhandledRejectionHandler = (error) => {
      if (!pairingCodeRequestError(error)) return;
      clearPairingCodeUnhandledRejectionHandler();
      clearRuntimeCloseUnhandledRejectionHandler();
      clearAuthReadyTimer();
      clearReadyFallbackTimer();
      clearConnectedPageReadyFallbackTimer();
      const message = error?.message && error.message !== "t"
        ? error.message
        : "WhatsApp pairing code request failed. Remove the stale linked-device entry on the phone if it appears linked, then request a new code.";
      setAccountState(normalized, {
        state: "pairing_code_failed",
        ready: false,
        authenticated: false,
        started: false,
        pairingCode: "",
        pairingCodeUpdatedAt: null,
        error: message,
      });
      runtimes.delete(normalized);
      void appendEvent({
        type: "whatsapp_local_pairing_code_failed",
        accountId: normalized,
        error: message,
      }, env).catch(() => {});
      void destroyLocalWhatsAppClient(client, normalized, env, { source: "pairing_code_failed" });
    };
    process.on("unhandledRejection", pairingCodeUnhandledRejectionHandler);
  };
  let runtimeFailureHandling = false;
  let runtimeCloseUnhandledRejectionHandler = null;
  let runtimeCloseUncaughtExceptionHandler = null;
  const clearRuntimeCloseUnhandledRejectionHandler = () => {
    if (runtimeCloseUnhandledRejectionHandler) {
      process.off("unhandledRejection", runtimeCloseUnhandledRejectionHandler);
      runtimeCloseUnhandledRejectionHandler = null;
    }
    if (runtimeCloseUncaughtExceptionHandler) {
      process.off("uncaughtException", runtimeCloseUncaughtExceptionHandler);
      runtimeCloseUncaughtExceptionHandler = null;
    }
  };
  const handleClientRuntimeFailure = async (error, source = "client_error") => {
    const runtime = runtimes.get(normalized);
    if (!runtime || runtime.client !== client || runtimeFailureHandling) return;
    runtimeFailureHandling = true;
    startupSettled = true;
    clearStartupTimer();
    clearPairingCodeUnhandledRejectionHandler();
    clearAuthReadyTimer();
    clearReadyFallbackTimer();
    clearConnectedPageReadyFallbackTimer();
    const message = error?.message || String(error);
    // No Chrome on this computer: say what to install instead of a launch trace.
    const chromeMissing = /Could not find (?:Chrome|Chromium|expected browser)|Browser was not found at the configured executablePath/i.test(message);
    const recoverable = !chromeMissing && recoverableLocalWhatsAppRuntimeError(error);
    const current = accountStates.get(normalized) || defaultAccountState(normalized);
    setAccountState(normalized, {
      state: chromeMissing ? "dependency_missing" : recoverable ? "disconnected" : "failed",
      ready: false,
      authenticated: recoverable ? Boolean(current.authenticated) : false,
      started: false,
      qrAvailable: false,
      pairingCode: "",
      pairingCodeUpdatedAt: null,
      error: chromeMissing ? whatsappChromeMissingHint : message,
      ...(recoverable
        ? {
            lastRecoveryReason: "runtime_closed",
            lastRecoveryAt: nowIso(),
          }
        : {}),
    });
    runtimes.delete(normalized);
    await clearQr(normalized, env).catch(() => {});
    await appendEvent({
      type: recoverable
        ? (source === "initialize" ? "whatsapp_local_start_runtime_closed" : "whatsapp_local_client_runtime_closed")
        : (source === "initialize" ? "whatsapp_local_start_failed" : "whatsapp_local_client_error"),
      accountId: normalized,
      source: String(source || "client_error"),
      recoverable,
      error: message,
    }, env).catch(() => {});
    await destroyLocalWhatsAppClient(client, normalized, env, { source });
    clearRuntimeCloseUnhandledRejectionHandler();
    if (recoverable) {
      scheduleLocalWhatsAppRuntimeRecovery(normalized, error, env, { source });
    }
  };
  const armRuntimeCloseUnhandledRejectionHandler = () => {
    const handleRuntimeCloseProcessError = (error, source = "unhandled_rejection", promise = null) => {
      if (!recoverableLocalWhatsAppRuntimeError(error)) return;
      const rejectionKey = promise && (typeof promise === "object" || typeof promise === "function") ? promise : null;
      if (rejectionKey) {
        if (localWhatsAppRuntimeUnhandledRejections.has(rejectionKey)) return;
        localWhatsAppRuntimeUnhandledRejections.add(rejectionKey);
      }
      const activeRuntimes = [...runtimes.entries()]
        .filter(([, runtime]) => typeof runtime?.clearRuntimeCloseUnhandledRejectionHandler === "function");
      if (activeRuntimes.length !== 1 || activeRuntimes[0]?.[0] !== normalized || activeRuntimes[0]?.[1]?.client !== client) {
        void appendEvent({
          type: "whatsapp_local_runtime_unhandled_rejection_ambiguous",
          accountId: normalized,
          activeAccounts: activeRuntimes.map(([accountId]) => accountId),
          error: error?.message || String(error),
        }, env).catch(() => {});
        return;
      }
      void handleClientRuntimeFailure(error, source);
      return true;
    };
    if (!runtimeCloseUnhandledRejectionHandler) {
      runtimeCloseUnhandledRejectionHandler = (error, promise) => {
        handleRuntimeCloseProcessError(error, "unhandled_rejection", promise);
      };
      process.on("unhandledRejection", runtimeCloseUnhandledRejectionHandler);
    }
    if (!runtimeCloseUncaughtExceptionHandler) {
      runtimeCloseUncaughtExceptionHandler = (error) => {
        if (handleRuntimeCloseProcessError(error, "uncaught_exception")) return;
        clearRuntimeCloseUnhandledRejectionHandler();
        process.nextTick(() => {
          throw error;
        });
      };
      process.prependListener("uncaughtException", runtimeCloseUncaughtExceptionHandler);
    };
  };
  const scheduleAuthReadyTimer = () => {
    clearAuthReadyTimer();
    authReadyTimer = setTimeout(() => {
      void handleAuthReadyTimeout();
    }, authTimeoutMs);
    if (typeof authReadyTimer.unref === "function") authReadyTimer.unref();
  };
  const handleStartupTimeout = async () => {
    if (!ownsRuntime()) return;
    const state = accountStates.get(normalized) || defaultAccountState(normalized);
    if (startupSettled || state.ready || state.authenticated || state.qrAvailable || state.pairingCode || state.state !== "starting") return;
    const message = `WhatsApp bridge did not emit QR, pairing, auth, or ready within ${Math.round(startTimeoutMs / 1000)}s. Restart the bridge or re-link the device.`;
    setAccountState(normalized, {
      state: "startup_timeout",
      ready: false,
      authenticated: false,
      started: false,
      pairingCode: "",
      pairingCodeUpdatedAt: null,
      error: message,
    });
    runtimes.delete(normalized);
    clearPairingCodeUnhandledRejectionHandler();
    clearAuthReadyTimer();
    clearReadyFallbackTimer();
    clearConnectedPageReadyFallbackTimer();
    await clearQr(normalized, env).catch(() => {});
    await appendEvent({
      type: "whatsapp_local_startup_timeout",
      accountId: normalized,
      timeoutMs: startTimeoutMs,
    }, env).catch(() => {});
    await destroyLocalWhatsAppClient(client, normalized, env, { source: "startup_timeout" });
    clearRuntimeCloseUnhandledRejectionHandler();
  };
  const handleAuthReadyTimeout = async () => {
    if (!ownsRuntime()) return;
    const state = accountStates.get(normalized) || defaultAccountState(normalized);
    if (state.ready || state.state !== "authenticated") return;
    const message = `WhatsApp authenticated but did not become ready within ${Math.round(authTimeoutMs / 1000)}s. Restart the bridge or re-link the device.`;
    setAccountState(normalized, {
      state: "auth_ready_timeout",
      ready: false,
      authenticated: true,
      started: false,
      pairingCode: "",
      pairingCodeUpdatedAt: null,
      error: message,
    });
    runtimes.delete(normalized);
    clearPairingCodeUnhandledRejectionHandler();
    await clearQr(normalized, env).catch(() => {});
    await appendEvent({
      type: "whatsapp_local_auth_ready_timeout",
      accountId: normalized,
      timeoutMs: authTimeoutMs,
      waState: state.waState || "",
      loadingPercent: state.loadingPercent ?? null,
      loadingMessage: state.loadingMessage || "",
    }, env).catch(() => {});
    await destroyLocalWhatsAppClient(client, normalized, env, { source: "auth_ready_timeout" });
    clearRuntimeCloseUnhandledRejectionHandler();
  };
  let readyFallbackTriggered = false;
  let readyFallbackTimer = null;
  let connectedPageReadyFallbackTimer = null;
  let connectedPageReadyFallbackCount = 0;
  const clearReadyFallbackTimer = () => {
    if (!readyFallbackTimer) return;
    clearTimeout(readyFallbackTimer);
    readyFallbackTimer = null;
  };
  const clearConnectedPageReadyFallbackTimer = () => {
    if (!connectedPageReadyFallbackTimer) return;
    clearTimeout(connectedPageReadyFallbackTimer);
    connectedPageReadyFallbackTimer = null;
  };
  const triggerReadyFallback = async (reason, options = {}) => {
    if (!ownsRuntime()) return { ok: false, skipped: "stale_runtime" };
    const state = accountStates.get(normalized) || defaultAccountState(normalized);
    if (readyFallbackTriggered || state.ready) return;
    const allowConnectedPage = options.allowConnectedPage === true;
    if (!state.authenticated && !allowConnectedPage) return;
    readyFallbackTriggered = true;
    try {
      const result = await client.pupPage?.evaluate(async ({ allowConnectedPage }) => {
        const page = {
          hasSynced: typeof window.onAppStateHasSyncedEvent,
          title: document.title,
          wwebjs: typeof window.WWebJS,
          appState: window.AuthStore?.AppState?.state || window.Store?.AppState?.state || "",
        };
        if (typeof window.onAppStateHasSyncedEvent !== "function") {
          return { ok: false, reason: "callback_missing", ...page };
        }
        if (allowConnectedPage && String(page.appState || "").trim().toUpperCase() !== "CONNECTED") {
          return { ok: false, reason: "page_not_connected", ...page };
        }
        await window.onAppStateHasSyncedEvent();
        return { ok: true, ...page };
      }, { allowConnectedPage });
      await appendEvent({
        type: "whatsapp_local_ready_fallback_triggered",
        accountId: normalized,
        reason: String(reason || ""),
        ok: result?.ok === true,
        fallbackReason: String(result?.reason || ""),
        wwebjs: String(result?.wwebjs || ""),
        appState: String(result?.appState || ""),
      }, env).catch(() => {});
      if (result?.ok !== true) readyFallbackTriggered = false;
    } catch (error) {
      readyFallbackTriggered = false;
      await appendEvent({
        type: "whatsapp_local_ready_fallback_failed",
        accountId: normalized,
        reason: String(reason || ""),
        error: error?.message || String(error),
      }, env).catch(() => {});
    }
  };
  const scheduleReadyFallback = (reason) => {
    const state = accountStates.get(normalized) || defaultAccountState(normalized);
    if (readyFallbackTriggered || state.ready || !state.authenticated) return;
    if (!localWhatsAppReadyFallbackEligible(state)) return;
    clearReadyFallbackTimer();
    readyFallbackTimer = setTimeout(() => {
      readyFallbackTimer = null;
      void triggerReadyFallback(reason);
    }, 3000);
    if (typeof readyFallbackTimer.unref === "function") readyFallbackTimer.unref();
  };
  const scheduleConnectedPageReadyFallback = (reason) => {
    const state = accountStates.get(normalized) || defaultAccountState(normalized);
    if (readyFallbackTriggered || state.ready) return;
    if (connectedPageReadyFallbackTimer) return;
    const maxAttempts = connectedPageReadyFallbackAttempts(env);
    if (!maxAttempts || connectedPageReadyFallbackCount >= maxAttempts) return;
    connectedPageReadyFallbackTimer = setTimeout(async () => {
      connectedPageReadyFallbackTimer = null;
      const current = accountStates.get(normalized) || defaultAccountState(normalized);
      if (readyFallbackTriggered || current.ready || !ownsRuntime()) return;
      connectedPageReadyFallbackCount += 1;
      await triggerReadyFallback(reason, { allowConnectedPage: true });
      const latest = accountStates.get(normalized) || defaultAccountState(normalized);
      if (!latest.ready && !readyFallbackTriggered && ownsRuntime()) {
        scheduleConnectedPageReadyFallback(reason);
      }
    }, connectedPageReadyFallbackDelayMs(env));
    if (typeof connectedPageReadyFallbackTimer.unref === "function") connectedPageReadyFallbackTimer.unref();
  };
  client = new Client({
    authStrategy: new (scopedStartup ? createPreservingNativeAuth(LocalAuth, { allowPairing: scopedStartup.pairingAllowed }) : LocalAuth)({ clientId: clientIdForAccount(normalized, env), dataPath: sessionRootForAccount(normalized, env) }),
    puppeteer: puppeteerOptions(env),
    userAgent: whatsappUserAgent(env),
    webVersionCache: {
      type: "local",
      path: webCacheRoot(env),
    },
    ...(pairingPhoneNumber
      ? {
          pairWithPhoneNumber: {
            phoneNumber: pairingPhoneNumber,
            showNotification: options.showNotification !== false,
            intervalMs: Number(options.intervalMs || 180000) || 180000,
          },
        }
      : {}),
  });

  client.on("qr", async (qr) => {
    if (!ownsRuntime()) return;
    try {
      startupSettled = true;
      clearStartupTimer();
      // An auth failure (or a newer runtime) may land while the QR is
      // written; such a late QR is never published and changes no state.
      const published = await writeQr(normalized, qr, dependencies.qrcode, env, () =>
        ownsRuntime() && (accountStates.get(normalized) || {}).state !== "auth_failure");
      if (!published) return;
      setAccountState(normalized, {
        state: "qr_needed",
        ready: false,
        authenticated: false,
        started: true,
        qrAvailable: true,
        // A new QR is a new pairing; the earlier logout no longer applies.
        verifiedLogoutAt: null,
        pairingCode: "",
        pairingCodeUpdatedAt: null,
        error: "",
      });
      await appendEvent({ type: "whatsapp_local_qr_ready", accountId: normalized }, env);
      if (options.repairNotification !== false) {
        await notifyLocalWhatsAppPairingRequired({
          accountId: normalized,
          reason: "qr_required",
        }, env, options.repairNotifyOptions || {}).catch(() => {});
      }
    } catch (error) {
      setAccountState(normalized, { state: "failed", error: error.message || String(error) });
      await appendEvent({ type: "whatsapp_local_qr_failed", accountId: normalized, error: error.message || String(error) }, env);
    }
  });

  client.on("code", async (code) => {
    if (!ownsRuntime()) return;
    startupSettled = true;
    clearStartupTimer();
    setAccountState(normalized, {
      state: "pairing_code",
      ready: false,
      authenticated: false,
      started: true,
      qrAvailable: false,
      pairingCode: String(code || "").trim(),
      pairingCodeUpdatedAt: nowIso(),
      error: "",
    });
    await appendEvent({ type: "whatsapp_local_pairing_code_ready", accountId: normalized }, env);
  });

  client.on("authenticated", async () => {
    if (!ownsRuntime()) return;
    startupSettled = true;
    clearStartupTimer();
    clearPairingCodeUnhandledRejectionHandler();
    setAccountState(normalized, {
      state: "authenticated",
      authenticated: true,
      authenticatedAt: nowIso(),
      verifiedLogoutAt: null,
      started: true,
      pairingCode: "",
      pairingCodeUpdatedAt: null,
      error: "",
    });
    scheduleAuthReadyTimer();
    scheduleReadyFallback("authenticated");
    await appendEvent({ type: "whatsapp_local_authenticated", accountId: normalized }, env);
  });

  client.on("ready", async () => {
    if (!ownsRuntime()) return;
    startupSettled = true;
    clearStartupTimer();
    clearPairingCodeUnhandledRejectionHandler();
    clearAuthReadyTimer();
    clearReadyFallbackTimer();
    clearConnectedPageReadyFallbackTimer();
    await clearQr(normalized, env);
    markLocalWhatsAppAccountReady(normalized, client);
    await appendEvent({ type: "whatsapp_local_ready", accountId: normalized }, env);
    // First link on a simple install: connect "Message yourself" to the main thread.
    if (!scopedStartup) void autoConnectHomeChat({ accountId: normalized, contactId: client?.info?.wid?._serialized }, env).catch((error) =>
      appendEvent({ type: "whatsapp_home_chat_auto_connect_failed", accountId: normalized, error: String(error?.message || error) }, env).catch(() => {}));
    void markWhatsAppAccountPaired(normalized, env).catch(() => {});
    void recoverOutboundAfterLocalWhatsAppReady(normalized, env);
    void recoverUnreadLocalWhatsAppMessages(env, {
      force: true,
      accountIds: [normalized],
    }).catch((error) => appendEvent({
      type: "whatsapp_local_ready_inbound_recovery_failed",
      accountId: normalized,
      error: error?.message || String(error),
    }, env).catch(() => {}));
  });

  client.on("auth_failure", async (message) => {
    if (!ownsRuntime()) return;
    startupSettled = true;
    clearStartupTimer();
    clearPairingCodeUnhandledRejectionHandler();
    clearRuntimeCloseUnhandledRejectionHandler();
    clearAuthReadyTimer();
    clearReadyFallbackTimer();
    clearConnectedPageReadyFallbackTimer();
    const evidence = authenticationFailureEvidence({
      preservingProbe: Boolean(scopedStartup),
      previous: accountStates.get(normalized) || {},
      at: nowIso(),
    });
    setAccountState(normalized, {
      state: "auth_failure",
      ready: false,
      authenticated: false,
      started: false,
      pairingCode: "",
      pairingCodeUpdatedAt: null,
      error: String(message || "WhatsApp authentication failed."),
      verifiedLogoutAt: evidence.verifiedLogoutAt,
    });
    runtimes.delete(normalized);
    await appendEvent({ type: "whatsapp_local_auth_failure", accountId: normalized, failureKind: evidence.failureKind }, env);
    if (evidence.clearPairedRegistration) void clearWhatsAppAccountPaired(normalized, env).catch(() => {});
    if (options.repairNotification !== false) {
      await notifyLocalWhatsAppPairingRequired({
        accountId: normalized,
        reason: "auth_failure",
      }, env, options.repairNotifyOptions || {}).catch(() => {});
    }
  });

  client.on("disconnected", async (reason) => {
    if (!ownsRuntime()) return;
    startupSettled = true;
    clearStartupTimer();
    clearPairingCodeUnhandledRejectionHandler();
    clearRuntimeCloseUnhandledRejectionHandler();
    clearAuthReadyTimer();
    clearReadyFallbackTimer();
    clearConnectedPageReadyFallbackTimer();
    const current = accountStates.get(normalized) || defaultAccountState(normalized);
    if (["auth_failure", "auth_ready_timeout", "failed"].includes(current.state)) {
      runtimes.delete(normalized);
      await appendEvent({ type: "whatsapp_local_disconnected_after_failure", accountId: normalized, reason: String(reason || "") }, env);
      return;
    }
    const disconnectReason = String(reason || "").trim();
    const verifiedLogout = verifiedLocalWhatsAppLogoutReason(disconnectReason);
    setAccountState(normalized, {
      state: "disconnected",
      ready: false,
      authenticated: false,
      started: false,
      pairingCode: "",
      pairingCodeUpdatedAt: null,
      error: String(reason || ""),
      verifiedLogoutAt: verifiedLogout ? nowIso() : current.verifiedLogoutAt || null,
    });
    runtimes.delete(normalized);
    await appendEvent({ type: "whatsapp_local_disconnected", accountId: normalized, reason: disconnectReason }, env);
    if (verifiedLogout && options.repairNotification !== false) {
      await notifyLocalWhatsAppPairingRequired({
        accountId: normalized,
        reason: disconnectReason ? `disconnected:${disconnectReason}` : "disconnected",
      }, env, options.repairNotifyOptions || {}).catch(() => {});
    }
  });

  client.on("loading_screen", async (percent, message) => {
    if (!ownsRuntime()) return;
    setAccountState(normalized, {
      loadingPercent: Number(percent),
      loadingMessage: String(message || ""),
    });
    scheduleReadyFallback("loading_screen");
    await appendEvent({
      type: "whatsapp_local_loading_screen",
      accountId: normalized,
      percent: Number(percent),
      message: String(message || ""),
    }, env).catch(() => {});
  });

  client.on("change_state", async (state) => {
    if (!ownsRuntime()) return;
    setAccountState(normalized, { waState: String(state || "") });
    await appendEvent({ type: "whatsapp_local_state_changed", accountId: normalized, state: String(state || "") }, env).catch(() => {});
  });

  client.on("error", async (error) => {
    await handleClientRuntimeFailure(error, "client_error");
  });

  client.on("message", (message) => {
    if (!ownsRuntime()) return;
    void handleInboundMessage(normalized, message, env, { client });
  });

  client.on("message_create", (message) => {
    if (!ownsRuntime()) return;
    void handleInboundMessage(normalized, message, env, { ownOnly: true, client });
  });

  // The owner changing a message they already sent. Only the scoped transport
  // records these; the legacy router has no input to correct.
  client.on("message_edit", (message, newBody, prevBody) => {
    if (!ownsRuntime()) return;
    void handleInboundRevision(normalized, message, { kind: "edit", newBody, prevBody }, env, { client });
  });

  client.on("message_revoke_everyone", (message, revoked) => {
    if (!ownsRuntime()) return;
    void handleInboundRevision(normalized, message, { kind: "delete", revoked }, env, { client });
  });

  armPairingCodeUnhandledRejectionHandler();
  armRuntimeCloseUnhandledRejectionHandler();
  startupTimer = setTimeout(() => {
    void handleStartupTimeout();
  }, startTimeoutMs);
  if (typeof startupTimer.unref === "function") startupTimer.unref();
  const runtimeRecord = {
    client,
    generation: ++localWhatsAppRuntimeGeneration,
    initializePromise: null,
    clearStartupTimer,
    clearAuthReadyTimer,
    clearReadyFallbackTimer,
    clearConnectedPageReadyFallbackTimer,
    clearPairingCodeUnhandledRejectionHandler,
    clearRuntimeCloseUnhandledRejectionHandler,
  };
  runtimes.set(normalized, runtimeRecord);
  let initializeResult;
  try {
    initializeResult = client.initialize();
  } catch (error) {
    initializeResult = Promise.reject(error);
  }
  const initializePromise = Promise.resolve(initializeResult).catch(async (error) => {
    await handleClientRuntimeFailure(error, "initialize");
  });
  runtimeRecord.initializePromise = initializePromise;
  scheduleConnectedPageReadyFallback("startup_connected_page");
  await appendEvent({ type: "whatsapp_local_start_requested", accountId: normalized }, env);
  return accountSnapshot(normalized, env);
}

export async function logoutLocalWhatsAppAccount(accountId = "", env = process.env) {
  const normalized = await normalizeManagedAccountId(accountId, env);
  for (const session of [...typingSessions.values()].filter((item) => item.accountId === normalized)) {
    await stopLocalWhatsAppTyping({ accountId: session.accountId, chatId: session.chatId, env }).catch(() => {});
  }
  clearAccountTypingStartPromises(normalized);
  for (const key of [...typingClearRetryTimers.keys()].filter((item) => item.startsWith(`${normalized}:`))) {
    clearTypingClearRetryTimers(key);
  }
  const runtime = runtimes.get(normalized);
  if (runtime?.client) {
    runtime.clearStartupTimer?.();
    runtime.clearAuthReadyTimer?.();
    runtime.clearReadyFallbackTimer?.();
    runtime.clearConnectedPageReadyFallbackTimer?.();
    runtime.clearPairingCodeUnhandledRejectionHandler?.();
    runtime.clearRuntimeCloseUnhandledRejectionHandler?.();
    await runtime.client.logout().catch(() => {});
  }
  runtimes.delete(normalized);
  if (runtime?.client) await destroyLocalWhatsAppClient(runtime.client, normalized, env, { source: "logout" });
  await clearQr(normalized, env);
  setAccountState(normalized, {
    state: "idle",
    ready: false,
    authenticated: false,
    started: false,
    qrAvailable: false,
    pairingCode: "",
    pairingCodeUpdatedAt: null,
    pairingPhoneNumber: "",
    authenticatedAt: null,
    loadingPercent: null,
    loadingMessage: "",
    waState: "",
    error: "",
    chatOpsReady: null,
    runtimeUsable: null,
    lastChatOpsProbeAt: null,
    lastChatOpsError: "",
    chatOpsUnavailableSince: null,
    verifiedLogoutAt: nowIso(),
  });
  await clearWhatsAppAccountPaired(normalized, env).catch(() => {});
  await appendEvent({ type: "whatsapp_local_logged_out", accountId: normalized }, env);
  return accountSnapshot(normalized, env);
}

export async function stopLocalWhatsAppBridge(env = process.env) {
  const entries = [...runtimes.entries()];
  for (const key of [...localWhatsAppScheduledRecoveryTimers.keys()]) clearScheduledLocalWhatsAppRecovery(key);
  for (const session of [...typingSessions.values()]) {
    clearTypingSessionTimers(session);
  }
  typingSessions.clear();
  typingStartPromises.clear();
  for (const key of [...typingClearRetryTimers.keys()]) clearTypingClearRetryTimers(key);
  runtimes.clear();
  await Promise.all(entries.map(async ([accountId, runtime]) => {
    if (runtime?.client) {
      runtime.clearStartupTimer?.();
      runtime.clearAuthReadyTimer?.();
      runtime.clearPairingCodeUnhandledRejectionHandler?.();
      runtime.clearRuntimeCloseUnhandledRejectionHandler?.();
      await destroyLocalWhatsAppClient(runtime.client, accountId, env, { source: "bridge_stop" });
    }
    await clearQr(accountId, env).catch(() => {});
    setAccountState(accountId, {
      state: "idle",
      ready: false,
      authenticated: false,
      started: false,
      qrAvailable: false,
      pairingCode: "",
      pairingCodeUpdatedAt: null,
      authenticatedAt: null,
      loadingPercent: null,
      loadingMessage: "",
      waState: "",
      error: "",
      chatOpsReady: null,
      runtimeUsable: null,
      lastChatOpsProbeAt: null,
      lastChatOpsError: "",
      chatOpsUnavailableSince: null,
    });
  }));
  if (entries.length > 0) {
    await appendEvent({ type: "whatsapp_local_bridge_stopped", accounts: entries.map(([accountId]) => accountId) }, env).catch(() => {});
  }
}

export async function getLocalWhatsAppQrSvg(accountId = "", env = process.env) {
  const normalized = await normalizeManagedAccountId(accountId, env);
  return fs.readFile(qrPath(normalized, env), "utf8").catch(() => "");
}

export async function getLocalWhatsAppQrPngPath(accountId = "", env = process.env) {
  const normalized = await normalizeManagedAccountId(accountId, env);
  const filePath = qrPngPath(normalized, env);
  return (await exists(filePath)) ? filePath : "";
}

export async function listLocalWhatsAppChats(accountId = "", env = process.env) {
  const normalized = await normalizeManagedAccountId(accountId, env);
  const runtime = runtimes.get(normalized);
  const state = accountStates.get(normalized) || defaultAccountState(normalized);
  const knownChats = await knownLocalWhatsAppChats(normalized, env);
  const suppressedChatIds = await suppressedLocalWhatsAppChatIds(normalized, env);
  if (!runtime?.client || !state.ready || state.chatOpsReady === false || state.runtimeUsable === false) {
    return {
      accountId: normalized,
      state: state.state || "idle",
      ready: false,
      chats: knownChats,
    };
  }
  let chats;
  try {
    chats = await runtime.client.getChats();
  } catch (error) {
    const browserStore = localWhatsAppBareRRuntimeError(error)
      ? await probeLocalWhatsAppBrowserStore(runtime.client, env)
      : null;
    if (browserStore?.ok) {
      markLocalWhatsAppAccountReady(normalized, runtime.client, {
        lastRecoveryReason: "browser_store_chat_list_fallback",
        lastRecoveryAt: nowIso(),
      });
      await appendEvent({
        type: "whatsapp_local_chat_list_browser_store_ready",
        accountId: normalized,
        chatCount: browserStore.chatCount ?? null,
        knownChatCount: knownChats.length,
        appState: String(browserStore.appState || ""),
      }, env).catch(() => {});
      return {
        accountId: normalized,
        state: "ready",
        ready: true,
        chats: knownChats,
        fallback: "browser_store",
      };
    }
    await handleRecoverableLocalWhatsAppRuntimeInvalidation(normalized, error, env, {
      source: "chat_list",
      reason: "chat_list_runtime_error",
    });
    return {
      accountId: normalized,
      state: "degraded",
      ready: false,
      chats: knownChats,
      error: error?.message || String(error),
    };
  }
  const merged = new Map();
  for (const chat of knownChats) addChat(merged, chat);
  for (const chat of chats) {
    const id = String(chat?.id?._serialized || "");
    if (suppressedChatIds.has(id)) continue;
    addChat(merged, {
      id,
      name: String(chat?.name || chat?.formattedTitle || chat?.id?.user || ""),
      isGroup: Boolean(chat?.isGroup),
      unreadCount: Number(chat?.unreadCount || 0),
      timestamp: chat?.timestamp ? new Date(Number(chat.timestamp) * 1000).toISOString() : null,
      source: "whatsapp_client",
      accountId: normalized,
    });
  }
  return {
    accountId: normalized,
    state: state.state || "ready",
    ready: true,
    chats: [...merged.values()],
  };
}

function publicHistoryMessage(message) {
  return {
    id: serializedMessageId(message),
    body: String(message?.body || ""),
    type: String(message?.type || ""),
    fromMe: Boolean(message?.fromMe),
    from: serializedId(message?.from),
    to: serializedId(message?.to),
    author: serializedId(message?.author),
    timestamp: message?.timestamp ? new Date(Number(message.timestamp) * 1000).toISOString() : null,
    hasMedia: Boolean(message?.hasMedia),
  };
}

function readyRuntimeOrNull(accountId, env) {
  const normalized = normalizeAccountId(accountId, env);
  const runtime = runtimes.get(normalized);
  const state = accountStates.get(normalized) || defaultAccountState(normalized);
  const ready = runtime?.client && state.ready && state.chatOpsReady !== false && state.runtimeUsable !== false;
  return { normalized, client: ready ? runtime.client : null };
}

// Owner-authorized read-all: paged metadata of every chat or contact (no content).
export async function pageLocalWhatsAppChats({ accountId = "", source = "chats", cursor = "", limit, unreadOnly = false, env = process.env } = {}) {
  const { normalized, client } = readyRuntimeOrNull(accountId, env);
  if (!client) return { accountId: normalized, ready: false, hasMore: false, nextCursor: null };
  return { accountId: normalized, ready: true, ...(await listAllChats(client, { source, cursor, limit, unreadOnly })) };
}

// Owner-authorized read-all: one history page older than `before`; never marks seen.
export async function pageLocalWhatsAppChatHistory({ accountId = "", chatId = "", before = "", limit, env = process.env } = {}) {
  const { normalized, client } = readyRuntimeOrNull(accountId, env);
  if (!client) return { accountId: normalized, chatId, ready: false, messages: [], hasMore: false, nextCursor: null };
  const chat = await client.getChatById(String(chatId || "").trim());
  const page = await historyPage(chat, { before, limit });
  return { accountId: normalized, chatId, ready: true, messages: page.messages.map(publicHistoryMessage), hasMore: page.hasMore, nextCursor: page.nextCursor };
}

export async function listLocalWhatsAppChatMessages({ accountId = "", chatId = "", limit = 30, env = process.env } = {}) {
  const normalized = normalizeAccountId(accountId, env);
  const id = String(chatId || "").trim();
  if (!id) {
    const error = new Error("whatsapp_chat_id_required");
    error.statusCode = 400;
    throw error;
  }
  const runtime = runtimes.get(normalized);
  const state = accountStates.get(normalized) || defaultAccountState(normalized);
  if (!runtime?.client || !state.ready || state.chatOpsReady === false || state.runtimeUsable === false) {
    return { accountId: normalized, chatId: id, ready: false, messages: [] };
  }
  const max = Math.max(1, Math.min(100, Number(limit || 30) || 30));
  let chat;
  let messages;
  try {
    chat = await runtime.client.getChatById(id);
    messages = await chat.fetchMessages({ limit: max });
  } catch (error) {
    const cached = await readCachedLocalWhatsAppChatMessages(runtime.client, id, max).catch(() => null);
    if (cached?.found) {
      const augmented = await augmentShortHistory({ accountId: normalized, client: runtime.client, chatId: id, requested: max, messages: cached.messages, readCollection: readCachedLocalWhatsAppChatMessages, env });
      return {
        accountId: normalized,
        chatId: id,
        ready: true,
        fallback: "browser_store",
        ...(augmented.load ? { historyLoad: augmented.load } : {}),
        messages: augmented.messages.map((message) => ({
          id: serializedMessageId(message),
          body: String(message?.body || ""),
          type: String(message?.type || ""),
          fromMe: Boolean(message?.fromMe),
          from: serializedId(message?.from),
          to: serializedId(message?.to),
          author: serializedId(message?.author),
          timestamp: message?.timestamp ? new Date(Number(message.timestamp) * 1000).toISOString() : null,
          hasMedia: Boolean(message?.hasMedia),
        })),
      };
    }
    if (recoverableLocalWhatsAppChatReadRuntimeError(error)) {
      await handleRecoverableLocalWhatsAppRuntimeInvalidation(normalized, error, env, {
        source: "chat_history",
        reason: "chat_read_runtime_error",
        force: true,
      });
      return { accountId: normalized, chatId: id, ready: false, messages: [], error: error?.message || String(error) };
    }
    await appendLocalWhatsAppChatReadFailure(normalized, id, error, env, { source: "chat_history" });
    return { accountId: normalized, chatId: id, ready: true, messages: [], error: error?.message || String(error) };
  }
  const augmented = await augmentShortHistory({ accountId: normalized, client: runtime.client, chatId: id, requested: max, messages, readCollection: readCachedLocalWhatsAppChatMessages, env });
  if (augmented.load && (augmented.load.errors.length || augmented.replaced)) {
    await appendEvent({ type: "whatsapp_local_history_load", accountId: normalized, chatId: id, requested: max, returned: augmented.messages.length, replaced: augmented.replaced, load: augmented.load }, env).catch(() => {});
  }
  return {
    accountId: normalized,
    chatId: id,
    ready: true,
    ...(augmented.replaced ? { fallback: "earlier_messages_loaded" } : {}),
    ...(augmented.load ? { historyLoad: augmented.load } : {}),
    messages: augmented.messages.map((message) => ({
      id: serializedMessageId(message),
      body: String(message?.body || ""),
      type: String(message?.type || ""),
      fromMe: Boolean(message?.fromMe),
      from: serializedId(message?.from),
      to: serializedId(message?.to),
      author: serializedId(message?.author),
      timestamp: message?.timestamp ? new Date(Number(message.timestamp) * 1000).toISOString() : null,
      hasMedia: Boolean(message?.hasMedia),
    })),
  };
}

export async function probeLocalWhatsAppStore({ accountId = "", chatId = "", attemptLoad = true, env = process.env } = {}) {
  const normalized = normalizeAccountId(accountId, env);
  const runtime = runtimes.get(normalized);
  const state = accountStates.get(normalized) || defaultAccountState(normalized);
  if (!runtime?.client) return { ok: false, accountId: normalized, ready: false, state: state.state || "idle", reason: "runtime_unavailable" };
  const probe = await runLocalWhatsAppStoreProbe(runtime.client, chatId, { attemptLoad }, env);
  return { accountId: normalized, ready: state.ready === true, state: state.state || "", ...probe };
}

function localWhatsAppOperationRuntime(normalized = "") {
  const runtime = runtimes.get(normalized);
  const state = accountStates.get(normalized) || defaultAccountState(normalized);
  return {
    runtime,
    state,
    ready: Boolean(runtime?.client && state.ready && state.chatOpsReady !== false && state.runtimeUsable !== false),
    staleReadyRuntime: Boolean(state.ready && !runtime?.client),
  };
}

function localWhatsAppNotReadyError(message = "whatsapp_local_bridge_not_ready", statusCode = 400) {
  const error = new Error(message);
  error.statusCode = statusCode;
  return error;
}

export async function listLocalWhatsAppChatParticipants({ accountId = "", chatId = "", env = process.env } = {}) {
  const normalized = normalizeAccountId(accountId, env);
  const id = String(chatId || "").trim();
  if (!id) {
    const error = new Error("whatsapp_chat_id_required");
    error.statusCode = 400;
    throw error;
  }
  const { runtime, state, ready, staleReadyRuntime } = localWhatsAppOperationRuntime(normalized);
  if (!ready) {
    if (staleReadyRuntime) {
      return recoverLocalWhatsAppAccountAfterGroupReadError(
        normalized,
        localWhatsAppNotReadyError("whatsapp_local_bridge_stale_runtime"),
        env,
      );
    }
    return { accountId: normalized, chatId: id, ready: false, participants: [] };
  }
  let chat;
  try {
    const cached = await cachedLocalWhatsAppGroupParticipants(runtime, id);
    if (cached?.ok) {
      return {
        accountId: normalized,
        chatId: id,
        ready: Boolean(state.ready && state.chatOpsReady !== false && state.runtimeUsable !== false),
        participants: cached.participants,
        iAmAdmin: cached.iAmAdmin,
        source: "cached_group_metadata",
      };
    }
    chat = await runtime.client.getChatById(id);
  } catch (error) {
    if (recoverableLocalWhatsAppRuntimeError(error)) {
      return recoverLocalWhatsAppAccountAfterGroupReadError(normalized, error, env);
    }
    throw error;
  }
  const participants = Array.isArray(chat?.participants)
    ? chat.participants.map((participant) => ({
      id: serializedId(participant?.id || participant),
      name: String(participant?.name || participant?.pushname || participant?.shortName || "").trim(),
      isAdmin: Boolean(participant?.isAdmin),
      isSuperAdmin: Boolean(participant?.isSuperAdmin),
    })).filter((participant) => participant.id)
    : [];
  return {
    accountId: normalized,
    chatId: id,
    ready: Boolean(state.ready && state.chatOpsReady !== false && state.runtimeUsable !== false),
    participants,
  };
}

export async function getLocalWhatsAppGroupInvite({ accountId = "", chatId = "", env = process.env } = {}) {
  const normalized = normalizeAccountId(accountId, env);
  const id = String(chatId || "").trim();
  if (!id) {
    const error = new Error("whatsapp_chat_id_required");
    error.statusCode = 400;
    throw error;
  }
  if (!isGroupChatId(id)) {
    const error = new Error("whatsapp_group_chat_required");
    error.statusCode = 400;
    throw error;
  }
  const { runtime, ready, staleReadyRuntime } = localWhatsAppOperationRuntime(normalized);
  if (!ready) {
    if (staleReadyRuntime) {
      return recoverLocalWhatsAppAccountAfterGroupReadError(
        normalized,
        localWhatsAppNotReadyError("whatsapp_local_bridge_stale_runtime"),
        env,
      );
    }
    return { accountId: normalized, chatId: id, ready: false, inviteCode: "", inviteUrl: "" };
  }

  const directInviteCode = runtime?.client?.pupPage && typeof runtime.client.pupPage.evaluate === "function"
    ? await runtime.client.pupPage.evaluate(async (groupId) => {
      try {
        if (typeof window.require === "function") {
          const mexJob = window.require("WAWebMexFetchGroupInviteCodeJob");
          if (mexJob && typeof mexJob.fetchMexGroupInviteCode === "function") {
            const result = await mexJob.fetchMexGroupInviteCode(groupId);
            return String(result?.code || result || "").trim();
          }
          const inviteJob = window.require("WAWebGroupInviteJob");
          if (inviteJob && typeof inviteJob.queryGroupInviteCode === "function") {
            const widFactory = window.require("WAWebWidFactory");
            const wid = widFactory?.createWid ? widFactory.createWid(groupId) : groupId;
            const result = await inviteJob.queryGroupInviteCode(wid, true);
            return String(result?.code || result || "").trim();
          }
        }
        if (window.Store?.GroupInvite?.fetchMexGroupInviteCode) {
          const result = await window.Store.GroupInvite.fetchMexGroupInviteCode(groupId);
          return String(result?.code || result || "").trim();
        }
        if (window.Store?.GroupInvite?.queryGroupInviteCode && window.Store?.WidFactory?.createWid) {
          const result = await window.Store.GroupInvite.queryGroupInviteCode(window.Store.WidFactory.createWid(groupId), true);
          return String(result?.code || result || "").trim();
        }
        return "";
      } catch {
        return "";
      }
    }, id).catch(() => "")
    : "";
  if (directInviteCode) {
    return {
      ok: true,
      accountId: normalized,
      chatId: id,
      ready: true,
      inviteCode: directInviteCode,
      inviteUrl: `https://chat.whatsapp.com/${directInviteCode}`,
      source: "page_job",
    };
  }

  let chat;
  try {
    chat = await runtime.client.getChatById(id);
  } catch (error) {
    if (recoverableLocalWhatsAppRuntimeError(error)) {
      return recoverLocalWhatsAppAccountAfterGroupReadError(normalized, error, env);
    }
    throw error;
  }
  if (!chat?.isGroup) {
    const error = new Error("whatsapp_group_chat_required");
    error.statusCode = 400;
    throw error;
  }
  if (typeof chat.getInviteCode !== "function") {
    const error = new Error("whatsapp_group_invite_unavailable");
    error.statusCode = 501;
    throw error;
  }
  const inviteCode = String(await chat.getInviteCode() || "").trim();
  if (!inviteCode) {
    const error = new Error("whatsapp_group_invite_empty");
    error.statusCode = 502;
    throw error;
  }
  return {
    ok: true,
    accountId: normalized,
    chatId: id,
    ready: true,
    inviteCode,
    inviteUrl: `https://chat.whatsapp.com/${inviteCode}`,
  };
}

async function cachedLocalWhatsAppGroupParticipants(runtime = null, chatId = "") {
  const page = runtime?.client?.pupPage;
  if (!page || typeof page.evaluate !== "function") return null;
  return page.evaluate(async (groupId) => {
    const clean = (value) => String(value || "").trim();
    const serialized = (value) => clean(value?._serialized || value?.id?._serialized || value?.id || value);
    const moduleRequire = window.require;
    if (typeof moduleRequire !== "function") return null;
    const collections = moduleRequire("WAWebCollections");
    const widFactory = moduleRequire("WAWebWidFactory");
    const groupWid = widFactory.createWid(groupId);
    const chat = collections.Chat.get(groupWid) || collections.Chat.get(groupId);
    const participants = chat?.groupMetadata?.participants;
    if (!participants || typeof participants.serialize !== "function") return null;
    return {
      ok: true,
      iAmAdmin: typeof chat.iAmAdmin === "function" ? chat.iAmAdmin() : null,
      participants: participants.serialize().map((participant) => ({
        id: serialized(participant),
        isAdmin: Boolean(participant?.isAdmin || participant?.__x_isAdmin),
        isSuperAdmin: Boolean(participant?.isSuperAdmin || participant?.__x_isSuperAdmin),
      })).filter((participant) => participant.id),
    };
  }, chatId);
}

/**
 * @param {{ accountId?: string, chatId?: string, participantIds?: string[] | string, autoSendInviteV4?: boolean, comment?: string, env?: Record<string, string | undefined> }} [options]
 */
export async function addLocalWhatsAppGroupParticipants({ accountId = "", chatId = "", participantIds = [], autoSendInviteV4 = true, comment = "", env = process.env } = {}) {
  const normalized = normalizeAccountId(accountId, env);
  const id = String(chatId || "").trim();
  const participants = normalizeGroupParticipantIds(participantIds);
  if (!id) {
    const error = new Error("whatsapp_chat_id_required");
    error.statusCode = 400;
    throw error;
  }
  if (!isGroupChatId(id)) {
    const error = new Error("whatsapp_group_chat_required");
    error.statusCode = 400;
    throw error;
  }
  if (!participants.length) {
    const error = new Error("whatsapp_group_participants_required");
    error.statusCode = 400;
    throw error;
  }
  const { runtime, ready, staleReadyRuntime } = localWhatsAppOperationRuntime(normalized);
  if (!ready) {
    if (staleReadyRuntime) {
      return recoverLocalWhatsAppAccountAfterGroupParticipantAddError(
        normalized,
        localWhatsAppNotReadyError("whatsapp_local_bridge_stale_runtime"),
        env,
      );
    }
    throw localWhatsAppNotReadyError();
  }
  try {
    const chat = await runtime.client.getChatById(id);
    if (!chat?.isGroup || typeof chat.addParticipants !== "function") {
      const error = new Error("whatsapp_group_chat_required");
      error.statusCode = 400;
      throw error;
    }
    const existing = new Set((Array.isArray(chat.participants) ? chat.participants : [])
      .map((participant) => serializedId(participant?.id || participant).toLowerCase())
      .filter(Boolean));
    const alreadyParticipantIds = participants.filter((participant) => existing.has(participant.toLowerCase()));
    const missingParticipantIds = participants.filter((participant) => !existing.has(participant.toLowerCase()));
    if (!missingParticipantIds.length) {
      return { ok: true, accountId: normalized, chatId: id, participantIds: [], alreadyParticipantIds, result: {} };
    }
    const result = await chat.addParticipants(missingParticipantIds, {
      autoSendInviteV4: autoSendInviteV4 !== false,
      comment: String(comment || ""),
    });
    await appendEvent({
      type: "whatsapp_local_group_participants_added",
      accountId: normalized,
      chatId: id,
      participantIds: missingParticipantIds,
      alreadyParticipantIds,
      result,
    }, env).catch(() => {});
    return { ok: true, accountId: normalized, chatId: id, participantIds: missingParticipantIds, alreadyParticipantIds, result };
  } catch (error) {
    if (recoverableLocalWhatsAppRuntimeError(error)) {
      return recoverLocalWhatsAppAccountAfterGroupParticipantAddError(normalized, error, env);
    }
    throw error;
  }
}

export async function completeLocalWhatsAppGroupSetup({ accountId = "", chatId = "", title = "", adminParticipantIds = [], generatePicture = true, env = process.env } = {}) {
  const responder = await normalizeManagedAccountId(accountId || defaultResponderAccountId(env), env);
  const id = String(chatId || "").trim();
  if (!isGroupChatId(id)) {
    const error = new Error("whatsapp_group_chat_required");
    error.statusCode = 400;
    throw error;
  }
  const runtime = runtimes.get(responder);
  const state = accountStates.get(responder) || defaultAccountState(responder);
  if (!runtime?.client || !state.ready) {
    const error = new Error("whatsapp_responder_account_not_ready");
    error.statusCode = 400;
    throw error;
  }
  const setup = await provisionWhatsAppGroupSetup({
    adminParticipantIds: normalizeGroupParticipantIds(adminParticipantIds),
    generatePicture,
    promoteAdmins: (ids) => promoteLocalWhatsAppGroupParticipants({ accountId: responder, chatId: id, participantIds: ids, env }),
    setPicture: async () => {
      const dependencies = await loadBridgeDependencies();
      return setGeneratedLocalWhatsAppGroupPicture({
        client: runtime.client,
        MessageMedia: dependencies.whatsapp.MessageMedia,
        chatId: id,
        title: String(title || id).trim(),
        accountId: responder,
        env,
      });
    },
  }, env);
  if (setup.ok === false) {
    await appendEvent({
      type: "whatsapp_group_setup_incomplete",
      chatId: id,
      name: String(title || id).trim(),
      accountId: responder,
      adminError: setup.adminPromotion?.ok === false ? setup.adminPromotion.error || "whatsapp_admin_promotion_incomplete" : "",
      pictureError: setup.picture && setup.picture.updated !== true ? setup.picture.error || "whatsapp_picture_incomplete" : "",
    }, env);
  }
  return { ...setup, accountId: responder, chatId: id };
}

/**
 * @param {{ name?: string, senderAccountId?: string, responderAccountId?: string, participantIds?: string[] | string, adminParticipantIds?: string[] | string, promoteParticipantsAsAdmins?: boolean, generatePicture?: boolean, deferSetup?: boolean, operationId?: string, correlationId?: string, onGroupCreated?: (result: object) => Promise<void> | void, env?: Record<string, string | undefined> }} [options]
 */
export async function createLocalWhatsAppChat({ name = "", senderAccountId = "", responderAccountId = "", participantIds = [], adminParticipantIds = [], promoteParticipantsAsAdmins = false, generatePicture = true, deferSetup = false, operationId = "", correlationId = "", onGroupCreated = null, env = process.env } = {}) {
  const title = String(name || "").trim();
  if (!title) {
    const error = new Error("whatsapp_chat_name_required");
    error.statusCode = 400;
    throw error;
  }
  const participants = normalizeGroupParticipantIds(participantIds);
  const adminParticipants = normalizeGroupParticipantIds(adminParticipantIds);
  let responder;
  let sender;
  try {
    responder = await normalizeManagedAccountId(responderAccountId || senderAccountId || defaultResponderAccountId(env), env);
    sender = await normalizeManagedAccountId(senderAccountId || responder, env);
  } catch (error) {
    if (error?.message === "unknown_whatsapp_account") {
      throw unknownWhatsAppGroupAccountError({ operationId, correlationId });
    }
    throw error;
  }
  const responderRuntime = runtimes.get(responder);
  const responderState = accountStates.get(responder) || defaultAccountState(responder);
  if (!responderRuntime?.client || !responderState.ready) {
    const error = new Error("whatsapp_responder_account_not_ready");
    error.statusCode = 400;
    error.groupCreateFailure = rejectedWhatsAppGroupCreateFailure({
      operationId,
      code: error.message,
      correlationId,
    });
    throw error;
  }
  const senderRuntime = runtimes.get(sender);
  const senderState = accountStates.get(sender) || defaultAccountState(sender);
  const responderContactId = runtimeIdentity(responderRuntime);
  let senderContactId = sender === responder ? responderContactId : runtimeIdentity(senderRuntime);
  if (participants.length) senderContactId = participants[0];
  if (!senderContactId) {
    const error = new Error(sender === responder ? "whatsapp_account_identity_unavailable" : "whatsapp_sender_account_not_ready");
    error.statusCode = 400;
    error.groupCreateFailure = rejectedWhatsAppGroupCreateFailure({
      operationId,
      code: error.message,
      correlationId,
    });
    throw error;
  }

  let chatId = "";
  let createdGroup = null;
  let createEvidence = null;
  let autoAddedParticipantIds = [];
  const clientVersion = String(responderRuntime.client?.version || responderRuntime.client?.info?.version || "").trim();
  try {
    if (participants.length) {
      createdGroup = await createWhatsAppGroupWithClient(responderRuntime.client, title, participants, { announce: false }, { operationId, correlationId });
      createEvidence = adaptWhatsAppGroupCreateResult(createdGroup);
      chatId = createEvidence.groupId;
    } else if (sender === responder) {
      chatId = senderContactId;
    } else {
      if (!senderState.ready || !senderRuntime?.client) {
        const error = new Error("whatsapp_sender_account_not_ready");
        error.statusCode = 400;
        error.groupCreateFailure = rejectedWhatsAppGroupCreateFailure({
          operationId,
          code: error.message,
          clientVersion,
          correlationId,
        });
        throw error;
      }
      createdGroup = await createWhatsAppGroupWithClient(responderRuntime.client, title, [senderContactId], undefined, { operationId, correlationId });
      autoAddedParticipantIds = [senderContactId];
      createEvidence = adaptWhatsAppGroupCreateResult(createdGroup);
      chatId = createEvidence.groupId;
    }
  } catch (error) {
    if (publicWhatsAppGroupCreateFailure(error)) throw error;
    const failure = whatsappGroupCreateFailureEnvelope({
      operationId,
      stage: "external_create",
      error,
      clientVersion,
      correlationId,
    });
    const unknown = new Error(failure.code);
    unknown.statusCode = 502;
    unknown.groupCreateFailure = failure;
    throw unknown;
  }
  if (!chatId) {
    const failure = whatsappGroupCreateFailureEnvelope({
      operationId,
      stage: "external_create",
      result: createdGroup,
      clientVersion,
      correlationId,
    });
    const unknown = new Error(failure.code);
    unknown.statusCode = 502;
    unknown.groupCreateFailure = failure;
    throw unknown;
  }
  if (createEvidence?.ok && typeof onGroupCreated === "function") {
    await onGroupCreated({
      chatId,
      resultKind: createEvidence.resultKind,
      resultFingerprint: createEvidence.resultFingerprint,
      clientVersion,
    });
  }
  const promoteIds = normalizeGroupParticipantIds([
    ...autoAddedParticipantIds,
    ...(promoteParticipantsAsAdmins ? participants : []),
    ...adminParticipants,
  ]);
  const groupChat = isGroupChatId(chatId);
  const setup = groupChat && !deferSetup
    ? await completeLocalWhatsAppGroupSetup({
        accountId: responder,
        chatId,
        title,
        adminParticipantIds: promoteIds,
        generatePicture,
        env,
      })
    : { ok: true, deferred: groupChat && deferSetup, adminPromotion: null, picture: null };
  const { adminPromotion, picture } = setup;
  await appendEvent({
    type: "whatsapp_local_chat_created",
    chatId,
    name: title,
    senderAccountId: sender,
    responderAccountId: responder,
    participantIds: participants,
    autoAddedParticipantIds,
    adminParticipantIds: adminParticipants,
    promotedParticipantIds: promoteIds,
  }, env);
  return {
    ok: true,
    chat: {
      id: chatId,
      name: title,
      isGroup: isGroupChatId(chatId),
      generated: true,
    },
    senderAccountId: sender,
    responderAccountId: responder,
    senderContactId,
    responderContactId,
    participantIds: participants,
    autoAddedParticipantIds,
    adminParticipantIds: adminParticipants,
    promotedParticipantIds: promoteIds,
    adminPromotion,
    picture,
    setup,
    setupPending: groupChat && deferSetup,
    createEvidence: createEvidence ? {
      resultKind: createEvidence.resultKind,
      idSource: createEvidence.idSource,
      resultFingerprint: createEvidence.resultFingerprint,
      clientVersion,
    } : null,
  };
}

export async function markLocalWhatsAppScopedGroupSeen({ accountId, chatId, url, request, consumed, operator: seenOperator, env = process.env }) {
  const scoped = scopedNativeWorker(env);
  if (!scoped || accountId !== scoped.accountId) {
    throw Object.assign(new Error("scoped_worker_operation_denied"), { statusCode: 403 });
  }
  const runtime = runtimes.get(accountId);
  const state = accountStates.get(accountId);
  if (!runtime?.client || !state?.ready || state.chatOpsReady === false || state.runtimeUsable === false) {
    scoped.seenGroupUnavailable(chatId);
    throw Object.assign(new Error("whatsapp_local_bridge_not_ready"), { statusCode: 503 });
  }
  return scoped.seenGroup(accountId, runtime.client, url, request, consumed, seenOperator);
}

export async function generateLocalWhatsAppChatPicture({ accountId = "", chatId = "", title = "", env = process.env } = {}) {
  const normalized = normalizeAccountId(accountId, env);
  const id = String(chatId || "").trim();
  if (!id) {
    const error = new Error("whatsapp_chat_id_required");
    error.statusCode = 400;
    throw error;
  }
  if (!isGroupChatId(id)) {
    const error = new Error("whatsapp_group_chat_required");
    error.statusCode = 400;
    throw error;
  }
  const runtime = runtimes.get(normalized);
  const state = accountStates.get(normalized) || defaultAccountState(normalized);
  if (!runtime?.client || !state.ready || state.chatOpsReady === false || state.runtimeUsable === false) {
    const error = new Error("whatsapp_local_bridge_not_ready");
    error.statusCode = 400;
    throw error;
  }
  const requestedTitle = String(title || id).trim();
  const dependencies = await loadBridgeDependencies();
  const picture = await setGeneratedLocalWhatsAppGroupPicture({
    client: runtime.client,
    MessageMedia: dependencies.whatsapp.MessageMedia,
    chatId: id,
    title: requestedTitle,
    accountId: normalized,
    env,
  });
  return { ok: Boolean(picture.updated), chatId: id, title: requestedTitle, ...picture };
}

/**
 * @param {{ accountId?: string, chatId?: string, participantIds?: string[] | string, env?: Record<string, string | undefined> }} [options]
 */
export async function promoteLocalWhatsAppGroupParticipants({ accountId = "", chatId = "", participantIds = [], env = process.env } = {}) {
  const normalized = normalizeAccountId(accountId, env);
  const id = String(chatId || "").trim();
  const requestedParticipants = normalizeGroupParticipantIds(participantIds);
  if (!id) {
    const error = new Error("whatsapp_chat_id_required");
    error.statusCode = 400;
    throw error;
  }
  if (!isGroupChatId(id)) {
    const error = new Error("whatsapp_group_chat_required");
    error.statusCode = 400;
    throw error;
  }
  if (!requestedParticipants.length) {
    const error = new Error("whatsapp_admin_participants_required");
    error.statusCode = 400;
    throw error;
  }
  const { runtime, ready, staleReadyRuntime } = localWhatsAppOperationRuntime(normalized);
  if (!ready) {
    if (staleReadyRuntime) {
      return recoverLocalWhatsAppAccountAfterGroupAdminError(
        normalized,
        localWhatsAppNotReadyError("whatsapp_local_bridge_stale_runtime"),
        env,
      );
    }
    throw localWhatsAppNotReadyError();
  }
  const participants = await resolveWhatsAppParticipantAliases(runtime.client, requestedParticipants);
  try {
    const cachedResult = await applyCachedLocalWhatsAppGroupAdminAction({
      runtime,
      chatId: id,
      participantIds: participants,
      promote: true,
    });
    // A just-created group can precede its local metadata. Let bounded setup
    // polling retry this read; SDK fallback here can trigger a sender reset.
    if (["whatsapp_group_chat_required", "whatsapp_group_participants_unavailable"].includes(cachedResult?.error)) {
      throw Object.assign(new Error("whatsapp_group_metadata_pending"), { statusCode: 503 });
    }
    if (cachedResult?.ok) {
      await appendEvent({
        type: "whatsapp_local_group_admins_promoted",
        accountId: normalized,
        chatId: id,
        participantIds: cachedResult.participantIds || participants,
        result: cachedResult.result,
        source: "cached_group_metadata",
      }, env).catch(() => {});
      return { ok: true, accountId: normalized, chatId: id, participantIds: cachedResult.participantIds || participants, result: cachedResult.result };
    }
    if (cachedResult?.error) {
      await appendEvent({
        type: "whatsapp_local_group_admin_cached_attempt",
        accountId: normalized,
        chatId: id,
        participantIds: participants,
        error: String(cachedResult.error),
        missingParticipantIds: Array.isArray(cachedResult.missingParticipantIds) ? cachedResult.missingParticipantIds : [],
        attemptErrors: Array.isArray(cachedResult.attemptErrors) ? cachedResult.attemptErrors : [],
        foundShapes: Array.isArray(cachedResult.foundShapes) ? cachedResult.foundShapes : [],
      }, env).catch(() => {});
    }
    if (cachedResult?.error && !["whatsapp_web_require_unavailable", "whatsapp_group_chat_required", "whatsapp_group_participants_unavailable", "whatsapp_admin_participants_not_found"].includes(String(cachedResult.error))) {
      const error = new Error(String(cachedResult.error));
      error.statusCode = 502;
      throw error;
    }
    const chat = await runtime.client.getChatById(id);
    if (!chat?.isGroup || typeof chat.promoteParticipants !== "function") {
      const error = new Error("whatsapp_group_chat_required");
      error.statusCode = 400;
      throw error;
    }
    const result = await chat.promoteParticipants(participants);
    await appendEvent({
      type: "whatsapp_local_group_admins_promoted",
      accountId: normalized,
      chatId: id,
      participantIds: participants,
      result,
    }, env).catch(() => {});
    return { ok: true, accountId: normalized, chatId: id, participantIds: participants, result };
  } catch (error) {
    if (recoverableLocalWhatsAppRuntimeError(error)) {
      return recoverLocalWhatsAppAccountAfterGroupAdminError(normalized, error, env);
    }
    throw error;
  }
}

async function applyCachedLocalWhatsAppGroupAdminAction({ runtime = null, chatId = "", participantIds = [], promote = true } = {}) {
  const page = runtime?.client?.pupPage;
  if (!page || typeof page.evaluate !== "function") return null;
  return page.evaluate(async (groupId, requestedIds, promoteAction) => {
    const clean = (value) => String(value || "").trim();
    const serialized = (value) => clean(value?._serialized || value?.id?._serialized || value?.id || value);
    const digits = (value) => clean(value).replace(/[^\d]/g, "");
    const sameParticipant = (left, right) => {
      const a = clean(left).toLowerCase();
      const b = clean(right).toLowerCase();
      if (!a || !b) return false;
      if (a === b) return true;
      const ad = digits(a);
      const bd = digits(b);
      return Boolean(ad && bd && ad === bd);
    };
    const moduleRequire = window.require;
    if (typeof moduleRequire !== "function") return { ok: false, error: "whatsapp_web_require_unavailable" };
    const collections = moduleRequire("WAWebCollections");
    const widFactory = moduleRequire("WAWebWidFactory");
    const groupWid = widFactory.createWid(groupId);
    const chat = collections.Chat.get(groupWid) ||
      collections.Chat.get(groupId) ||
      await collections.Chat.find(groupWid).catch(() => null);
    if (!chat?.groupMetadata) return { ok: false, error: "whatsapp_group_chat_required" };
    const participants = chat.groupMetadata?.participants;
    if (!participants || typeof participants.get !== "function") return { ok: false, error: "whatsapp_group_participants_unavailable" };
    const serializedParticipants = typeof participants.serialize === "function" ? participants.serialize() : [];
    const found = [];
    const missing = [];
    for (const requested of requestedIds) {
      const requestedText = clean(requested);
      const requestedWid = (() => {
        try {
          return widFactory.createWid(requestedText);
        } catch {
          return null;
        }
      })();
      const candidateIds = [
        requestedText,
        serialized(requestedWid),
      ].filter(Boolean);
      let participant = candidateIds.map((candidate) => participants.get(candidate)).find(Boolean) || null;
      if (!participant) {
        const match = serializedParticipants.find((item) => candidateIds.some((candidate) => sameParticipant(serialized(item), candidate)));
        const matchId = serialized(match);
        if (matchId) participant = participants.get(matchId);
      }
      if (participant) {
        const participantId = serialized(participant);
        if (!found.some((item) => sameParticipant(serialized(item), participantId))) found.push(participant);
      } else {
        missing.push(requestedText);
      }
    }
    if (!found.length) return { ok: false, error: "whatsapp_admin_participants_not_found", missingParticipantIds: missing };
    const changes = promoteAction
      ? found.filter(participant => !participant.isAdmin && !participant.isSuperAdmin)
      : found;
    if (!changes.length) return {
      ok: true, status: 200, participantIds: found.map(serialized), missingParticipantIds: missing, alreadyApplied: true,
    };
    const action = moduleRequire("WAWebModifyParticipantsGroupAction");
    const fn = promoteAction ? action.promoteParticipants : action.demoteParticipants;
    const attempts = [
      { shape: "participant_models", values: changes },
      { shape: "participant_wids", values: changes.map((participant) => participant?.id).filter(Boolean) },
      { shape: "serialized_ids", values: changes.map((participant) => serialized(participant)).filter(Boolean) },
    ].filter((attempt) => attempt.values.length);
    let result = null;
    let shape = "";
    let lastError = null;
    const attemptErrors = [];
    for (const attempt of attempts) {
      try {
        result = await fn(chat, attempt.values);
        shape = attempt.shape;
        lastError = null;
        break;
      } catch (error) {
        lastError = error;
        attemptErrors.push({ shape: attempt.shape, error: clean(error?.message || error) });
      }
    }
    if (lastError) {
      return {
        ok: false,
        error: clean(lastError?.message || lastError) || "whatsapp_group_admin_action_failed",
        missingParticipantIds: missing,
        attemptErrors,
        foundShapes: found.map((participant) => ({
          id: serialized(participant),
          hasId: Boolean(participant?.id),
          idType: typeof participant?.id,
          keys: Object.keys(participant || {}).slice(0, 12),
        })),
      };
    }
    return {
      ok: true,
      status: 200,
      participantIds: found.map((participant) => serialized(participant)).filter(Boolean),
      missingParticipantIds: missing,
      shape,
      result,
    };
  }, chatId, participantIds, promote === true);
}

/**
 * @param {{ accountId?: string, chatId?: string, participantIds?: string[] | string, env?: Record<string, string | undefined> }} [options]
 */
export async function demoteLocalWhatsAppGroupParticipants({ accountId = "", chatId = "", participantIds = [], env = process.env } = {}) {
  const normalized = normalizeAccountId(accountId, env);
  const id = String(chatId || "").trim();
  const requestedParticipants = normalizeGroupParticipantIds(participantIds);
  if (!id) {
    const error = new Error("whatsapp_chat_id_required");
    error.statusCode = 400;
    throw error;
  }
  if (!isGroupChatId(id)) {
    const error = new Error("whatsapp_group_chat_required");
    error.statusCode = 400;
    throw error;
  }
  if (!requestedParticipants.length) {
    const error = new Error("whatsapp_admin_participants_required");
    error.statusCode = 400;
    throw error;
  }
  const { runtime, ready, staleReadyRuntime } = localWhatsAppOperationRuntime(normalized);
  if (!ready) {
    if (staleReadyRuntime) {
      return recoverLocalWhatsAppAccountAfterGroupAdminError(
        normalized,
        localWhatsAppNotReadyError("whatsapp_local_bridge_stale_runtime"),
        env,
      );
    }
    throw localWhatsAppNotReadyError();
  }
  const participants = await resolveWhatsAppParticipantAliases(runtime.client, requestedParticipants);
  try {
    const cachedResult = await applyCachedLocalWhatsAppGroupAdminAction({
      runtime,
      chatId: id,
      participantIds: participants,
      promote: false,
    });
    if (cachedResult?.ok) {
      await appendEvent({
        type: "whatsapp_local_group_admins_demoted",
        accountId: normalized,
        chatId: id,
        participantIds: cachedResult.participantIds || participants,
        result: cachedResult.result,
        source: "cached_group_metadata",
      }, env).catch(() => {});
      return { ok: true, accountId: normalized, chatId: id, participantIds: cachedResult.participantIds || participants, result: cachedResult.result };
    }
    if (cachedResult?.error) {
      await appendEvent({
        type: "whatsapp_local_group_admin_cached_attempt",
        accountId: normalized,
        chatId: id,
        participantIds: participants,
        error: String(cachedResult.error),
        missingParticipantIds: Array.isArray(cachedResult.missingParticipantIds) ? cachedResult.missingParticipantIds : [],
        attemptErrors: Array.isArray(cachedResult.attemptErrors) ? cachedResult.attemptErrors : [],
        foundShapes: Array.isArray(cachedResult.foundShapes) ? cachedResult.foundShapes : [],
      }, env).catch(() => {});
    }
    if (cachedResult?.error && !["whatsapp_web_require_unavailable", "whatsapp_group_chat_required", "whatsapp_group_participants_unavailable", "whatsapp_admin_participants_not_found"].includes(String(cachedResult.error))) {
      const error = new Error(String(cachedResult.error));
      error.statusCode = 502;
      throw error;
    }
    const chat = await runtime.client.getChatById(id);
    if (!chat?.isGroup || typeof chat.demoteParticipants !== "function") {
      const error = new Error("whatsapp_group_chat_required");
      error.statusCode = 400;
      throw error;
    }
    const result = await chat.demoteParticipants(participants);
    await appendEvent({
      type: "whatsapp_local_group_admins_demoted",
      accountId: normalized,
      chatId: id,
      participantIds: participants,
      result,
    }, env).catch(() => {});
    return { ok: true, accountId: normalized, chatId: id, participantIds: participants, result };
  } catch (error) {
    if (recoverableLocalWhatsAppRuntimeError(error)) {
      return recoverLocalWhatsAppAccountAfterGroupAdminError(normalized, error, env);
    }
    throw error;
  }
}

function recoverableLocalWhatsAppRuntimeError(error) {
  const reason = recoverableRuntimeReasonText(error);
  return localWhatsAppBareRRuntimeError(error) ||
    reason.includes("whatsapp_local_runtime_missing") ||
    reason.includes("whatsapp_local_bridge_stale_runtime") ||
    reason.includes("execution context was destroyed") ||
    reason.includes("context destroyed") ||
    reason.includes("browser has disconnected") ||
    reason.includes("page closed") ||
    reason.includes("target destroyed") ||
    reason.includes("detached frame") ||
    reason.includes("frame was detached") ||
    reason.includes("target closed") ||
    reason.includes("session closed") ||
    reason.includes("protocol error") ||
    reason.includes("before startcomms") ||
    reason.includes("singletonorthrowifuninitialized") ||
    reason.includes("deprecatedsendstanzaandreturnack") ||
    reason.includes("sendiq called before startcomms");
}

async function recoverLocalWhatsAppAccountAfterRuntimeError(accountId, error, env = process.env, options = {}) {
  if (scopedNativeWorker(env)) throw new Error("scoped_worker_operator_recovery_required");
  const normalized = String(accountId || "").trim();
  const eventPrefix = String(options.eventPrefix || "whatsapp_local_runtime_recovery");
  const reason = String(options.reason || "runtime_error");
  const retryMessage = String(options.retryMessage || "whatsapp_local_bridge_not_ready_recovered_after_runtime_error");
  const hooks = runtimeRecoveryHooksForTest || {};
  const restartAccount = hooks.restartAccount || restartRecoverableLocalWhatsAppAccount;
  const startAccount = hooks.startAccount || startLocalWhatsAppAccount;
  let recovery = localWhatsAppRuntimeRecoveryInFlight.get(normalized);
  if (!recovery) {
    recovery = (async () => {
      await appendEvent({
        type: `${eventPrefix}_start`,
        accountId: normalized,
        error: error?.message || String(error),
      }, env).catch(() => {});
      await restartAccount(normalized, env, { reason });
      const account = await startAccount(normalized, env, { showNotification: false });
      await appendEvent({
        type: `${eventPrefix}_started`,
        accountId: normalized,
        state: account?.state || "",
        ready: account?.ready === true,
      }, env).catch(() => {});
    })().finally(() => {
      if (localWhatsAppRuntimeRecoveryInFlight.get(normalized) === recovery) {
        localWhatsAppRuntimeRecoveryInFlight.delete(normalized);
      }
    });
    localWhatsAppRuntimeRecoveryInFlight.set(normalized, recovery);
  } else {
    await appendEvent({
      type: `${eventPrefix}_joined`,
      accountId: normalized,
      error: error?.message || String(error),
    }, env).catch(() => {});
  }
  await recovery;
  const retry = new Error(retryMessage);
  retry.statusCode = 503;
  retry.cause = error;
  throw retry;
}

async function recoverLocalWhatsAppAccountAfterSendError(accountId, error, env = process.env) {
  return recoverLocalWhatsAppAccountAfterRuntimeError(accountId, error, env, {
    eventPrefix: "whatsapp_local_send_runtime_recovery",
    reason: "send_runtime_error",
    retryMessage: "whatsapp_local_bridge_not_ready_recovered_after_send_runtime_error",
  });
}

async function recoverLocalWhatsAppAccountAfterChatCreateError(accountId, error, env = process.env) {
  return recoverLocalWhatsAppAccountAfterRuntimeError(accountId, error, env, {
    eventPrefix: "whatsapp_local_chat_create_runtime_recovery",
    reason: "chat_create_runtime_error",
    retryMessage: "whatsapp_local_bridge_not_ready_recovered_after_chat_create_runtime_error",
  });
}

async function recoverLocalWhatsAppAccountAfterGroupReadError(accountId, error, env = process.env) {
  return recoverLocalWhatsAppAccountAfterRuntimeError(accountId, error, env, {
    eventPrefix: "whatsapp_local_group_read_runtime_recovery",
    reason: "group_read_runtime_error",
    retryMessage: "whatsapp_local_bridge_not_ready_recovered_after_group_read_runtime_error",
  });
}

async function recoverLocalWhatsAppAccountAfterGroupParticipantAddError(accountId, error, env = process.env) {
  return recoverLocalWhatsAppAccountAfterRuntimeError(accountId, error, env, {
    eventPrefix: "whatsapp_local_group_participant_add_runtime_recovery",
    reason: "group_participant_add_runtime_error",
    retryMessage: "whatsapp_local_bridge_not_ready_recovered_after_group_participant_add_runtime_error",
  });
}

async function recoverLocalWhatsAppAccountAfterGroupAdminError(accountId, error, env = process.env) {
  return recoverLocalWhatsAppAccountAfterRuntimeError(accountId, error, env, {
    eventPrefix: "whatsapp_local_group_admin_runtime_recovery",
    reason: "group_admin_runtime_error",
    retryMessage: "whatsapp_local_bridge_not_ready_recovered_after_group_admin_runtime_error",
  });
}

function localWhatsAppOutboundAttachmentMaxBytes(env = process.env) {
  const parsed = Number(
    env.ORKESTR_WHATSAPP_LOCAL_BRIDGE_ATTACHMENT_MAX_BYTES ||
      env.ORKESTR_WHATSAPP_ATTACHMENT_MAX_BYTES ||
      env.ORKESTR_REMOTE_ARTIFACT_MAX_BYTES ||
      25 * 1024 * 1024,
  );
  return Number.isFinite(parsed) && parsed > 0 ? parsed : 25 * 1024 * 1024;
}

// Scoped native workers only: create an owner-only group through the worker's
// journaled, owner-authorized group creation (`groupCreate` config block).
export async function createLocalWhatsAppScopedGroup({ request = {}, env = process.env } = {}) {
  const scoped = scopedNativeWorker(env);
  if (!scoped) throw Object.assign(new Error("scoped_worker_required"), { statusCode: 403 });
  const selectedAccountId = await normalizeManagedAccountId(request.senderAccountId || request.accountId || scoped.accountId, env);
  const runtime = selectedAccountId ? runtimes.get(selectedAccountId) : null;
  const state = selectedAccountId ? accountStates.get(selectedAccountId) : null;
  if (!runtime?.client || !state?.ready || state?.runtimeUsable === false) {
    const error = new Error("whatsapp_local_bridge_not_ready");
    error.statusCode = 400;
    throw error;
  }
  return scoped.createGroup(selectedAccountId, runtime.client, request);
}

// Explicit one-message participant recovery. No account start/reconnect/history scan.
export async function recoverLocalWhatsAppScopedParticipantMessage({accountId = "", chatId = "", request = {}, env = process.env} = {}) {
  const scoped = scopedNativeWorker(env);
  if (!scoped) throw Object.assign(new Error("scoped_worker_required"), {statusCode: 403});
  const selectedAccountId = await normalizeManagedAccountId(accountId, env);
  const runtime = selectedAccountId ? runtimes.get(selectedAccountId) : null;
  const state = selectedAccountId ? accountStates.get(selectedAccountId) : null;
  if (!runtime?.client || !state?.ready || state?.runtimeUsable === false)
    throw Object.assign(new Error("whatsapp_local_bridge_not_ready"), {statusCode: 400});
  return scoped.recoverParticipantMessage(selectedAccountId, runtime.client, chatId, request);
}

// Scoped native workers only: send the full text of a long group reply as one
// Markdown document through the scoped transport's journaled send.
export async function sendLocalWhatsAppScopedDocument({ chatId = "", accountId = "", document = {}, env = process.env, scopedRequest = {} } = {}) {
  const scoped = scopedNativeWorker(env);
  if (!scoped) throw Object.assign(new Error("scoped_worker_required"), { statusCode: 403 });
  const selectedAccountId = await normalizeManagedAccountId(accountId, env);
  const runtime = selectedAccountId ? runtimes.get(selectedAccountId) : null;
  const state = selectedAccountId ? accountStates.get(selectedAccountId) : null;
  if (!runtime?.client || !state?.ready || state?.runtimeUsable === false) {
    const error = new Error("whatsapp_local_bridge_not_ready");
    error.statusCode = 400;
    throw error;
  }
  const MessageMedia = runtime.MessageMedia || (await loadBridgeDependencies()).whatsapp.MessageMedia;
  return scoped.sendDocument(selectedAccountId, runtime.client, chatId, document, scopedRequest,
    ({ mimetype, data, filename }) => new MessageMedia(mimetype, data, filename));
}

// Scoped native workers only: send a file the assistant attached to a group
// reply, read by the scoped transport from the thread's outbound snapshot.
export async function sendLocalWhatsAppScopedFile({ chatId = "", accountId = "", file = {}, env = process.env, scopedRequest = {} } = {}) {
  const scoped = scopedNativeWorker(env);
  if (!scoped) throw Object.assign(new Error("scoped_worker_required"), { statusCode: 403 });
  const selectedAccountId = await normalizeManagedAccountId(accountId, env);
  const runtime = selectedAccountId ? runtimes.get(selectedAccountId) : null;
  const state = selectedAccountId ? accountStates.get(selectedAccountId) : null;
  if (!runtime?.client || !state?.ready || state?.runtimeUsable === false) {
    const error = new Error("whatsapp_local_bridge_not_ready");
    error.statusCode = 400;
    throw error;
  }
  const MessageMedia = runtime.MessageMedia || (await loadBridgeDependencies()).whatsapp.MessageMedia;
  return scoped.sendFile(selectedAccountId, runtime.client, chatId, file, scopedRequest,
    ({ mimetype, data, filename }) => new MessageMedia(mimetype, data, filename));
}

/**
 * @param {{ chatId?: string, text?: string, accountId?: string, mentions?: string[], attachments?: Array<Record<string, unknown>>, env?: Record<string, string | undefined>, crossAccountEchoSuppression?: boolean, routeSentMessage?: boolean, scopedRequest?: Record<string, unknown> }} [options]
 */
export async function sendLocalWhatsAppMessage({ chatId = "", text = "", accountId = "", mentions = [], attachments = [], env = process.env, crossAccountEchoSuppression = true, routeSentMessage = false, scopedRequest = {} } = {}) {
  const selectedAccountId = accountId
    ? await normalizeManagedAccountId(accountId, env)
    : localWhatsAppAccountIdsForEnv(env).find((id) => {
        const state = accountStates.get(id);
        return state?.ready && state?.runtimeUsable !== false;
      });
  const runtime = selectedAccountId ? runtimes.get(selectedAccountId) : null;
  const state = selectedAccountId ? accountStates.get(selectedAccountId) : null;
  if (!runtime?.client || !state?.ready || state?.runtimeUsable === false) {
    const error = new Error("whatsapp_local_bridge_not_ready");
    error.statusCode = 400;
    throw error;
  }
  const scoped = scopedNativeWorker(env);
  if (scoped) {
    if (attachments.length || mentions.length || routeSentMessage) throw new Error("scoped_worker_text_only");
    return scoped.send(selectedAccountId, runtime.client, chatId, text, scopedRequest);
  }
  await stopLocalWhatsAppTyping({ accountId: selectedAccountId, chatId, env }).catch(() => {});
  const sent = [];
  const skipped = [];
  const routed = [];
  let resolvedMentions = [];
  let stage = "preflight";
  const normalizedAttachments = Array.isArray(attachments)
    ? attachments.map(attachment => ({ ...attachment, path: String(attachment?.path || "").trim() })) : [];
  const attachmentOutcomes = normalizedAttachments.map((_, index) => ({ index, outcome: "not_attempted" }));
  try {
    if (normalizedAttachments.length > 100) throw Object.assign(new Error("attachment_invalid"), { statusCode: 400, retryable: false });
    // Check the whole batch before sending its cover text. Do not silently skip files.
    for (const [index, attachment] of normalizedAttachments.entries()) {
      try {
        if (!attachment.path) throw new Error("attachment_invalid");
        const stat = await fs.stat(attachment.path);
        if (!stat.isFile()) throw new Error("attachment_invalid");
        if (stat.size > localWhatsAppOutboundAttachmentMaxBytes(env)) throw new Error("attachment_too_large");
        await fs.access(attachment.path, fs.constants.R_OK);
      } catch (error) { attachmentOutcomes[index].outcome = "failed_preflight"; throw error; }
    }
    stage = "send_text";
    const cleanText = String(text || "");
    if (cleanText.trim()) {
      resolvedMentions = await resolveWhatsAppMentionIds(runtime.client, mentions);
      const outboundText = renderWhatsAppMentionPlaceholders(cleanText, resolvedMentions);
      const routeOwnText = routeSentMessage === true;
      if (!routeOwnText) {
        rememberOutboundText(selectedAccountId, chatId, outboundText, env, { crossAccount: crossAccountEchoSuppression !== false });
      } else {
        outboundMessageTextKeys.delete(textKey(selectedAccountId, chatId, outboundText));
        outboundMessageTextKeys.delete(anyAccountTextKey(chatId, outboundText));
      }
      const message = await sendWhatsAppTextWithConfirmation({
        client: runtime.client,
        chatId,
        text: outboundText,
        mentions: resolvedMentions,
        env,
        allowUnconfirmed: state.chatOpsReady === false && state.runtimeUsable !== false,
        confirmationSkipReason: "chat_ops_degraded",
      });
      const messageId = serializedMessageId(message);
      if (routeOwnText) {
        const routableMessage = {
          ...message,
          id: message?.id || { _serialized: messageId },
          fromMe: true,
          to: message?.to || chatId,
          body: sentMessageText(message) || outboundText,
          timestamp: message?.timestamp || Math.floor(Date.now() / 1000),
        };
        const result = await handleInboundMessage(selectedAccountId, routableMessage, env, { client: runtime.client });
        routed.push({
          id: messageId,
          threadId: result?.routed?.threadId || "",
          messageId: result?.routed?.messageId || "",
          skipped: result?.skipped || result?.routed?.skipped || "",
          duplicate: result?.routed?.duplicate === true,
        });
      } else {
        rememberOutboundMessageId(messageId);
      }
      sent.push({
        id: messageId,
        kind: "text",
      });
    }
    if (normalizedAttachments.length) {
      stage = "prepare_media";
      const MessageMedia = runtime.MessageMedia || (await loadBridgeDependencies()).whatsapp.MessageMedia;
      const maxAttachmentBytes = localWhatsAppOutboundAttachmentMaxBytes(env);
      for (const [index, attachment] of normalizedAttachments.entries()) {
        stage = "prepare_media";
        const stat = await fs.stat(attachment.path);
        if (stat.size > maxAttachmentBytes) {
          throw new Error("attachment_too_large");
        }
        rememberOutboundAttachment(selectedAccountId, chatId, { ...attachment, size: stat.size }, env, {
          crossAccount: crossAccountEchoSuppression !== false,
        });
        const sourceMedia = MessageMedia.fromFilePath(attachment.path);
        const mimetype = String(attachment.mimetype || sourceMedia?.mimetype || "").toLowerCase();
        const extension = path.extname(attachment.path).toLowerCase();
        const sendMediaAsDocument = !(mimetype.startsWith("image/") || [".gif", ".jpeg", ".jpg", ".png", ".webp"].includes(extension));
        const media = sendMediaAsDocument
          ? sourceMedia
          : new MessageMedia(sourceMedia.mimetype, sourceMedia.data);
        // Await the provider's send result inside the existing bounded timeout.
        const sendOptions = { waitUntilMsgSent: true, ...(sendMediaAsDocument ? { sendMediaAsDocument: true } : {}) };
        const pendingAttachmentEcho = rememberPendingOutboundAttachmentEcho(
          selectedAccountId,
          chatId,
          sendMediaAsDocument ? "document" : "image",
        );
        let message;
        try {
          stage = "send_media";
          attachmentOutcomes[index].outcome = "uncertain";
          message = await withSendOperationTimeout(
            runtime.client.sendMessage(chatId, media, sendOptions),
            "whatsapp_send_media",
            env,
          );
        } catch (error) {
          forgetPendingOutboundAttachmentEcho(pendingAttachmentEcho);
          console.error(JSON.stringify(whatsappOperatorFailureDiagnostic(error, stage, [
            chatId, text, ...normalizedAttachments.flatMap(item => [item.path, item.filename]),
            ...Object.entries(env).filter(([key]) => /TOKEN|SECRET|PASSWORD|CREDENTIAL|API_KEY|ENCRYPTION_KEY/i.test(key)).map(([, value]) => value),
          ])));
          throw error;
        }
        const deliveredMessageId = serializedMessageId(message);
        // Record the id before settling, so an inbound message waiting on this
        // send can tell whether it is the echo.
        if (deliveredMessageId) rememberOutboundMessageId(deliveredMessageId);
        settlePendingOutboundAttachmentEcho(pendingAttachmentEcho, deliveredMessageId);
        stage = "confirm_media";
        if (!deliveredMessageId) throw new Error("media_ack_missing");
        attachmentOutcomes[index] = { index, outcome: "sent", id: deliveredMessageId };
        await rememberTransformedOutboundMediaEcho({
          accountId: selectedAccountId,
          chatId,
          attachment: { ...attachment, size: stat.size },
          deliveredMessageId,
          crossAccount: crossAccountEchoSuppression !== false,
          env,
        }).catch((error) => appendEvent({
          type: "whatsapp_transformed_media_echo_record_failed",
          chatId,
          accountId: selectedAccountId,
          mediaKind: "image",
          errorClass: "transformed_media_echo_record_failed",
        }, env).catch(() => {}));
        sent.push({
          id: String(deliveredMessageId || ""),
          kind: "attachment",
          index,
          path: attachment.path,
          filename: attachment.filename || path.basename(attachment.path),
          mimetype: attachment.mimetype || "",
        });
      }
    }
  } catch (error) {
    if (sent.length || attachmentOutcomes.some(entry => entry.outcome === "uncertain")) {
      const partial = new Error("whatsapp_partial_delivery");
      partial.statusCode = 409;
      partial.retryable = false;
      partial.cause = error;
      partial.partialDelivery = publicWhatsAppPartialDelivery({
        sent,
        attachments: attachmentOutcomes,
        failedKind: Array.isArray(attachments) && attachments.length ? "attachment" : "message",
        ...whatsappFailureEvidence(error, stage),
      });
      throw partial;
    }
    if (stage === "preflight" || stage === "prepare_media") {
      const evidence = whatsappFailureEvidence(error, stage);
      throw Object.assign(new Error(evidence.failureCode), { statusCode: 422, retryable: false, failureEvidence: evidence });
    }
    if (selectedAccountId && recoverableLocalWhatsAppRuntimeError(error)) {
      return recoverLocalWhatsAppAccountAfterSendError(selectedAccountId, error, env);
    }
    throw error;
  }
  if (!sent.length) {
    const error = new Error("whatsapp_message_text_or_attachment_required");
    error.statusCode = 400;
    throw error;
  }
  return {
    ok: true,
    id: sent.map((entry) => entry.id).find(Boolean) || "",
    ids: sent.map((entry) => entry.id).filter(Boolean),
    accountId: selectedAccountId,
    sent,
    ...(resolvedMentions.length ? { mentions: resolvedMentions } : {}),
    ...(skipped.length ? { skipped } : {}),
    ...(routed.length ? { routed } : {}),
  };
}

export async function sendLocalWhatsAppText(options = {}) {
  return sendLocalWhatsAppMessage(options);
}

/**
 * @param {{ accountId?: string, chatIds?: string[], concurrency?: number, env?: NodeJS.ProcessEnv }} options
 */
export async function getLocalWhatsAppGroupPictureAudit({ accountId = "", chatIds = [], concurrency = 3, env = process.env } = {}) {
  const normalized = normalizeAccountId(accountId, env);
  const runtime = runtimes.get(normalized);
  const state = accountStates.get(normalized) || defaultAccountState(normalized);
  if (!runtime?.client || !state.ready || state.chatOpsReady === false || state.runtimeUsable === false) {
    const error = new Error("whatsapp_local_bridge_not_ready");
    error.statusCode = 503;
    throw error;
  }
  let targetChatIds = chatIds.map((id) => String(id || "").trim()).filter(Boolean);
  if (!targetChatIds.length) {
    try {
      const liveChats = await runtime.client.getChats();
      targetChatIds = liveChats
        .filter((chat) => Boolean(chat?.isGroup) && /@g\.us$/i.test(String(chat?.id?._serialized || "")))
        .map((chat) => String(chat.id._serialized));
    } catch {
      const error = new Error("whatsapp_group_picture_audit_list_failed");
      error.statusCode = 503;
      throw error;
    }
  }
  const results = await auditLocalWhatsAppGroupPictures({ client: runtime.client, chatIds: targetChatIds, concurrency });
  return { ok: true, accountId: normalized, results };
}
