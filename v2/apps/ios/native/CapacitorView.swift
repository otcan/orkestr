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
//   empty before the new server starts. Reopening the same server keeps its
//   session.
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
        OrkestrViewController()
    }

    func updateUIViewController(_ controller: CAPBridgeViewController, context: Context) {}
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
    }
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
    /// `completion` (after the new bridge is requested) is for the Debug
    /// self-test only.
    static func change(to origin: String?, completion: (() -> Void)? = nil) {
        DispatchQueue.main.async {
            if origin != nil && origin == storedOrigin() {
                restart()
                completion?()
                return
            }
            OrkestrRestarts.shared.suspend()
            // Next turn: SwiftUI has removed the old bridge by then.
            DispatchQueue.main.async {
                forgetWebData { empty in
                    // Never open a server while old cookies remain: then
                    // the app returns to the start page and the owner can
                    // try again.
                    store(empty ? origin : nil)
                    OrkestrRestarts.shared.resume()
                    completion?()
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

    /// Delete all web data, then every cookie of the native jar, and check
    /// that both cookie stores are empty. A late cookie-observer callback can
    /// copy WebKit cookies into the native jar after the first pass, so the
    /// check repeats the deletion (at most five passes). `done(true)` when
    /// both stores are empty.
    static func forgetWebData(pass: Int = 1, _ done: @escaping (Bool) -> Void) {
        let data = WKWebsiteDataStore.default()
        data.removeData(ofTypes: WKWebsiteDataStore.allWebsiteDataTypes(), modifiedSince: .distantPast) {
            let jar = HTTPCookieStorage.shared
            jar.removeCookies(since: .distantPast)
            jar.cookies?.forEach(jar.deleteCookie)
            URLCache.shared.removeAllCachedResponses()
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.2) {
                data.httpCookieStore.getAllCookies { web in
                    let empty = web.isEmpty && (jar.cookies ?? []).isEmpty
                    if empty || pass >= 5 {
                        done(empty)
                    } else {
                        forgetWebData(pass: pass + 1, done)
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
/// Native regression for server changes, run in the simulator by
/// scripts/build-simulator.sh with the launch argument
/// `-OrkestrCookieSelfTest` (Debug builds only). It seeds both cookie stores,
/// runs the real `OrkestrServer.change(to:)` while the app's bridge is live
/// (the new servers are synthetic and unreachable, so each new bridge shows
/// the bundled error page), then runs Capacitor's cookie sync direction
/// (native jar -> WebKit, the body of the internal
/// CapacitorCookieManager.syncCookiesToWebView) and inspects both stores.
/// Prints one line: ORKESTR_COOKIE_SELFTEST PASS|FAIL <details>.
enum OrkestrCookieSelfTest {
    static let argument = "-OrkestrCookieSelfTest"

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

    /// The real transition: OrkestrServer.change(to:) with the app's live
    /// bridge (and its Capacitor cookie observer) on screen. Waits a moment
    /// after the new bridge is requested, so its start-up cookie sync and
    /// observer callbacks have run before the stores are inspected.
    static func switchTo(_ origin: String, _ then: @escaping () -> Void) {
        OrkestrServer.change(to: origin) {
            DispatchQueue.main.asyncAfter(deadline: .now() + 1.5, execute: then)
        }
    }

    static func run() {
        var failures: [String] = []
        let a = "https://a.example.test", b = "https://b.example.test", aPort = "https://a.example.test:8443"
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
        OrkestrServer.forgetWebData { _ in
            OrkestrServer.store(a)
            // A -> B: nothing of A survives, also after a sync.
            seed("a.example.test", "session-a") {
                switchTo(b) {
                    expect("A->B", web: [], jar: []) {
                        // A -> B -> A: nothing of B (or old A) survives.
                        seed("b.example.test", "session-b") {
                            switchTo(a) {
                                expect("A->B->A", web: [], jar: []) {
                                    // Same host, other port: still another server.
                                    seed("a.example.test", "session-a") {
                                        switchTo(aPort) {
                                            expect("A->A:8443", web: [], jar: []) {
                                                // Same server: the session stays.
                                                seed("a.example.test", "session-a2") {
                                                    switchTo(aPort) {
                                                        let kept = ["a.example.test/session-a2"]
                                                        expect("A:8443 reopen", web: kept, jar: kept) {
                                                            OrkestrServer.forgetWebData { _ in
                                                                OrkestrServer.store(nil)
                                                                print("ORKESTR_COOKIE_SELFTEST \(failures.isEmpty ? "PASS" : "FAIL") \(failures)")
                                                                fflush(stdout)
                                                                exit(failures.isEmpty ? 0 : 1)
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
