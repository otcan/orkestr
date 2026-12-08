// Orkestr iPhone app: the native part. scripts/prepare-ios.mjs copies this
// file over the generated ios/App/App/CapacitorView.swift (the generated
// App.swift shows `CapacitorView()`), so no Xcode project edit is needed.
//
// Compiled only on a Mac (see ../README.md); Linux and Node tests do not
// compile Swift.
//
// - Until an address is saved, the app shows the bundled start page.
// - Once saved, the server's origin is the app's origin and the only host the
//   web view may open; other links open in Safari.
// - If the server cannot be opened (down, moved, bad TLS), Capacitor loads the
//   local error page (server.errorPath), which offers Try again and Change
//   server without any JavaScript from the server.
// - The home screen quick action "Change server" (SceneDelegate.swift) works
//   at any time, also while the server is up.
// - Changing or forgetting the server first takes the live bridge off the
//   screen, then deletes all web data and every cookie in both cookie stores:
//   WebKit's and the native HTTPCookieStorage that Capacitor's cookie
//   observer mirrors into (and can sync back from). Both stores are checked
//   empty before the new server starts. The wipe always ends: if WebKit does
//   not answer within OrkestrServer.wipeDeadline, it counts as not empty and
//   the app returns to the start page (never a blank screen, never the new
//   server with old cookies). Reopening the same server keeps its session.
// - The OrkestrServer plugin answers only the app's own local pages, never a
//   page of the remote server.
import Capacitor
import SwiftUI
import UIKit
import WebKit

public struct CapacitorView: View {
    @ObservedObject private var restarts = OrkestrRestarts.shared

    public init() {}

    public var body: some View {
        if restarts.suspended {
            // No bridge during a server change: nothing can write cookies back.
            Color(UIColor.systemBackground)
        } else {
            OrkestrBridgeView().id(restarts.count)
        }
    }
}

struct OrkestrBridgeView: UIViewControllerRepresentable {
    func makeUIViewController(context: Context) -> CAPBridgeViewController {
        OrkestrRestarts.shared.bridgeCreated()
        return OrkestrViewController()
    }

    func updateUIViewController(_ controller: CAPBridgeViewController, context: Context) {}

    /// SwiftUI calls this whenever it removes the bridge (a server change or a
    /// restart); viewDidDisappear is not guaranteed then, so this is the
    /// signal that the old bridge is gone.
    static func dismantleUIViewController(_ controller: CAPBridgeViewController, coordinator: ()) {
        (controller as? OrkestrViewController)?.retire()
        OrkestrRestarts.shared.bridgeRemoved()
    }
}

final class OrkestrRestarts: ObservableObject {
    static let shared = OrkestrRestarts()
    @Published private(set) var count = 0
    @Published private(set) var suspended = false

    func restart() {
        count += 1
    }

    func suspend() {
        suspended = true
    }

    func resume() {
        suspended = false
        count += 1
    }

    /// Bridges SwiftUI has created and not yet removed (not published: it
    /// changes during view updates and drives no view).
    private(set) var liveBridges = 0

    func bridgeCreated() {
        liveBridges += 1
    }

    func bridgeRemoved() {
        liveBridges = max(0, liveBridges - 1)
    }

    /// After suspend(): `done(true)` once SwiftUI has removed every bridge
    /// (checked every 0.05 s), `done(false)` if one is still there after
    /// `seconds`.
    func whenNoBridge(seconds: TimeInterval = 3, _ done: @escaping (Bool) -> Void) {
        let deadline = Date().addingTimeInterval(seconds)
        func check() {
            if liveBridges == 0 {
                done(true)
            } else if Date() > deadline {
                done(false)
            } else {
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.05, execute: check)
            }
        }
        check()
    }
}

class OrkestrViewController: CAPBridgeViewController {
    override func instanceDescriptor() -> InstanceDescriptor {
        let descriptor = super.instanceDescriptor()
        if let origin = OrkestrServer.storedOrigin(), let host = URL(string: origin)?.host {
            descriptor.serverURL = origin
            descriptor.allowedNavigationHostnames = [host]
        }
        return descriptor
    }

    override func capacitorDidLoad() {
        bridge?.registerPluginInstance(OrkestrServerPlugin())
        #if DEBUG
        generation = OrkestrLifecycle.shared.loaded(origin: bridge?.config.serverURL.absoluteString ?? "")
        if removed { OrkestrLifecycle.shared.retired(generation) }
        #endif
    }

