import "reflect-metadata";
import { execFile } from "node:child_process";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { NestFactory } from "@nestjs/core";
import { perfRequestLogMiddleware, startPerfHealthSampling, stopPerfRecording } from "../../../packages/core/src/perf-recorder.js";
import { timeBackgroundRun, timedBackgroundLoop } from "../../../packages/core/src/perf-loop-timing.js";
import type { INestApplication } from "@nestjs/common";
import type { NestExpressApplication } from "@nestjs/platform-express";
import { loadOverlayExecutorAdapters, recoverInterruptedExecutions } from "../../../packages/core/src/executors.js";
import { startAgentJobScheduler } from "../../../packages/core/src/agent-job-scheduler.js";
import { stopCodexJobClients } from "../../../packages/core/src/codex-job-client.js";
import { relayAgentJobNotifications } from "../../../packages/connectors/src/agent-job-notification-relay.js";
import { dispatchAgentJobNotifications } from "../../../packages/connectors/src/agent-job-notification-dispatcher.js";
import { installAgentJobProviderProbes } from "../../../packages/connectors/src/agent-job-provider-probes.js";
import {
  activateThreadInputDeliveryScheduler,
  closeThreadInputDeliveryScheduler,
  setThreadConnectorDeliverySignalHandler,
  setThreadInputDeliveryFailureHandler,
  syncPaneProgressForActiveLeases,
} from "../../../packages/core/src/runtime-leases.js";
import {
  setCodexAppServerMessageHandler,
  stopCodexAppServerClients,
} from "../../../packages/core/src/codex-app-server.js";
import {
  startConfiguredLocalWhatsAppAccounts,
  startLocalWhatsAppAccount,
  stopLocalWhatsAppBridge,
} from "../../../packages/connectors/src/whatsapp-local-bridge.js";
import { startPairedLocalWhatsAppAccounts } from "../../../packages/connectors/src/whatsapp-paired-accounts.js";
import { clearWhatsAppDeliveryIdleCache } from "../../../packages/connectors/src/whatsapp.js";
import { routeWhatsAppInbound } from "../../../packages/connectors/src/whatsapp.js";
import { startOwnerSelfChatPolling } from "../../../packages/connectors/src/whatsapp-owner-selfchat-runtime.js";
import { mailboxThreadDeliveryPumpIntervalMs, runMailboxDeliveryPump } from "../../../packages/connectors/src/mailbox-delivery-pump.js";
import { runThreadWatchPump, threadWatchPumpIntervalMs } from "../../../packages/core/src/thread-watch-pump.js";
import { ensureExistingWorkerWatches } from "../../../packages/core/src/thread-watches.js";
import { createBackgroundTasks } from "./background-tasks.js";
import { mcpEventDeliveryIntervalMs, runMcpEventDelivery } from "../../../packages/core/src/mcp-event-delivery.js";
import { mailboxVmRelayPumpIntervalMs, runVmMailboxRelayPump } from "../../../packages/connectors/src/mailbox-vm-relay.js";
import { migrateThreadMessageStore } from "../../../packages/storage/src/thread-message-registry.js";
import {
  createConnectorRuntimeSyncSignalHandler,
  whatsAppDeliveryFollowUpDelayMs,
} from "../../../packages/connectors/src/whatsapp-sync-signal.js";
import { ensureDataDirs } from "../../../packages/storage/src/paths.js";
import { cleanupStaleStateFiles } from "../../../packages/storage/src/state-file-cleanup.js";
import {
  recoverInboundAttachmentStartupOrphans,
  sweepInboundAttachmentQuarantine,
} from "../../../packages/core/src/inbound-attachment-quarantine.js";
import { inboundAttachmentCleanupIntervalMs, inboundAttachmentUploadPolicy } from "../../../packages/core/src/inbound-attachment-config.js";
import { sweepBridgeUploads } from "../../../packages/core/src/thread-bridge-uploads.js";
import { snapshotEnvironment } from "../../../packages/storage/src/test-storage-isolation.js";
import { authorizeHttpRequest } from "../../../packages/core/src/security.js";
import { getThreadForPrincipal, listThreads } from "../../../packages/core/src/threads.js";
import { isAdminPrincipal } from "../../../packages/core/src/policy.js";
import {
  createMetricsHandler,
  createObservabilityMiddleware,
  metricsRequestAllowed,
} from "../../../packages/core/src/observability.js";
import { AppModule } from "./app.module.js";
import { startBrokerClientHeartbeat } from "./broker-client-heartbeat.js";
import { attachBrokerInstanceAppProxyUpgrade, registerBrokerInstanceAppProxy } from "./broker-instance-app-proxy.js";
import { attachCanonicalAppGatewayUpgrade, preflightCanonicalAppRequest, registerCanonicalAppGateway } from "./canonical-app-gateway.js";
import {
  attachHostBoundaryUpgrade,
  enforceHostBoundaryRequest,
  rejectUnknownHostBoundaryRequest,
  sanitizeForwardedHostHeaders,
} from "./host-boundaries.js";
import { JsonErrorFilter } from "./common/json-error.filter.js";
import { attachDesktopProxyUpgrade, registerDesktopProxy } from "./desktop-proxy.js";
import { attachTenantVmDesktopProxyUpgrade, registerTenantVmDesktopProxy } from "./tenant-vm-desktop-proxy.js";
import { registerStaticFallback } from "./static-fallback.js";
import { preflightPublicAppRequest } from "./public-app-gateway.js";
import { registerLegacyInstanceRedirects } from "./legacy-instance-redirects.js";
import { attachThreadStreamUpgrade } from "./thread-stream.js";
import { applyTrustedOperatorProxy, attachTrustedOperatorProxyUpgrade } from "./trusted-operator-proxy.js";
import { reportServerError } from "./watcher-reporting.js";
import {
  createRuntimeWhatsAppSyncRunner,
  createWhatsAppDeliveryScheduler,
  paneProgressMonitorIntervalMs,
  recoverAfterStartup,
  runtimeMonitorIntervalMs,
  runTimerLoop,
  scheduleStartupRecovery,
  startupRecoveryDelayMs,
  timerLoopIntervalMs,
} from "./server-runtime-sync.js";
import { recordServerShutdown } from "./server-lifecycle.js";
import { trackUpgradedSockets } from "./http-server-lifecycle.js";
import { mobileJsonBodyParser } from "./mobile-json-body.js";
import { sweepExpiredSecretLinks } from "../../../packages/core/src/secret-links.js";
import { secretLinkFormBodyParser } from "./modules/secret-links/secret-link-pages.js";
import { vaultImportJsonBodyParser } from "./modules/vault/vault-import-body.js";

