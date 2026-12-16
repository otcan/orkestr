// Audited platform bridge: only fixed same-origin API paths from Rust.
const input = await dioxus.recv();
const route = /^\/api\/v2\/(?:setup|browser\/session|projects|conversations\/[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}(?:\/messages|\/message-attachments)?)(?:\?after=[0-9]+&limit=100|\?before=[1-9][0-9]{0,18}&limit=100)?$/;
// Owner management of one conversation: settings (Deep and Fast), the latest
// Deep run's status (its reported model), timers, desktops, posts.
const manage = /^\/api\/v2\/conversations\/[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\/(?:settings|fast\/settings|execution|messages\/[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}\/revisions|provider-handoffs(?:\/[A-Za-z0-9._:-]{1,128})?|timers|desktops(?:\/[a-z0-9_.-]{1,128}\/open)?|desktop-binding|message-times\?after=[0-9]{1,18}&limit=200|posts\?limit=50)$/;
// Editing reads one current timer on demand; writes retain their separate bridge.
const timerDetail = input.method === 'GET' && /^\/api\/v2\/timers\/[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}$/.test(input.path);
// Sidebar observation, read marks, linked V1 history and input, old V1 deep links.
const sidebar = /^\/api\/v2\/(?:sidebar(?:\/read|\?include_hidden=true)?|v1-threads\/[A-Za-z0-9._:-]{1,200}\/(?:messages(?:\?before=[0-9]{1,18})?|uploads)|v1-links\/thr_[A-Za-z0-9_-]{22}\?instance=ins_[A-Za-z0-9_-]{22}|whatsapp-chats|v1-threads\/[A-Za-z0-9._:-]{1,200}\/(?:settings|whatsapp|desktops|timers(?:\/[A-Za-z0-9._:-]{1,200}(?:\/(?:pause|resume))?)?))$/;
const sidebarGoals = input.method === 'GET' && input.path === '/api/v2/sidebar?include_hidden=true&include_goals=true';
// Remembered devices: the owner's list, and one device by its id (revoke).
const security = /^\/api\/v2\/browser\/(?:security|password|(?:service-credentials|devices)(?:\/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})?)$/;
// Owner vault (ORK-784): status, items, edits, import, audit. The sealed form
// is fetched only by vault_reveal.js, never through this bridge.
const vault = /^\/api\/v2\/vault(?:\/(?:items(?:\/vi_[A-Za-z0-9_-]{6,64}(?:\/(?:login|grants))?)?|import|audit))?$/;
// Owner credentials (ORK-826): list, add, edit, replace a value, delete (with
// the revision it saw). No route of the page ever answers with a value.
const credentials = /^\/api\/v2\/credentials(?:\/(?:vi_[A-Za-z0-9_-]{6,64}|[a-z0-9][a-z0-9-]{0,62})(?:\/value|\?expected_revision=[A-Za-z0-9%._~-]{1,256})?)?$/;
// Owner-wide discovery; lease mutations retain an explicit conversation scope,
// and only the fixed owner lifecycle verbs and freeing a reservation apply to
// a desk without one. The owner's desk sharing switch is one fixed path, read
// and replaced whole.
const deskRequest = (input.method === 'GET' && ['/api/v2/desktops', '/api/v2/desktops?refresh=true'].includes(input.path)) ||
    (['GET', 'PUT'].includes(input.method) && input.path === '/api/v2/desktop-sharing') ||
    (input.method === 'POST' && /^\/api\/v2\/conversations\/[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}\/desktops\/[a-z0-9][a-z0-9_-]{0,63}\/(?:acquire|release|reset)$/.test(input.path)) ||
    (input.method === 'POST' && /^\/api\/v2\/desktops\/[a-z0-9][a-z0-9_-]{0,63}\/(?:start|stop|link)$/.test(input.path)) ||
    // The owner frees a desk (a chat's reservation) or ends viewing it (and revokes the link).
    (input.method === 'DELETE' && /^\/api\/v2\/desktops\/[a-z0-9][a-z0-9_-]{0,63}\/(?:reservation|viewing)$/.test(input.path));