    /// Called once SwiftUI removed this bridge (OrkestrBridgeView.dismantle);
    /// viewDidDisappear calls it too. Idempotent.
    func retire() {
        #if DEBUG
        guard !removed else { return }
        removed = true
        OrkestrLifecycle.shared.retired(generation)
        #endif
    }

    #if DEBUG
    /// Debug lifecycle record for the native self-test (OrkestrLifecycle).
    private var generation = 0
    private var removed = false

    override func webViewConfiguration(for instanceConfiguration: InstanceConfiguration) -> WKWebViewConfiguration {
        // Capacitor attaches its cookie observer (CapacitorWKCookieObserver)
        // to the data store here.
        let configuration = super.webViewConfiguration(for: instanceConfiguration)
        OrkestrLifecycle.shared.observerAttached()
        return configuration
    }

    override func viewDidDisappear(_ animated: Bool) {
        super.viewDidDisappear(animated)
        retire()
    }
    #endif
}

enum OrkestrServer {
    static let key = "orkestr.serverOrigin"

    static func storedOrigin() -> String? {
        UserDefaults.standard.string(forKey: key).flatMap(canonical)
    }

    /// https://<host>[:<port>] only: no user, path, query or fragment; the
    /// same rule as the start page (www/start.mjs) and the server.
    static func canonical(_ value: String) -> String? {
        var text = value.trimmingCharacters(in: .whitespaces)
        if text.hasSuffix("/") { text.removeLast() }
        guard let parts = URLComponents(string: text.lowercased()),
              parts.scheme == "https",
              let host = parts.host, !host.isEmpty, host != "0.0.0.0",
              parts.user == nil, parts.password == nil,
              parts.path.isEmpty, parts.query == nil, parts.fragment == nil
        else { return nil }
        if let port = parts.port, port != 443 {
            guard (1...65535).contains(port) else { return nil }
            return "https://\(host):\(port)"
        }
        return "https://\(host)"
    }

    /// Save a new server (or forget it with nil). The same server only
    /// restarts and keeps its session. A different one (also the same host
    /// on another port, since cookies ignore ports) first loses every cookie
    /// and all web data of the old one.
    static func change(to origin: String?) {
        DispatchQueue.main.async {
            if origin != nil && origin == storedOrigin() {
                restart()
                return
            }
            OrkestrRestarts.shared.suspend()
            // Wipe only once SwiftUI has really removed the old bridge, so it
            // cannot write cookies back during the wipe. If it is still there
            // after a while, fail closed: no server, the start page.
            OrkestrRestarts.shared.whenNoBridge { gone in
                #if DEBUG
                OrkestrLifecycle.shared.wiped(gone ? "old bridge removed" : "old bridge still live")
                #endif
                guard gone else {
                    store(nil)
                    OrkestrRestarts.shared.resume()
                    return
                }
                forgetWebData { empty in
                    // Never open a server while old cookies remain: then
                    // the app returns to the start page and the owner can
                    // try again.
                    store(empty ? origin : nil)
                    OrkestrRestarts.shared.resume()
                }
            }
        }
    }

    static func store(_ origin: String?) {
        if let origin {
            UserDefaults.standard.set(origin, forKey: key)
        } else {
            UserDefaults.standard.removeObject(forKey: key)
        }
    }

    /// The longest a server change may spend deleting web data and cookies.
    static let wipeDeadline: TimeInterval = 10

    /// Delete all web data, then every cookie of the native jar, and check
    /// that both cookie stores are empty. A late cookie-observer callback can
    /// copy WebKit cookies into the native jar after the first pass, so the
    /// check repeats the deletion (at most five passes). `done(true)` when
    /// both stores are empty; `done(false)` after the fifth pass, or when
    /// WebKit has not answered within `wipeDeadline`. `done` runs exactly once.
    static func forgetWebData(_ done: @escaping (Bool) -> Void) {
        var finished = false
        let finish: (Bool) -> Void = { empty in
            guard !finished else { return }
            finished = true
            #if DEBUG
            OrkestrLifecycle.shared.wiped(empty ? "empty" : "not empty")
            #endif
            done(empty)
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + wipeDeadline) {
            #if DEBUG
            if !finished { OrkestrLifecycle.shared.wiped("deadline") }
            #endif
            finish(false)
        }
        wipePass(1, stop: { finished }, finish)
    }