export {
  paneProgressMonitorIntervalMs,
  recoverAfterStartup,
  runtimeMonitorIntervalMs,
  startupRecoveryDelayMs,
};

function whatsappDeliveryPollIntervalMs(env = process.env) {
  const parsed = Number(env.ORKESTR_WHATSAPP_DELIVERY_POLL_INTERVAL_MS || 10000);
  return Number.isFinite(parsed) ? Math.max(5000, Math.floor(parsed)) : 10000;
}

export async function createApp(): Promise<INestApplication> {
  const app = await NestFactory.create<NestExpressApplication>(AppModule, { logger: false, rawBody: true });
  app.use((request: any, response: any, next: any) => {
    const pathname = String(request?.originalUrl || request?.url || "").split("?")[0];
    if (
      request?.method === "POST" &&
      /^\/api\/threads\/[^/]+\/uploads$/.test(pathname) &&
      inboundAttachmentUploadPolicy(process.env).required
    ) {
      return response.status(409).json({ error: "inbound_upload_encryption_required" });
    }
    return next();
  });
  // Static fallback routes are registered before Nest initializes its default
  // parsers. Register the small form parser explicitly so the public instance
  // entry POST can resolve the submitted name/reference in the live server.
  // One-time secret request links accept up to 16 KiB values (URL-encoded).
  app.use("/s", secretLinkFormBodyParser());
  app.useBodyParser("urlencoded", { extended: false, limit: "8kb" });
  // Mobile proofs bind the exact JSON payload before authentication. Scope the
  // early parser to the direct mobile API so broker/canonical proxy requests
  // retain their unread streams for forwarding.
  app.use("/api/mobile", mobileJsonBodyParser());
  app.use((request, response, next) => {
    sanitizeForwardedHostHeaders(request, process.env);
    applyTrustedOperatorProxy(request, process.env);
    if (rejectUnknownHostBoundaryRequest(request, response, process.env)) return;
    next();
  });
  app.use(createObservabilityMiddleware(process.env));
  app.use(perfRequestLogMiddleware(process.env));
  app.use((request, response, next) => {
    const route = String((request as any)?.originalUrl || (request as any)?.url || "").split("?")[0];
    if (route !== "/metrics" && route !== "/api/metrics") return next();
    const allowed = metricsRequestAllowed(request, process.env);
    if (!allowed.ok) {
      return response
        .status(allowed.statusCode || 403)
        .type("application/json")
        .send(JSON.stringify({ ok: false, error: allowed.error || "metrics_forbidden" }));
    }
    return createMetricsHandler(process.env)(request, response);
  });
  app.use((_request, response, next) => {
    response.setHeader("cache-control", "no-store");
    next();
  });
  app.use(async (request, response, next) => {
    try {
      const result = await authorizeHttpRequest(request);
      if (result.ok) {
        (request as any).orkestrPrincipal = result.principal;
        (request as any).orkestrSecuritySession = result.session || null;
        (request as any).orkestrAnonymous = (result as any).anonymous === true;
        (request as any).orkestrMachineAuth = (result as any).machineAuth || null;
        (request as any).orkestrMachineAuthContext = (result as any).machineAuthContext || null;
        (request as any).orkestrDesktopShare = (result as any).desktopShare || null;
        (request as any).orkestrDesktopShareAttempt = (result as any).desktopShareAttempt || null;
        const canonicalPreflight = await preflightCanonicalAppRequest(request);
        if (!canonicalPreflight.ok) {
          return response.status(404).type("text/plain; charset=utf-8").send("not found");
        }
        const publicAppPreflight = await preflightPublicAppRequest(request);
        if (!publicAppPreflight.ok) {
          return response.status(404).type("text/plain; charset=utf-8").send("not found");
        }
        if (publicAppPreflight.loginPath) {
          return response
            .status(302)
            .header("cache-control", "no-store")
            .header("location", publicAppPreflight.loginPath)
            .send("Redirecting to sign in.");
        }
        if (await enforceHostBoundaryRequest(request, response, process.env)) return;
        const scopedShareAuth = authorizeScopedShareSessionRequest(request, result.session || null);
        if (!scopedShareAuth.ok) {
          return response
            .status(scopedShareAuth.statusCode || 403)
            .type("application/json")
            .send(JSON.stringify({ ok: false, error: scopedShareAuth.error || "forbidden" }));
        }
        const authIntentAuth = authorizeAuthIntentSessionRequest(request, result.session || null);
        if (!authIntentAuth.ok) {
          return response
            .status(authIntentAuth.statusCode || 403)
            .type("application/json")
            .send(JSON.stringify({ ok: false, error: authIntentAuth.error || "forbidden" }));
        }
        const resourceAuth = await authorizeThreadResourceRequest(request, result.principal);
        if (!resourceAuth.ok) {
          return response
            .status(resourceAuth.statusCode || 403)
            .type("application/json")
            .send(JSON.stringify({ ok: false, error: resourceAuth.error || "forbidden" }));
        }
        const connectorAuth = authorizeConnectorResourceRequest(request, result.principal);
        if (!connectorAuth.ok) {
          return response
            .status(connectorAuth.statusCode || 403)
            .type("application/json")
            .send(JSON.stringify({ ok: false, error: connectorAuth.error || "forbidden" }));
        }
        const controlPlaneAuth = authorizeControlPlaneRequest(request, result.principal);
        if (!controlPlaneAuth.ok) {
          return response
            .status(controlPlaneAuth.statusCode || 403)
            .type("application/json")
            .send(JSON.stringify({ ok: false, error: controlPlaneAuth.error || "forbidden" }));
        }
        return next();
      }
      const authResult = result as any;
      const payload: Record<string, unknown> = {
        ok: false,
        error: result.error || "unauthorized",
        security: result.status,
      };
      if (authResult.machineAuth) payload.machineAuth = authResult.machineAuth;
      if (authResult.routingFailure) payload.routingFailure = authResult.routingFailure;
      return response
        .status(result.statusCode || 401)
        .type("application/json")
        .send(JSON.stringify(payload));
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      reportServerError(process.env, {
        source: "server.http.auth",
        code: "http_auth_unhandled",
        message,
        error,
        method: String((request as any)?.method || ""),
        route: String((request as any)?.originalUrl || (request as any)?.url || ""),
      });
      return response
        .status(500)
        .type("application/json")
        .send(JSON.stringify({ ok: false, error: message }));
    }
  });
  // Vault imports carry up to 2 MB of CSV/otpauth text (JSON-escaped). Parsed
  // only after authentication so anonymous clients cannot make the server
  // buffer and parse multi-megabyte bodies.
  app.use("/api/vault/import", vaultImportJsonBodyParser());
  app.useGlobalFilters(new JsonErrorFilter(({ exception, statusCode, message, request }) => {
    reportServerError(process.env, {
      source: "server.http.exception",
      code: "http_exception_unhandled",
      message,
      error: exception,
      method: String((request as any)?.method || ""),
      route: String((request as any)?.originalUrl || (request as any)?.url || ""),
      statusCode,
    });
  }));
  return app;
}