// The Task Ledger: the owner overview, request list, open tasks (optionally
// one conversation, with a page size), one task, and the command endpoint.
const ledger = (input.method === "GET" && (["/api/v2/ledger", "/api/v2/ledger/needs-you", "/api/v2/operator-alerts"].includes(input.path) ||
        /^\/api\/v2\/conversations\/[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}\/ledger\/requests\/[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}$/.test(input.path) ||
        /^\/api\/v2\/ledger\/tasks(?:\?(?:conversation=[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}&)?closed=(?:true|false)(?:&limit=[0-9]{1,3})?)?$/.test(input.path) ||
        /^\/api\/v2\/ledger\/tasks\/[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}$/.test(input.path))) ||
    (input.method === "GET" && /^\/api\/v2\/ledger\/conversations\/[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}\/tasks(?:\?cursor=[A-Za-z0-9%._~-]{1,2048})?$/.test(input.path)) ||
    (input.method === "POST" && (input.path === "/api/v2/ledger/commands" ||
        /^\/api\/v2\/ledger\/conversations\/[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}\/tasks-for-messages$/.test(input.path)));
// Task Center reads use bounded query fields in the order the UI emits them.
const taskCenter = input.method === "GET" && (
    input.path === "/api/v2/task-center/counters" ||
    /^\/api\/v2\/task-center\/tasks(?:\?(?:status=(?:needs_you|working|waiting|ready_for_review|stalled|completed|unknown)&)?(?:conversation=[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}&)?(?:cursor=[A-Za-z0-9%._~-]{1,2048}&)?limit=[0-9]{1,3})?$/.test(input.path) ||
    /^\/api\/v2\/task-center\/threads(?!.*[?&]$)(?:\?(?:without_goals=true(?:&|$))?(?:goals=(?:all|with_goals|decision_needed|no_goal_yet)(?:&|$))?(?:search=[A-Za-z0-9%._~-]{0,600}(?:&|$))?(?:cursor=[A-Za-z0-9%._~-]{1,2048}(?:&|$))?(?:limit=[0-9]{1,3})?)?$/.test(input.path)
);
const goals = (['GET', 'PUT'].includes(input.method) && /^\/api\/v2\/conversations\/[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}\/ledger\/system-limits$/.test(input.path)) ||
    (['GET', 'POST', 'PUT'].includes(input.method) && /^\/api\/v2\/task-center\/goals\?conversation=[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/.test(input.path)) ||
    (input.method === 'PUT' && /^\/api\/v2\/task-center\/goals\/[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/.test(input.path)) ||
    (input.method === 'GET' && /^\/api\/v2\/task-center\/goals\/[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}\/history(?:\?before=[1-9][0-9]{0,18})?$/.test(input.path));
// Coverage sends a dry run and Chat Settings edits one conversation's policy.
const enrollment = (input.method === "POST" && input.path === "/api/v2/task-center/enrollment-plan") ||
    (["GET", "PUT"].includes(input.method) && /^\/api\/v2\/task-center\/enrollment-policy\?conversation=[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}$/.test(input.path));
const health = input.path === "/api/v2/health" && input.method === "GET";
// Install-wide provider sign-in: one fixed read and closed per-provider actions.
const signIn = (input.method === "GET" && input.path === "/api/v2/provider-sign-in") ||
    (input.method === "POST" && /^\/api\/v2\/provider-sign-in\/(?:codex|claude)\/(?:start|code|cancel|sign-out)$/.test(input.path));
const localAccount = input.path === "/api/v2/oss-setup/account" && ["GET", "POST"].includes(input.method);
// The host's published sites (ORK-834): one fixed read, never a site itself.
const sites = input.method === "GET" && input.path === "/api/v2/sites";
// The host's list of the owner's tools and apps: one fixed read, never a link itself.
const appLinks = input.method === "GET" && input.path === "/api/v2/app-links";
// The Files panel's chat folder: a read-only listing or preview, GET only, the
// path one fully percent-encoded query value (the server confines it).
const workspace = input.method === "GET" && /^\/api\/v2\/conversations\/[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}\/workspace(?:\/preview)?\?path=[A-Za-z0-9%._~-]{0,12288}$/.test(input.path);
// Every interim update of the chat's runs: one fixed page shape, GET only.
const updates = input.method === "GET" && /^\/api\/v2\/conversations\/[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}\/updates\?(?:after_sequence|before_sequence)=[0-9]{1,19}&limit=100$/.test(input.path);
const modelSettings = input.method === "GET" && /^\/api\/v2\/conversations\/[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}\/settings\?include_default_model=true(?:&include_coordinator=true)?$/.test(input.path);
const chatSettings = (["GET", "PUT"].includes(input.method) && /^\/api\/v2\/conversations\/[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}\/settings\?include_goal_footer=true$/.test(input.path)) ||
    (input.method === "GET" && /^\/api\/v2\/conversations\/[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}\/settings\/models$/.test(input.path));
const intelligence = input.method === "GET" && /^\/api\/v2\/conversations\/[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}\/intelligence$/.test(input.path);
if (!ledger && !taskCenter && !goals && !sidebarGoals && !enrollment && !modelSettings && !chatSettings && !intelligence && !deskRequest && !health && !signIn && !localAccount && !sites && !appLinks && !workspace && !updates && !timerDetail && !security.test(input.path) && !vault.test(input.path) && !credentials.test(input.path) && !route.test(input.path) && !(manage.test(input.path) && !input.path.includes("..")) && !(sidebar.test(input.path) && !input.path.includes(".."))) throw new Error("Invalid API path");
const headers = {"Content-Type": "application/json"};
if (localAccount) headers["x-orkestr-local-setup"] = "1";
if (input.csrf && !["GET", "HEAD"].includes(input.method)) headers["x-orkestr-csrf"] = input.csrf;
if (input.bootstrap) headers["x-orkestr-bootstrap"] = input.bootstrap;
// Poll reads revalidate: the last body per GET path is kept in memory with
// its ETag, and a 304 answers with that body. The server's tag is a digest of
// what it would send this session, so a match is always the current body.
const etags = (globalThis.__orkestrEtags ??= new Map());
const revalidate = input.method === "GET" ? etags.get(input.path) : undefined;
if (revalidate) headers["If-None-Match"] = revalidate.etag;
const controller = new AbortController();
const timer = setTimeout(() => controller.abort(), /\/desktops\/[^/]+\/(?:open|acquire|reset|start|stop|link)$/.test(input.path) ? 65000 : 15000);
try {
    const response = await fetch(input.path, {
        method: input.method, headers, credentials: "same-origin", cache: "no-store",
        signal: controller.signal,
        body: input.body === null ? undefined : JSON.stringify(input.body)
    });
    if (response.status === 204) return {status: 204, body: null};
    if (response.status === 304 && revalidate) return {status: 200, body: revalidate.body};
    const reader = response.body.getReader();
    const decoder = new TextDecoder();
    let bytes = 0, text = "";
    try {
        while (true) {
            const {done, value} = await reader.read();
            if (done) { text += decoder.decode(); break; }
            bytes += value.byteLength;
            if (bytes > 8 * 1024 * 1024) throw new Error("Response exceeds client limit");
            text += decoder.decode(value, {stream: true});
        }
    } finally { await reader.cancel().catch(() => {}); }
    let body;
    try { body = JSON.parse(text); }
    catch { body = {code: "invalid_response", message: "Unexpected server response"}; }
    const etag = response.headers.get("etag");
    if (input.method === "GET") {
        etags.delete(input.path);
        if (response.status === 200 && etag) {
            etags.set(input.path, {etag, body});
            if (etags.size > 32) etags.delete(etags.keys().next().value);
        }
    }
    return {status: response.status, body};
} finally { clearTimeout(timer); }