    private static func wipePass(_ pass: Int, stop: @escaping () -> Bool, _ done: @escaping (Bool) -> Void) {
        let data = WKWebsiteDataStore.default()
        data.removeData(ofTypes: WKWebsiteDataStore.allWebsiteDataTypes(), modifiedSince: .distantPast) {
            if stop() { return }
            let jar = HTTPCookieStorage.shared
            jar.removeCookies(since: .distantPast)
            jar.cookies?.forEach(jar.deleteCookie)
            URLCache.shared.removeAllCachedResponses()
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.2) {
                if stop() { return }
                data.httpCookieStore.getAllCookies { web in
                    if stop() { return }
                    let remaining = jar.cookies ?? []
                    #if DEBUG
                    OrkestrLifecycle.shared.wiped("pass \(pass): web \(web.count) jar \(remaining.count)")
                    #endif
                    let empty = web.isEmpty && remaining.isEmpty
                    if empty || pass >= 5 {
                        done(empty)
                    } else {
                        wipePass(pass + 1, stop: stop, done)
                    }
                }
            }
        }
    }

    /// Start again on the saved server (or the start page): a new bridge
    /// reads the new instance descriptor. The app process keeps running.
    static func restart() {
        DispatchQueue.main.async { OrkestrRestarts.shared.restart() }
    }
}

#if DEBUG
/// Debug-only record of bridge generations, for the native self-test: each
/// OrkestrViewController that finished loading gets a generation with the
/// origin it serves; it is retired when its view leaves the screen.
final class OrkestrLifecycle {
    static let shared = OrkestrLifecycle()
    struct Bridge {
        let generation: Int
        let origin: String
        var live: Bool
    }
    private(set) var bridges: [Bridge] = []
    private(set) var observers = 0
    /// The wipe steps of server changes, in order ("pass 1: web 0 jar 1",
    /// "empty", "not empty", "deadline").
    private(set) var wipes: [String] = []
    private var next = 0

    func loaded(origin: String) -> Int {
        next += 1
        bridges.append(Bridge(generation: next, origin: origin, live: true))
        return next
    }

    func retired(_ generation: Int) {
        if let index = bridges.firstIndex(where: { $0.generation == generation }) {
            bridges[index].live = false
        }
    }

    func observerAttached() {
        observers += 1
    }

    func wiped(_ step: String) {
        wipes.append(step)
    }

    var live: [Bridge] { bridges.filter(\.live) }

    var summary: String {
        bridges.map { "#\($0.generation) \($0.origin) \($0.live ? "live" : "retired")" }.joined(separator: ", ")
            + "; observers \(observers); wipe: " + wipes.joined(separator: ", ")
    }
}

/// Native regression for server changes, run in the simulator by
/// scripts/build-simulator.sh with the launch argument
/// `-OrkestrCookieSelfTest` (Debug builds only). Every step goes through the
/// production `OrkestrServer.change(to:)` and waits (bounded) for observable
/// lifecycle facts before any cookie assertion: the previous bridge is
/// retired and exactly one newer bridge is live with the intended origin.
/// A timeout fails with the lifecycle record. Cookie checks run Capacitor's
/// sync direction (native jar -> WebKit, the body of the internal
/// CapacitorCookieManager.syncCookiesToWebView) and inspect both stores.
/// The synthetic servers are unreachable, so each new bridge shows the
/// bundled error page; its origin is still the saved server.
/// Prints one line: ORKESTR_COOKIE_SELFTEST PASS|FAIL <details>.
enum OrkestrCookieSelfTest {
    static let argument = "-OrkestrCookieSelfTest"
    static let local = "capacitor://localhost"

    static func cookie(_ host: String, _ name: String) -> HTTPCookie {
        HTTPCookie(properties: [
            .domain: host, .path: "/", .name: name, .value: "synthetic",
            .secure: "TRUE", .expires: Date().addingTimeInterval(3600),
        ])!
    }

    static func seed(_ host: String, _ name: String, _ then: @escaping () -> Void) {
        let value = cookie(host, name)
        HTTPCookieStorage.shared.setCookie(value)
        WKWebsiteDataStore.default().httpCookieStore.setCookie(value, completionHandler: then)
    }