function authorizeScopedShareSessionRequest(request: any, session: any) {
  if (!session?.shareId) return { ok: true };
  const method = String(request?.method || "GET").toUpperCase();
  const parts = routePartsFromApiRequest(request);
  if (parts[0] !== "api") return { ok: true };
  if (whatsappRepairRouteAllowed(method, parts)) return { ok: true };
  if (desktopShareRouteAllowed(method, parts)) return { ok: true };
  const [surface] = parts.slice(1).map((part) => part.toLowerCase());
  if (surface === "version" && method === "GET") return { ok: true };
  if (surface === "setup" && parts[2]?.toLowerCase() === "status" && method === "GET") return { ok: true };
  if (surface !== "shared-apps") return { ok: false, statusCode: 403, error: "shared_app_session_scope_denied" };
  const route = sharedAppApiRoute(parts);
  if (!route) return { ok: false, statusCode: 403, error: "shared_app_session_scope_denied" };
  // Let shared-app controllers decide whether the current share session matches
  // the requested share. A stale share cookie for another shared URL should show
  // the pairing UI, not hard-fail the page before it can recover.
  return { ok: true };
}

function authorizeAuthIntentSessionRequest(request: any, session: any) {
  if (!session?.id || session?.shareId) return { ok: true };
  const allowedActions = Array.isArray(session.allowedActions) ? session.allowedActions : [];
  if (!allowedActions.some((action: string) => String(action || "").startsWith("orkestr_auth."))) return { ok: true };
  const method = String(request?.method || "GET").toUpperCase();
  const url = requestPolicyUrl(request).split("?")[0];
  const parts = routePartsFromApiRequest(request);
  if (/^\/review\/google\/[^/]+(?:\/|$)/.test(url)) return { ok: true };
  if (method === "GET" && (url === "/connect/google" || url === "/connect/google/start" || /^\/connect\/google\/review\/[^/]+\/[^/]+$/.test(url))) return { ok: true };
  if (method === "GET" && url === "/oauth/gmail/callback") return { ok: true };
  if (method === "GET" && url === "/setup/pairing") return { ok: true };
  if (method === "GET" && url === "/api/setup/security/session-scope") return { ok: true };
  if (method === "GET" && isStaticAssetRequestPath(url)) return { ok: true };
  if (whatsappRepairRouteAllowed(method, parts)) return { ok: true };
  if (desktopShareRouteAllowed(method, parts)) return { ok: true };
  const brokerAppAuth = authorizeAuthIntentBrokerAppRequest(request, session, parts);
  if (brokerAppAuth.matched) return brokerAppAuth;
  if (parts[0] !== "api") return { ok: false, statusCode: 403, error: "auth_intent_session_scope_denied" };
  const [surface, second, third, fourth] = parts.slice(1).map((part) => part.toLowerCase());
  if (method === "GET" && ["health", "ready", "version"].includes(surface)) return { ok: true };
  if (method === "GET" && surface === "setup" && second === "status") return { ok: true };
  if (
    surface === "setup" &&
    second === "security" &&
    (
      (method === "GET" && third === "challenges" && Boolean(fourth)) ||
      (method === "POST" && ["challenge", "challenges", "pair"].includes(third || ""))
    )
  ) return { ok: true };
  return { ok: false, statusCode: 403, error: "auth_intent_session_scope_denied" };
}

function authorizeAuthIntentBrokerAppRequest(request: any, session: any, parts: string[]) {
  const mounted = parts[0] !== "i" && parts[1] === "app";
  if (!mounted && (parts[0] !== "i" || !parts[1] || parts[2] !== "app")) return { matched: false, ok: false };
  const method = String(request?.method || "GET").toUpperCase();
  const instanceId = String(mounted ? parts[0] : parts[1] || "").trim();
  const rest = parts.slice(mounted ? 2 : 3);
  if (desktopShareRouteAllowed(method, rest)) return { matched: true, ok: true };
  const googleConnectEntry = googleConnectConnectorEntryRequest(request, instanceId, method, rest);
  if (!session?.instanceId || instanceId !== String(session.instanceId || "").trim()) {
    if (googleConnectEntry.ok) return { matched: true, ok: true };
    return { matched: true, ok: false, statusCode: 403, error: "auth_intent_session_scope_denied" };
  }
  if (googleConnectEntry.ok && !authIntentGoogleConnectActionMatches(session, googleConnectEntry.connectId)) {
    return { matched: true, ok: true };
  }
  const restPath = `/${rest.join("/")}`;
  if (method === "GET" && isStaticAssetRequestPath(restPath)) return { matched: true, ok: true };
  if (authIntentConnectorAppRouteAllowed(request, session, instanceId, method, rest)) return { matched: true, ok: true };
  if (authIntentBrokerAppApiRouteAllowed(method, rest, session)) return { matched: true, ok: true };
  return { matched: true, ok: false, statusCode: 403, error: "auth_intent_session_scope_denied" };
}

