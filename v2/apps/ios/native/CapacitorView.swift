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
// - Changing or forgetting the server first deletes all web data (cookies,
//   storage, caches), so nothing of one server reaches another.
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
        OrkestrBridgeView().id(restarts.count)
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

    func restart() {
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

    /// Save a new server (or forget it with nil). A different server first
    /// loses every cookie, storage and cache of the old one.
    static func change(to origin: String?) {
        DispatchQueue.main.async {
            let unchanged = origin != nil && origin == storedOrigin()
            let finish = {
                if let origin {
                    UserDefaults.standard.set(origin, forKey: key)
                } else {
                    UserDefaults.standard.removeObject(forKey: key)
                }
                restart()
            }
            if unchanged {
                finish()
                return
            }
            WKWebsiteDataStore.default().removeData(
                ofTypes: WKWebsiteDataStore.allWebsiteDataTypes(),
                modifiedSince: .distantPast,
                completionHandler: finish
            )
        }
    }

    /// Start again on the saved server (or the start page): a new bridge
    /// reads the new instance descriptor. The app process keeps running.
    static func restart() {
        DispatchQueue.main.async { OrkestrRestarts.shared.restart() }
    }
}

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