    /// Capacitor's sync direction: native jar -> WebKit.
    static func sync(_ then: @escaping () -> Void) {
        let cookies = HTTPCookieStorage.shared.cookies ?? []
        let store = WKWebsiteDataStore.default().httpCookieStore
        let group = DispatchGroup()
        for value in cookies {
            group.enter()
            store.setCookie(value) { group.leave() }
        }
        group.notify(queue: .main, execute: then)
    }

    static func names(_ then: @escaping ([String], [String]) -> Void) {
        WKWebsiteDataStore.default().httpCookieStore.getAllCookies { web in
            then(web.map { "\($0.domain)/\($0.name)" }.sorted(),
                 (HTTPCookieStorage.shared.cookies ?? []).map { "\($0.domain)/\($0.name)" }.sorted())
        }
    }

    static func finish(_ failures: [String]) {
        print("ORKESTR_COOKIE_SELFTEST \(failures.isEmpty ? "PASS" : "FAIL") \(failures) lifecycle: \(OrkestrLifecycle.shared.summary)")
        fflush(stdout)
        exit(failures.isEmpty ? 0 : 1)
    }

    /// Poll (every 0.1 s, at most `seconds`) until `ready`; otherwise fail.
    /// `failed` (optional) ends the wait early with its reason.
    static func wait(_ label: String, seconds: Double = 15, failed: @escaping () -> String? = { nil },
                     _ ready: @escaping () -> Bool, _ then: @escaping () -> Void) {
        let deadline = Date().addingTimeInterval(seconds)
        func poll() {
            if ready() {
                then()
            } else if let reason = failed() {
                finish(["\(label): \(reason)"])
            } else if Date() > deadline {
                finish(["timeout waiting for \(label)"])
            } else {
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.1, execute: poll)
            }
        }
        poll()
    }

    /// The production transition, then: the bridge that was live is retired
    /// and exactly one newer bridge is live, serving `origin`.
    static func transition(_ label: String, to origin: String, expecting served: String,
                           _ then: @escaping () -> Void) {
        guard let before = OrkestrLifecycle.shared.live.last else {
            finish(["\(label): no live bridge before the change"])
            return
        }
        // The wait is long enough for a bounded wipe (OrkestrServer.wipeDeadline)
        // and the new bridge; a wipe that ends without reaching empty fails at once.
        let wipesBefore = OrkestrLifecycle.shared.wipes.count
        OrkestrServer.change(to: origin)
        wait("\(label): bridge #\(before.generation) retired and a new one on \(served)",
             seconds: OrkestrServer.wipeDeadline + 15, failed: {
            let steps = OrkestrLifecycle.shared.wipes.dropFirst(wipesBefore)
            return steps.contains("not empty") || steps.contains("deadline") || steps.contains("old bridge still live")
                ? "the server change failed closed (\(steps.joined(separator: ", ")))" : nil
        }, {
            let live = OrkestrLifecycle.shared.live
            let retired = !OrkestrLifecycle.shared.bridges.contains { $0.generation == before.generation && $0.live }
            return retired && live.count == 1 && live[0].generation > before.generation
                && live[0].origin.hasPrefix(served)
        }, then)
    }

    static func run() {
        var failures: [String] = []
        func expect(_ label: String, web: [String], jar: [String], _ next: @escaping () -> Void) {
            sync {
                names { gotWeb, gotJar in
                    if gotWeb != web || gotJar != jar {
                        failures.append("\(label): web=\(gotWeb) jar=\(gotJar)")
                    }
                    next()
                }
            }
        }
        let a = "https://a.example.test", b = "https://b.example.test", aPort = "https://a.example.test:8443"
        // A fresh install: one live bridge on the bundled start page, with
        // Capacitor's cookie observer attached.
        wait("the first bridge", {
            OrkestrLifecycle.shared.live.count == 1 && OrkestrLifecycle.shared.observers >= 1
        }) {
            transition("start -> A", to: a, expecting: a) {
                seed("a.example.test", "session-a") {
                    // Same server again: a new bridge, the session stays.
                    transition("A reopen", to: a, expecting: a) {
                        let kept = ["a.example.test/session-a"]
                        expect("A reopen", web: kept, jar: kept) {
                            // A -> B: nothing of A survives, also after a sync.
                            transition("A -> B", to: b, expecting: b) {
                                expect("A -> B", web: [], jar: []) {
                                    // A -> B -> A: nothing of B survives.
                                    seed("b.example.test", "session-b") {
                                        transition("B -> A", to: a, expecting: a) {
                                            expect("A -> B -> A", web: [], jar: []) {
                                                // Same host, other port: another server.
                                                seed("a.example.test", "session-a2") {
                                                    transition("A -> A:8443", to: aPort, expecting: aPort) {
                                                        expect("A -> A:8443", web: [], jar: []) {
                                                            if OrkestrLifecycle.shared.observers < OrkestrLifecycle.shared.bridges.count {
                                                                failures.append("observer attached \(OrkestrLifecycle.shared.observers) times for \(OrkestrLifecycle.shared.bridges.count) bridges")
                                                            }
                                                            OrkestrServer.forgetWebData { _ in
                                                                OrkestrServer.store(nil)
                                                                finish(failures)
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
#endif

@objc(OrkestrServerPlugin)
public class OrkestrServerPlugin: CAPPlugin, CAPBridgedPlugin {
    public let identifier = "OrkestrServerPlugin"
    public let jsName = "OrkestrServer"
    public let pluginMethods: [CAPPluginMethod] = [
        CAPPluginMethod(name: "get", returnType: CAPPluginReturnPromise),
        CAPPluginMethod(name: "check", returnType: CAPPluginReturnPromise),
        CAPPluginMethod(name: "set", returnType: CAPPluginReturnPromise),
        CAPPluginMethod(name: "retry", returnType: CAPPluginReturnPromise),
        CAPPluginMethod(name: "clear", returnType: CAPPluginReturnPromise),
    ]

    /// Only the app's own bundled pages (the start and error pages) may use
    /// this plugin; a page of the remote server is refused.
    private func local(_ call: CAPPluginCall, _ then: @escaping () -> Void) {
        DispatchQueue.main.async {
            let url = self.bridge?.webView?.url
            let localURL = self.bridge?.config.localURL
            guard let url, let localURL, url.scheme == localURL.scheme, url.host == localURL.host else {
                call.reject("not_allowed")
                return
            }
            then()
        }
    }

    @objc func get(_ call: CAPPluginCall) {
        local(call) { call.resolve(["origin": OrkestrServer.storedOrigin() ?? ""]) }
    }

    /// GET <origin>/api/v2/health without cookies, without following
    /// redirects, with a short timeout: ok, not_orkestr or unreachable.
    @objc func check(_ call: CAPPluginCall) {
        local(call) {
            guard let origin = call.getString("origin").flatMap(OrkestrServer.canonical),
                  let url = URL(string: "\(origin)/api/v2/health")
            else {
                call.resolve(["result": "unreachable"])
                return
            }
            let configuration = URLSessionConfiguration.ephemeral
            configuration.timeoutIntervalForRequest = 10
            configuration.httpShouldSetCookies = false
            let session = URLSession(configuration: configuration, delegate: NoRedirects(), delegateQueue: nil)
            session.dataTask(with: url) { data, response, error in
                defer { session.finishTasksAndInvalidate() }
                guard error == nil, let http = response as? HTTPURLResponse else {
                    call.resolve(["result": "unreachable"])
                    return
                }
                let product = data
                    .flatMap { try? JSONSerialization.jsonObject(with: $0) as? [String: Any] }?["product"] as? String
                call.resolve(["result": http.statusCode == 200 && product == "orkestr-v2" ? "ok" : "not_orkestr"])
            }.resume()
        }
    }

    @objc func set(_ call: CAPPluginCall) {
        local(call) {
            guard let origin = call.getString("origin").flatMap(OrkestrServer.canonical) else {
                call.reject("invalid_origin")
                return
            }
            call.resolve()
            OrkestrServer.change(to: origin)
        }
    }

    /// Try the saved server again (from the error page).
    @objc func retry(_ call: CAPPluginCall) {
        local(call) {
            call.resolve()
            OrkestrServer.restart()
        }
    }

    /// Forget the server and its web data; back to the start page.
    @objc func clear(_ call: CAPPluginCall) {
        local(call) {
            call.resolve()
            OrkestrServer.change(to: nil)
        }
    }
}

private final class NoRedirects: NSObject, URLSessionTaskDelegate {
    func urlSession(_ session: URLSession, task: URLSessionTask,
                    willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest,
                    completionHandler: @escaping (URLRequest?) -> Void) {
        completionHandler(nil)
    }
}