function googleConnectConnectorEntryRequest(request: any, instanceId: string, method: string, rest: string[]) {
  if (method !== "GET") return { ok: false, connectId: "" };
  if (rest.length !== 2 || rest[0]?.toLowerCase() !== "connectors") return { ok: false, connectId: "" };
  const service = String(rest[1] || "").trim().toLowerCase();
  if (service !== "gmail") return { ok: false, connectId: "" };
  const params = new URL(requestPolicyUrl(request), "http://localhost").searchParams;
  if (params.get("mcp") !== "tools/call") return { ok: false, connectId: "" };
  if (params.get("tool") !== "orkestr_auth") return { ok: false, connectId: "" };
  if (params.get("service") !== service) return { ok: false, connectId: "" };
  if (params.get("provider") !== "google_workspace") return { ok: false, connectId: "" };
  if (params.get("action") !== "connect") return { ok: false, connectId: "" };
  if (params.get("instance_id") !== instanceId) return { ok: false, connectId: "" };
  return { ok: true, connectId: String(params.get("connect") || params.get("connect_id") || "").trim() };
}

function authIntentGoogleConnectActionMatches(session: any, connectId = "") {
  const allowedActions = Array.isArray(session?.allowedActions) ? session.allowedActions : [];
  const id = String(connectId || "").trim();
  if (!id) return allowedActions.some((action: string) => /^orkestr_auth\.google\.connect(?::|$)/.test(String(action || "")));
  if (allowedActions.includes(`orkestr_auth.google.connect:${id}`)) return true;
  const intent = session?.authIntent && typeof session.authIntent === "object" ? session.authIntent : {};
  return allowedActions.includes("orkestr_auth.google.connect") && !String(intent.connectId || "").trim();
}

function authIntentConnectorAppRouteAllowed(request: any, session: any, instanceId: string, method: string, rest: string[]) {
  const googleConnectEntry = googleConnectConnectorEntryRequest(request, instanceId, method, rest);
  if (!googleConnectEntry.ok) return false;
  const intent = session?.authIntent && typeof session.authIntent === "object" ? session.authIntent : {};
  const intentService = String(intent.service || "").trim().toLowerCase();
  if (intentService && intentService !== "gmail") return false;
  return authIntentGoogleConnectActionMatches(session, googleConnectEntry.connectId);
}

function authIntentAllowsGoogleConnect(session: any): boolean {
  const intent = session?.authIntent && typeof session.authIntent === "object" ? session.authIntent : {};
  const allowedActions = Array.isArray(session?.allowedActions) ? session.allowedActions : [];
  return String(intent.service || "").trim().toLowerCase() === "gmail" &&
    String(intent.provider || "").trim().toLowerCase() === "google_workspace" &&
    String(intent.action || "").trim().toLowerCase() === "connect" &&
    allowedActions.some((action: string) => /^orkestr_auth\.google\.connect(?::|$)/.test(String(action || "")));
}

function authIntentBrokerAppApiRouteAllowed(method: string, rest: string[], session: any) {
  if (rest[0]?.toLowerCase() !== "api") return false;
  const [surface, second, third, fourth] = rest.slice(1).map((part) => part.toLowerCase());
  if (method === "GET" && ["health", "ready", "version"].includes(surface)) return true;
  if (method === "GET" && surface === "setup" && second === "status") return true;
  if (method === "GET" && surface === "users" && second === "me") return true;
  // ORK-512: the parent answers GET start with 405; POST intent/start run the
  // one-time intent flow in broker-google-workspace-oauth.ts.
  if (["GET", "POST"].includes(method) && surface === "connectors" && second === "gmail" && third === "oauth" && ["start", "intent"].includes(fourth || "")) {
    return authIntentAllowsGoogleConnect(session);
  }
  if (surface === "connectors" && second === "gmail" && third === "accounts") {
    if (method === "GET" && !fourth) return authIntentAllowsGoogleConnect(session);
    if (["PATCH", "DELETE"].includes(method) && Boolean(fourth)) return authIntentAllowsGoogleConnect(session);
  }
  if (method === "DELETE" && surface === "connectors" && second === "gmail" && third === "auth") {
    return authIntentAllowsGoogleConnect(session);
  }
  return false;
}

function isStaticAssetRequestPath(url: string) {
  if (url === "/favicon.ico" || url === "/manifest.webmanifest") return true;
  if (url.startsWith("/assets/") || url.startsWith("/media/")) return true;
  return /^\/[^/]+\.(?:css|js|mjs|map|ico|png|jpg|jpeg|svg|webp|woff|woff2)$/.test(url);
}

function sharedAppApiRoute(parts: string[]) {
  if (parts[0] !== "api" || parts[1] !== "shared-apps" || parts[2] !== "i" || parts[4] !== "a" || parts[6] !== "s") return null;
  return {
    instanceId: parts[3] || "",
    appSlug: parts[5] || "",
    shareToken: parts[7] || "",
  };
}

function desktopShareApiRouteAllowed(method: string, parts: string[]) {
  if (method !== "GET" || parts[0] !== "api") return false;
  const normalized = parts.map((part) => part.toLowerCase());
  if (normalized[1] === "desktop-shares" && parts[2] && ["open", "status"].includes(normalized[3] || "")) return true;
  return normalized[1] === "tenant-vms" &&
    Boolean(parts[2]) &&
    normalized[3] === "desktop-shares" &&
    Boolean(parts[4]) &&
    ["open", "status"].includes(normalized[5] || "");
}

function desktopShareRouteAllowed(method: string, parts: string[]) {
  if (method !== "GET") return false;
  if (desktopShareApiRouteAllowed(method, parts)) return true;
  const normalized = parts.map((part) => part.toLowerCase());
  if (normalized[0] === "desktop-share" && parts[1]) return true;
  if (normalized[0] === "desktop" && parts[1]) return true;
  return normalized[0] === "tenant-vms" &&
    Boolean(parts[1]) &&
    normalized[2] === "desktop" &&
    Boolean(parts[3]);
}

function authorizeConnectorResourceRequest(request: any, principal: any) {
  const route = connectorRouteFromApiRequest(request);
  if (!route) return { ok: true };
  if (isPublicConnectorRoute(route)) return { ok: true };
  if (isWhatsAppRepairConnectorRoute(route)) return { ok: true };
  if (isAdminPrincipal(principal)) return { ok: true };
  if (isUserConnectorRoute(route)) return { ok: true };
  return { ok: false, statusCode: 403, error: "connector_admin_required" };
}

function connectorRouteFromApiRequest(request: any) {
  const url = requestPolicyUrl(request).split("?")[0];
  const parts = url.split("/").filter(Boolean);
  if (parts[0] !== "api" || parts[1] !== "connectors") return null;
  return {
    method: String(request?.method || "GET").toUpperCase(),
    connector: String(parts[2] || "").trim().toLowerCase(),
    action: parts.slice(3).map((part) => String(part || "").trim().toLowerCase()),
  };
}

function isPublicConnectorRoute(route: { method: string; connector: string; action: string[] }) {
  return route.method === "POST" &&
    route.connector === "whatsapp" &&
    route.action.length === 1 &&
    ["inbound", "inbound-media"].includes(route.action[0]);
}

function isWhatsAppRepairConnectorRoute(route: { method: string; connector: string; action: string[] }) {
  return route.connector === "whatsapp" &&
    route.action[0] === "bridge" &&
    route.action[1] === "repair" &&
    (
      (route.method === "GET" && route.action.length === 2) ||
      (route.method === "POST" && route.action.length === 3 && route.action[2] === "send-email")
    );
}

function whatsappRepairRouteAllowed(method: string, parts: string[]) {
  const [api, connectors, whatsapp] = parts.slice(0, 3).map((part) => String(part || "").trim().toLowerCase());
  if (api !== "api" || connectors !== "connectors" || whatsapp !== "whatsapp") return false;
  return isWhatsAppRepairConnectorRoute({
    method,
    connector: "whatsapp",
    action: parts.slice(3).map((part) => String(part || "").trim().toLowerCase()),
  });
}

function isUserConnectorRoute(route: { method: string; connector: string; action: string[] }) {
  if (route.connector === "gmail") {
    if (route.method === "GET" && route.action.length === 2 && route.action[0] === "oauth" && route.action[1] === "start") return true;
    if (route.action[0] === "accounts") {
      if (route.method === "GET" && route.action.length === 1) return true;
      if (["PATCH", "DELETE"].includes(route.method) && route.action.length === 2) return true;
    }
    if (route.method === "DELETE" && route.action.length === 1 && route.action[0] === "auth") return true;
    if (route.method === "GET" && route.action[0] === "messages" && route.action.length <= 2) return true;
    if (route.method === "POST" && route.action.length === 1 && route.action[0] === "test") return true;
  }
  if (route.connector === "outlook") {
    if (route.method === "POST" && route.action.length === 2 && route.action[0] === "oauth" && ["start", "poll"].includes(route.action[1])) return true;
    if (route.method === "POST" && route.action.length === 1 && route.action[0] === "test") return true;
  }
  if (route.connector === "whatsapp") {
    if (route.action[0] !== "accounts") return false;
    if (route.method === "GET" && route.action.length === 1) return true;
    if (route.method === "POST" && route.action.length === 1) return true;
    if ((route.method === "PUT" || route.method === "DELETE") && route.action.length === 2) return true;
    if (route.method === "GET" && route.action.length === 3 && ["status", "qr.svg"].includes(route.action[2])) return true;
    if (route.method === "POST" && route.action.length === 3 && ["pairing-session", "reconnect", "disconnect"].includes(route.action[2])) return true;
  }
  return false;
}

function routePartsFromApiRequest(request: any) {
  const url = requestPolicyUrl(request).split("?")[0];
  return url.split("/").filter(Boolean).map((part) => {
    try {
      return decodeURIComponent(part).trim();
    } catch {
      return String(part || "").trim();
    }
  });
}

function authorizeControlPlaneRequest(request: any, principal: any) {
  if (isAdminPrincipal(principal)) return { ok: true };
  const method = String(request?.method || "GET").toUpperCase();
  const parts = routePartsFromApiRequest(request);
  if (parts[0] !== "api") return { ok: true };
  const [surface, second, third, fourth] = parts.slice(1).map((part) => part.toLowerCase());

  if (surface === "codex") return { ok: false, statusCode: 403, error: "control_plane_admin_required" };
  if (desktopShareRouteAllowed(method, parts)) return { ok: true };
  if (surface === "users") {
    if (second === "me" && (!third || ["skills", "credit-usage", "support", "onboarding"].includes(third))) return { ok: true };
    if (third === "skills" || third === "credit-usage" || third === "onboarding") return { ok: true };
    return { ok: false, statusCode: 403, error: "control_plane_admin_required" };
  }
  if (surface === "tenant-vms" || surface === "tenant-slices") return { ok: false, statusCode: 403, error: "control_plane_admin_required" };
  if (surface === "agents" || surface === "executors" || surface === "executions") {
    return { ok: false, statusCode: 403, error: "control_plane_admin_required" };
  }
  if (surface === "runtime-leases") return { ok: false, statusCode: 403, error: "control_plane_admin_required" };
  if (surface === "settings") return { ok: false, statusCode: 403, error: "control_plane_admin_required" };
  if (surface === "system" && !["workspace-folders", "files"].includes(second || "")) {
    return { ok: false, statusCode: 403, error: "control_plane_admin_required" };
  }
  if (surface === "setup" && second === "security") {
    const bootstrapChallenge =
      method === "POST" &&
      third &&
      ["challenge", "challenges"].includes(third) &&
      !fourth;
    const challengeStatus =
      method === "GET" &&
      third === "challenges" &&
      Boolean(fourth);
    const pair =
      method === "POST" &&
      third === "pair";
    const status =
      method === "GET" &&
      third === "status";
    const sessionScope =
      method === "GET" &&
      third === "session-scope";
    if (bootstrapChallenge || challengeStatus || pair || status || sessionScope) return { ok: true };
    return { ok: false, statusCode: 403, error: "control_plane_admin_required" };
  }
  if (surface === "setup" && second === "demo-preferences") return { ok: true };
  if (surface === "setup" && second === "backup") {
    return { ok: false, statusCode: 403, error: "control_plane_admin_required" };
  }
  return { ok: true };
}

async function authorizeThreadResourceRequest(request: any, principal: any) {
  const threadId = threadIdFromApiRequest(request);
  if (!threadId) return { ok: true };
  try {
    const ambiguity = await ambiguousThreadRoute(threadId);
    if (ambiguity) return { ok: false, statusCode: 409, error: "ambiguous_thread_name_use_id" };
    const thread = await getThreadForPrincipal(threadId, principal);
    if (!thread) return { ok: false, statusCode: 404, error: "thread_not_found" };
    return { ok: true };
  } catch (error: any) {
    return {
      ok: false,
      statusCode: error?.statusCode || 403,
      error: error?.message || "forbidden",
    };
  }
}

async function ambiguousThreadRoute(threadId: string) {
  const threads = await listThreads().catch(() => []);
  const matches = threads.filter((thread: any) => thread.id === threadId || thread.name === threadId || thread.bindingName === threadId);
  if (matches.length < 2) return false;
  return !matches.some((thread: any) => thread.id === threadId);
}

function threadIdFromApiRequest(request: any) {
  const url = requestPolicyUrl(request).split("?")[0];
  const parts = url.split("/").filter(Boolean);
  if (parts[0] !== "api" || parts[1] !== "threads") return "";
  let id = "";
  try {
    id = parts[2] ? decodeURIComponent(parts[2]) : "";
  } catch {
    id = parts[2] || "";
  }
  if (!id || id === "summary") return "";
  return id;
}

function requestPolicyUrl(request: any): string {
  return String(request?.orkestrPolicyUrl || request?.originalUrl || request?.url || "/");
}

export async function startServer({ port = 19812, host = "127.0.0.1", openBrowser = false, env = process.env } = {}) {
  const serverEnv = snapshotEnvironment(env);
  await ensureDataDirs(serverEnv);
  await recoverInboundAttachmentStartupOrphans(serverEnv);
  // Abandoned thread-bridge upload staging (expired, revoked grant, encryption now on).
  await sweepBridgeUploads(serverEnv).catch((error) => {
    reportServerError(serverEnv, { source: "server.bridgeUploadSweep", code: "bridge_upload_sweep_failed", message: error?.message || String(error), error });
  });
  activateThreadInputDeliveryScheduler(serverEnv);
  await migrateThreadMessageStore(serverEnv);
  if (serverEnv.ORKESTR_RECOVER_RUNNING_ON_START !== "0") {
    await recoverInterruptedExecutions(serverEnv);
  }
  await loadOverlayExecutorAdapters(serverEnv);
  await startConfiguredLocalWhatsAppAccounts(serverEnv).catch((error) => {
    reportServerError(serverEnv, {
      source: "server.start.whatsapp",
      code: "whatsapp_start_failed",
      message: error?.message || String(error),
      error,
    });
  });
  // Self-hosted installs: reconnect accounts that were paired before a restart.
  await startPairedLocalWhatsAppAccounts(serverEnv, { startAccount: startLocalWhatsAppAccount }).catch((error) => {
    reportServerError(serverEnv, {
      source: "server.start.whatsapp_paired",
      code: "whatsapp_paired_start_failed",
      message: error?.message || String(error),
      error,
    });
  });
  const app = await createApp();
  startPerfHealthSampling(serverEnv);
  const runRuntimeSync = timedBackgroundLoop("runtime_sync", createRuntimeWhatsAppSyncRunner(serverEnv));
  // Every unawaited background run is tracked so close() can wait for it.
  const background = createBackgroundTasks();
  background.track(cleanupStaleStateFiles(serverEnv)).catch((error) => {
    reportServerError(serverEnv, {
      source: "server.stateFileCleanup",
      code: "state_file_cleanup_failed",
      message: error?.message || String(error),
      error,
    });
  });

  const timer = setInterval(() => {
    background.track(timeBackgroundRun("timer_loop", () => runTimerLoop(serverEnv, runRuntimeSync))).catch((error) => {
      reportServerError(serverEnv, {
        source: "server.timerLoop",
        code: "timer_loop_failed",
        message: error?.message || String(error),
        error,
      });
    });
  }, timerLoopIntervalMs());

  const runtimeMonitor = setInterval(() => {
    background.track(runRuntimeSync()).catch((error) => {
      reportServerError(serverEnv, {
        source: "server.runtimeMonitor",
        code: "runtime_monitor_failed",
        message: error?.message || String(error),
        error,
      });
    });
  }, runtimeMonitorIntervalMs());

  const paneProgressMonitor = setInterval(() => {
    background.track(timeBackgroundRun("pane_progress", () => syncPaneProgressForActiveLeases(serverEnv))).catch((error) => {
      reportServerError(serverEnv, {
        source: "server.paneProgress",
        code: "pane_progress_sync_failed",
        message: error?.message || String(error),
        error,
      });
    });
  }, paneProgressMonitorIntervalMs());
  const inboundAttachmentCleanupPoll = setInterval(() => {
    background.track(timeBackgroundRun("attachment_sweep", () => sweepInboundAttachmentQuarantine(serverEnv))).catch((error) => {
      reportServerError(serverEnv, {
        source: "server.inboundAttachmentCleanup",
        code: "inbound_attachment_cleanup_failed",
        message: error?.message || String(error),
        error,
      });
    });
    background.track(sweepBridgeUploads(serverEnv)).catch((error) => {
      reportServerError(serverEnv, { source: "server.bridgeUploadSweep", code: "bridge_upload_sweep_failed", message: error?.message || String(error), error });
    });
    background.track(sweepExpiredSecretLinks(serverEnv)).catch((error) => {
      reportServerError(serverEnv, { source: "server.secretLinkSweep", code: "secret_link_sweep_failed", message: error?.message || String(error), error });
    });
  }, inboundAttachmentCleanupIntervalMs(serverEnv));
  inboundAttachmentCleanupPoll.unref?.();
  const whatsappDeliveryScheduler = createWhatsAppDeliveryScheduler(serverEnv);
  const whatsappDeliveryPoll = setInterval(() => {
    whatsappDeliveryScheduler.schedule();
  }, whatsappDeliveryPollIntervalMs(serverEnv));
  whatsappDeliveryPoll.unref?.();
  const ownerSelfChatPolling = await startOwnerSelfChatPolling(serverEnv, {
    routeInbound: routeWhatsAppInbound, track: (promise) => background.track(promise),
    onError: () => reportServerError(serverEnv, { source: "server.ownerSelfChat", code: "owner_selfchat_paused", message: "Owner self-chat paused; inspect the private adapter status." }, { deliverWatcher: false }),
  });
  const mailboxDeliveryPoll = setInterval(() => {
    background.track(timeBackgroundRun("mailbox_delivery", () => runMailboxDeliveryPump(serverEnv))).catch((error) => {
      reportServerError(serverEnv, {
        source: "server.mailboxDeliveryPump",
        code: "mailbox_delivery_pump_failed",
        message: error?.message || String(error),
        error,
      });
    });
  }, mailboxThreadDeliveryPumpIntervalMs(serverEnv));
  mailboxDeliveryPoll.unref?.();
  const runThreadWatches = (source: string) => background.track(timeBackgroundRun("thread_watch", () => runThreadWatchPump(serverEnv))).catch((error) => {
    reportServerError(serverEnv, {
      source,
      code: "thread_watch_pump_failed",
      message: error?.message || String(error),
      error,
    });
  });
  const threadWatchPoll = setInterval(() => void runThreadWatches("server.threadWatchPump"), threadWatchPumpIntervalMs(serverEnv));
  threadWatchPoll.unref?.();
  const mcpEventPoll = setInterval(() => {
    if (serverEnv.ORKESTR_THREAD_BRIDGE_ENABLED !== "1") return;
    void background.track(timeBackgroundRun("mcp_events", () => runMcpEventDelivery(serverEnv))).catch((error) => {
      reportServerError(serverEnv, { source: "server.mcpEvents", code: "mcp_event_delivery_failed", message: error?.message || String(error), error });
    });
  }, mcpEventDeliveryIntervalMs(serverEnv));
  mcpEventPoll.unref?.();
  const mailboxVmRelayPoll = setInterval(() => {
    background.track(timeBackgroundRun("mailbox_relay", () => runVmMailboxRelayPump(serverEnv))).catch((error) => {
      reportServerError(serverEnv, {
        source: "server.mailboxVmRelayPump",
        code: "mailbox_vm_relay_pump_failed",
        message: error?.message || String(error),
        error,
      });
    });
  }, mailboxVmRelayPumpIntervalMs(serverEnv));
  mailboxVmRelayPoll.unref?.();
  const brokerClientHeartbeat = startBrokerClientHeartbeat(serverEnv);
  // Agent Job runs resume on start instead of failing (runtime guarantee G1).
  installAgentJobProviderProbes(env);
  const agentJobScheduler = startAgentJobScheduler(serverEnv, {
    track: (task) => background.track(task),
    report: (detail: any) => reportServerError(serverEnv, detail),
    // Enqueue notification intents, then deliver them (G10). Set
    // ORKESTR_AGENT_JOB_NOTIFY_DISPATCH=0 to keep them queued in the outbox.
    relay: async () => {
      await relayAgentJobNotifications({}, serverEnv);
      if (String(serverEnv.ORKESTR_AGENT_JOB_NOTIFY_DISPATCH || "1") !== "0") await dispatchAgentJobNotifications({}, serverEnv);
    },
  });
  const scheduleWhatsAppDeliveryFollowUp = () => {
    clearWhatsAppDeliveryIdleCache();
    const timer = setTimeout(() => whatsappDeliveryScheduler.schedule(), whatsAppDeliveryFollowUpDelayMs(serverEnv));
    if (typeof timer.unref === "function") timer.unref();
  };
  const connectorRuntimeSyncSignal = createConnectorRuntimeSyncSignalHandler({
    env: serverEnv,
    runRuntimeSync,
    whatsappDeliveryScheduler,
  });
  const clearConnectorDeliverySignalHandler = setThreadConnectorDeliverySignalHandler(connectorRuntimeSyncSignal.handleSignal);
  const clearDeliveryFailureHandler = setThreadInputDeliveryFailureHandler(() => {
    whatsappDeliveryScheduler.schedule();
  });
  const clearCodexAppServerMessageHandler = setCodexAppServerMessageHandler(() => {
    clearWhatsAppDeliveryIdleCache();
    whatsappDeliveryScheduler.schedule();
    scheduleWhatsAppDeliveryFollowUp();
  });

  registerTenantVmDesktopProxy(app);
  registerCanonicalAppGateway(app);
  registerLegacyInstanceRedirects(app);
  registerBrokerInstanceAppProxy(app);
  registerDesktopProxy(app);
  registerStaticFallback(app);
  await app.init();
  attachBrokerInstanceAppProxyUpgrade(app.getHttpServer());
  attachTenantVmDesktopProxyUpgrade(app.getHttpServer());
  attachDesktopProxyUpgrade(app.getHttpServer());
  attachThreadStreamUpgrade(app.getHttpServer());
  attachCanonicalAppGatewayUpgrade(app.getHttpServer());
  attachHostBoundaryUpgrade(app.getHttpServer());
  // This listener is intentionally attached after the host-boundary listener:
  // prependListener then makes the exact-host rewrite run before the boundary.
  attachTrustedOperatorProxyUpgrade(app.getHttpServer());
  await app.listen(port, host);
  whatsappDeliveryScheduler.schedule();
  void background.track(timeBackgroundRun("mailbox_delivery", () => runMailboxDeliveryPump(serverEnv))).catch((error) => {
    reportServerError(serverEnv, {
      source: "server.mailboxDeliveryPump.startup",
      code: "mailbox_delivery_pump_startup_failed",
      message: error?.message || String(error),
      error,
    });
  });
  void background.track(ensureExistingWorkerWatches(serverEnv)
    .then(() => runThreadWatches("server.threadWatchPump.startup")))
    .catch((error) => {
      reportServerError(serverEnv, {
        source: "server.threadWatches.startup",
        code: "thread_watch_startup_failed",
        message: error?.message || String(error),
        error,
      });
    });
  void background.track(timeBackgroundRun("mailbox_relay", () => runVmMailboxRelayPump(serverEnv))).catch((error) => {
    reportServerError(serverEnv, {
      source: "server.mailboxVmRelayPump.startup",
      code: "mailbox_vm_relay_pump_startup_failed",
      message: error?.message || String(error),
      error,
    });
  });
  const startupRecoveryTimer = scheduleStartupRecovery(serverEnv);

  const url = `http://${host}:${port}`;
  console.log(`Orkestr setup wizard: ${url}`);
  if (openBrowser) {
    execFile("xdg-open", [url], { timeout: 1000 }, () => {});
  }

  return serverHandle(app, timer, runtimeMonitor, paneProgressMonitor, async () => {
    await closeThreadInputDeliveryScheduler(serverEnv);
    await recordServerShutdown(process.env.ORKESTR_SHUTDOWN_SIGNAL || "server_close", serverEnv).catch(() => {});
    clearConnectorDeliverySignalHandler();
    connectorRuntimeSyncSignal.close();
    clearDeliveryFailureHandler();
    clearCodexAppServerMessageHandler();
    if (startupRecoveryTimer) clearTimeout(startupRecoveryTimer);
    brokerClientHeartbeat.close();
    clearInterval(whatsappDeliveryPoll);
    ownerSelfChatPolling.close();
    clearInterval(mailboxDeliveryPoll);
    clearInterval(threadWatchPoll);
    clearInterval(mcpEventPoll);
    clearInterval(mailboxVmRelayPoll);
    clearInterval(inboundAttachmentCleanupPoll);
    agentJobScheduler.stop();
    await whatsappDeliveryScheduler.close();
    stopCodexAppServerClients();
    await stopLocalWhatsAppBridge(serverEnv).catch(() => {});
    // Intervals are cleared above; wait for runs already in flight so nothing
    // writes into ORKESTR_HOME after close() resolves.
    const drained = await background.drain(10_000);
    if (!drained.drained) {
      reportServerError(serverEnv, { source: "server.close", code: "background_tasks_not_drained", message: `${drained.pending} background task(s) still running at shutdown` });
    }
    // Agent Job Codex sessions are resumed from their journaled session ref
    // on the next start; stop their app-server only after in-flight runs drained.
    stopCodexJobClients();
    await stopPerfRecording().catch(() => {});
  });
}

export function serverHandle(
  app: INestApplication,
  timer?: NodeJS.Timeout,
  runtimeMonitor?: NodeJS.Timeout,
  paneProgressMonitor?: NodeJS.Timeout,
  cleanup?: () => void | Promise<void>,
) {
  const httpServer = app.getHttpServer();
  const closeUpgradedSockets = trackUpgradedSockets(httpServer);
  return {
    address: () => httpServer.address(),
    close: (callback?: (error?: Error) => void) => {
      if (timer) clearInterval(timer);
      if (runtimeMonitor) clearInterval(runtimeMonitor);
      if (paneProgressMonitor) clearInterval(paneProgressMonitor);
      Promise.resolve(cleanup?.())
        .then(() => {
          closeUpgradedSockets();
          httpServer.closeIdleConnections?.();
          httpServer.closeAllConnections?.();
        })
        .then(() => app.close())
        .then(() => {
          httpServer.closeIdleConnections?.();
          httpServer.closeAllConnections?.();
        })
        .then(() => callback?.())
        .catch((error) => callback?.(error));
    },
  };
}

if (fileURLToPath(import.meta.url) === path.resolve(process.argv[1] || "")) {
  const args = new Set(process.argv.slice(2));
  const port = Number(process.env.PORT || process.env.ORKESTR_PORT || 19812);
  const host = process.env.ORKESTR_HOST || "127.0.0.1";
  let handle: ReturnType<typeof serverHandle> | null = null;
  let closing = false;
  const shutdown = (signal: string) => {
    if (closing) return;
    closing = true;
    const timeoutMs = Number(process.env.ORKESTR_SHUTDOWN_FORCE_EXIT_MS || 10000);
    const forceExit = setTimeout(() => {
      console.error(`Forced Orkestr shutdown after ${timeoutMs}ms (${signal}).`);
      process.exit(0);
    }, Math.max(1000, timeoutMs));
    forceExit.unref?.();
    if (!handle) {
      clearTimeout(forceExit);
      process.exit(0);
    }
    process.env.ORKESTR_SHUTDOWN_SIGNAL = signal;
    handle.close((error) => {
      clearTimeout(forceExit);
      if (error) console.error(error?.stack || error?.message || String(error));
      process.exit(error ? 1 : 0);
    });
  };
  process.once("SIGTERM", () => shutdown("SIGTERM"));
  process.once("SIGINT", () => shutdown("SIGINT"));
  startServer({ port, host, openBrowser: args.has("--open") }).then((server) => {
    handle = server;
  }).catch((error) => {
    console.error(error?.stack || error?.message || String(error));
    process.exit(1);
  });
}
